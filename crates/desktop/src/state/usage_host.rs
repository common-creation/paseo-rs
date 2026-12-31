//! The host whose usage the sidebar shows (upstream `usage/hosts.ts`), and the settings menu that
//! picks it. The usage of the shown host comes with the rest of its session; the bridge reads that
//! of another picked one apart.
use super::*;
use crate::{bridge::UsageWatch, sidebar_actions};
use serde_json::{Value, json};

/// The feature of hosts whose usage checks can be turned off.
pub(crate) const USAGE_SETTING: &str = "usageSetting";

/// What a host that is not shown says about its usage.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum HostUsagePart {
    /// The start of a connection: whether the host reports usage, and lets it be turned off.
    Found {
        supported: bool,
        setting: bool,
    },
    Reports {
        reports: Vec<UsageReportView>,
        complete: bool,
    },
    Failed(String),
}

/// The usage of a picked host that is not shown.
#[derive(Default)]
struct OtherUsage {
    server_id: String,
    unsupported: bool,
    setting: bool,
    reports: Vec<UsageReportView>,
    error: Option<String>,
    settled: bool,
}

/// The pages of the usage settings menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsagePage {
    Host,
    Sources,
}

/// The settings menu of the usage popover, and which of its pages is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UsageMenu {
    pub open: bool,
    pub page: Option<UsagePage>,
}

impl UsageMenu {
    pub fn set(&mut self, page: UsagePage, open: bool) {
        if open {
            self.page = Some(page);
        } else if self.page == Some(page) {
            self.page = None;
        }
    }
}

#[derive(Default)]
pub(crate) struct UsageHost {
    other: Option<OtherUsage>,
    /// Whether the bridge follows `other`. Every connection starts without.
    followed: bool,
    /// Whether each host checks usage, from its daemon config.
    checks: BTreeMap<String, bool>,
    /// The shown host whose daemon config this connection was asked for.
    asked: Option<String>,
    /// The change of a host's checks that is not answered yet.
    changing: Option<(String, bool)>,
    /// Why the last change of a host's checks failed.
    refused: Option<(String, String)>,
    pub menu: UsageMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageStanding {
    Ready,
    /// The host has not told all of its usage yet.
    Loading,
    /// The host does not check usage.
    Off,
    /// The host is too old to report usage.
    Unsupported,
}

/// The usage a part of the sidebar shows, and whose it is.
#[derive(Clone, Copy)]
pub(crate) struct ShownUsage<'a> {
    pub host: &'a str,
    pub reports: &'a [UsageReportView],
    pub error: Option<&'a str>,
    pub standing: UsageStanding,
}

impl State {
    fn usage_host_online(&self, server_id: &str) -> bool {
        displayed_host(self) == Some(server_id)
            || host_id(self) == Some(server_id)
            || self.connected_hosts.iter().any(|host| {
                host.enabled
                    && host.status == paseo_protocol::HostStatus::Online
                    && host.server_id.as_option().is_some_and(|id| id == server_id)
            })
    }

    /// The online hosts whose usage can be shown, with their labels.
    pub(crate) fn usage_host_choices(&self) -> Vec<(String, String)> {
        let mut hosts = crate::sidebar_layout::sidebar_host_entries(self);
        hosts.retain(|(server_id, _)| self.usage_host_online(server_id));
        hosts
    }

    /// The picked host, while it is online and not the shown one.
    fn other_usage_host(&self) -> Option<&str> {
        let picked = self.settings.usage.server_id.as_deref()?;
        (displayed_host(self) != Some(picked) && self.usage_host_online(picked)).then_some(picked)
    }

    /// Upstream `resolveUsageModalHostId`: the popover stays with the picked host even when that
    /// one cannot report usage, so that it can say so.
    pub(crate) fn popover_usage(&self) -> ShownUsage<'_> {
        let Some(host) = self.other_usage_host() else {
            return self.displayed_usage();
        };
        let other = self.usage_host.other.as_ref();
        let other = other.filter(|other| other.server_id == host);
        let standing = match other {
            Some(other) if other.unsupported => UsageStanding::Unsupported,
            _ if self.usage_checks_off(host) => UsageStanding::Off,
            Some(other) if other.settled => UsageStanding::Ready,
            _ if matches!(self.connection, ConnectionStatus::Disconnected { .. }) => {
                UsageStanding::Ready
            }
            _ => UsageStanding::Loading,
        };
        ShownUsage {
            host,
            reports: other
                .filter(|_| standing != UsageStanding::Off)
                .map_or(&[], |other| &other.reports),
            error: other.and_then(|other| other.error.as_deref()),
            standing,
        }
    }

    /// Upstream `resolveUsageHostId`: a picked host that cannot report usage leaves the footer to
    /// the shown one.
    pub(crate) fn sidebar_usage(&self) -> ShownUsage<'_> {
        let usage = self.popover_usage();
        if usage.standing == UsageStanding::Unsupported {
            return self.displayed_usage();
        }
        usage
    }

    fn displayed_usage(&self) -> ShownUsage<'_> {
        let host = displayed_host(self).unwrap_or_default();
        let off = self.usage_checks_off(host);
        ShownUsage {
            host,
            reports: if off { &[] } else { &self.usage_reports },
            error: self.usage_error.as_deref(),
            standing: if off {
                UsageStanding::Off
            } else if self.usage_pending() {
                UsageStanding::Loading
            } else {
                UsageStanding::Ready
            },
        }
    }

    /// Whether the usage checks of a host can be turned off.
    pub(crate) fn has_usage_setting(&self, server_id: &str) -> bool {
        let info = self.server_info.as_ref();
        if let Some(info) = info.filter(|info| info.server_id == server_id) {
            return info.features.contains(USAGE_SETTING);
        }
        let other = self.usage_host.other.as_ref();
        other.is_some_and(|other| other.server_id == server_id && other.setting)
    }

    /// Whether a host checks usage, a change on its way included. `None` until it said so.
    pub(crate) fn usage_checks(&self, server_id: &str) -> Option<bool> {
        match &self.usage_host.changing {
            Some((host, on)) if host == server_id => Some(*on),
            _ => self.usage_host.checks.get(server_id).copied(),
        }
    }

    fn usage_checks_off(&self, server_id: &str) -> bool {
        self.has_usage_setting(server_id) && self.usage_host.checks.get(server_id) == Some(&false)
    }

    /// Why the host kept its usage checks as they were.
    pub(crate) fn usage_checks_error(&self, server_id: &str) -> Option<&str> {
        let (host, error) = self.usage_host.refused.as_ref()?;
        (host == server_id).then_some(error)
    }

    /// Turns the usage checks of the popover's host on or off, for every device.
    pub(crate) fn set_usage_checks(&mut self, on: bool) {
        if self.usage_host.changing.is_some() {
            return;
        }
        let server_id = self.popover_usage().host.to_owned();
        let command = BridgeCommand::SetHostDaemonConfig {
            server_id: server_id.clone(),
            patch: json!({ "usage": { "enabled": on } }),
        };
        if send_host_command(self, command) {
            self.usage_host.refused = None;
            self.usage_host.changing = Some((server_id, on));
        } else {
            let error = tr(self.settings.lang(), "ホストが利用できません").to_owned();
            self.usage_host.refused = Some((server_id, error));
        }
    }

    /// Takes a host's answer to a change of its daemon config.
    pub(crate) fn usage_checks_answered(&mut self, server_id: &str, error: Option<&String>) {
        let changing = &mut self.usage_host.changing;
        if changing.take_if(|(host, _)| host == server_id).is_some() {
            self.usage_host.refused = error.map(|error| (server_id.to_owned(), error.clone()));
        }
    }

    /// Takes whether a host checks usage from its daemon config.
    pub(crate) fn remember_usage_checks(&mut self, server_id: &str, config: &Value) {
        let on = config.pointer("/usage/enabled") != Some(&Value::Bool(false));
        let was = self.usage_host.checks.insert(server_id.to_owned(), on);
        if !on || was != Some(false) {
            return;
        }
        // The host told nothing while its checks were off.
        if displayed_host(self) == Some(server_id) {
            self.usage_error = None;
            self.usage_settled = !self.usage_reports.is_empty();
            sidebar_actions::send(self, BridgeCommand::RefreshUsage { force: false });
        } else if let Some(other) = &mut self.usage_host.other
            && other.server_id == server_id
        {
            other.error = None;
            other.settled = !other.reports.is_empty();
            let refresh = UsageWatch::Refresh { force: false };
            sidebar_actions::send(self, BridgeCommand::WatchUsage(refresh));
        }
    }

    /// Shows the usage of this host from now on, in every window.
    pub(crate) fn pick_usage_host(&mut self, server_id: &str) {
        update_settings(self, |settings| {
            settings.usage.server_id = Some(server_id.to_owned());
        });
        self.usage_host.menu = UsageMenu::default();
        self.tick_usage_host();
        // A host is read anyway once the bridge follows it.
        if self.other_usage_host().is_none() {
            self.read_usage(false);
        }
    }

    /// Reads what the popover shows again. `false` when there is no bridge to ask.
    pub(crate) fn read_usage(&self, force: bool) -> bool {
        let command = match self.other_usage_host() {
            Some(_) => BridgeCommand::WatchUsage(UsageWatch::Refresh { force }),
            None => BridgeCommand::RefreshUsage { force },
        };
        sidebar_actions::send(self, command)
    }

    /// Has the bridge follow the picked host, and learns whether the shown one checks usage.
    pub(crate) fn tick_usage_host(&mut self) {
        if !self.is_connected() {
            return;
        }
        let picked = self.other_usage_host().map(str::to_owned);
        let usage = &self.usage_host;
        let kept = usage.other.as_ref().map(|other| &other.server_id) == picked.as_ref();
        let follow = || BridgeCommand::WatchUsage(UsageWatch::Host(picked.clone()));
        if !(kept && usage.followed == picked.is_some()) && send_host_command(self, follow()) {
            self.usage_host.followed = picked.is_some();
            if !kept {
                self.usage_host.other = picked.map(|server_id| OtherUsage {
                    server_id,
                    ..Default::default()
                });
            }
        }
        // The connection reads the config of the managing daemon by itself.
        if let Some(server_id) = displayed_host(self).map(str::to_owned)
            && host_id(self) != Some(&server_id)
            && self.has_usage_setting(&server_id)
            && self.usage_host.asked.as_ref() != Some(&server_id)
        {
            self.usage_host.asked = Some(server_id.clone());
            send_host_command(self, BridgeCommand::FetchRemoteSettings { server_id });
        }
    }

    /// Keeps the usage on show, but asks for all of it again once there is a connection.
    pub(crate) fn usage_host_disconnected(&mut self) {
        self.usage_host.followed = false;
        self.usage_host.asked = None;
        self.usage_host.changing = None;
    }

    pub(crate) fn apply_host_usage(&mut self, server_id: &str, part: HostUsagePart) {
        // A connection that was given up can still have sent something.
        let other = self.usage_host.other.as_mut();
        let Some(other) = other.filter(|other| other.server_id == server_id) else {
            return;
        };
        match part {
            HostUsagePart::Found { supported, setting } => {
                other.unsupported = !supported;
                other.setting = setting;
            }
            HostUsagePart::Reports { reports, complete } => {
                other.reports = reports;
                other.error = None;
                other.settled |= complete;
            }
            HostUsagePart::Failed(error) => {
                other.error = Some(error);
                other.settled = true;
            }
        }
    }
}

#[cfg(test)]
#[path = "usage_host_tests.rs"]
mod tests;
