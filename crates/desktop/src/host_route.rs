//! How a host is reached, as the host pickers name it, and how long it takes to answer.

use crate::bridge::BridgeCommand;
use crate::i18n::{Lang, tr};
use crate::icons;
use crate::state::State;
use paseo_protocol::{ConnectedHost, HostStatus};
use rune::Icon;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteKind {
    Local,
    Relay,
    Tailscale,
    Ssh,
    Direct,
    /// Through another host.
    Via,
}

impl RouteKind {
    pub(crate) fn label(self, lang: Lang) -> &'static str {
        match self {
            Self::Local => tr(lang, "ローカル"),
            Self::Relay => tr(lang, "リレー"),
            Self::Tailscale => "Tailscale",
            Self::Ssh => "SSH",
            Self::Direct => tr(lang, "ダイレクト"),
            Self::Via => tr(lang, "経由"),
        }
    }

    pub(crate) fn icon(self) -> &'static Icon {
        match self {
            Self::Local => &icons::MONITOR,
            Self::Relay => &icons::GLOBE,
            Self::Tailscale => &icons::TAILSCALE,
            Self::Ssh => &icons::TERMINAL,
            Self::Direct => icons::named("network"),
            Self::Via => icons::named("waypoints"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) kind: RouteKind,
    /// Where it leads. "Local" says it all, so only that has none.
    pub(crate) endpoint: Option<String>,
}

impl Route {
    fn to(kind: RouteKind, endpoint: &str) -> Self {
        // Standard web ports carry no information here.
        let endpoint = endpoint
            .strip_suffix(":443")
            .or_else(|| endpoint.strip_suffix(":80"))
            .unwrap_or(endpoint);
        Self {
            kind,
            endpoint: Some(endpoint.to_owned()),
        }
    }

    /// The app reaches a connected host through the one it is connected to, however that one
    /// goes on from there.
    pub(crate) fn via(origin: String) -> Self {
        Self {
            kind: RouteKind::Via,
            endpoint: Some(origin),
        }
    }

    /// Reads the target the app itself connects to.
    pub(crate) fn parse(target: &str) -> Option<Self> {
        let target = target.trim();
        if target.is_empty() {
            return None;
        }
        let (scheme, rest) = target.split_once("://").unwrap_or(("", target));
        let scheme = scheme.to_ascii_lowercase();
        if matches!(scheme.as_str(), "unix" | "pipe") || target.starts_with(['/', '\\', '~']) {
            return Some(Self {
                kind: RouteKind::Local,
                endpoint: None,
            });
        }
        if scheme == "ssh" {
            let host = rest.split_once(" (").map_or(rest, |(host, _)| host);
            return Some(Self {
                kind: RouteKind::Ssh,
                endpoint: Some(host.trim_end_matches('/').to_owned()),
            });
        }
        let authority = rest.split(['/', '?']).next().unwrap_or_default();
        if scheme == "relay" {
            return Some(Self::to(RouteKind::Relay, authority));
        }
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, authority)| authority);
        let host = host_of(authority).to_ascii_lowercase();
        if matches!(host.as_str(), "localhost" | "127.0.0.1" | "::1") {
            return Some(Self {
                kind: RouteKind::Local,
                endpoint: None,
            });
        }
        let kind = if is_tailscale(&host) {
            RouteKind::Tailscale
        } else {
            RouteKind::Direct
        };
        Some(Self::to(kind, authority))
    }
}

fn host_of(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    match authority.split_once(':') {
        // More than one colon is a bare IPv6 address.
        Some((host, port)) if !port.contains(':') => host,
        _ => authority,
    }
}

fn is_tailscale(host: &str) -> bool {
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        // Tailscale assigns addresses from the RFC 6598 range 100.64.0.0/10.
        let [a, b, ..] = ip.octets();
        return a == 100 && (64..128).contains(&b);
    }
    host.starts_with("fd7a:115c:a1e0:")
        || host
            .strip_suffix(".ts.net")
            .is_some_and(|name| !name.is_empty())
}

pub(crate) fn format_latency(latency: Duration) -> String {
    let ms = latency.as_secs_f64() * 1000.;
    if ms < 1. {
        return format!("{}µs", (ms * 1000.).round());
    }
    if ms < 1000. {
        return format!("{}ms", ms.round());
    }
    // `Display` leaves the fraction off a whole number.
    format!("{}s", (ms / 100.).round() / 10.)
}

fn online(hosts: &[ConnectedHost]) -> impl Iterator<Item = &str> {
    hosts
        .iter()
        .filter(|host| host.status == HostStatus::Online)
        .filter_map(|host| host.server_id.0.as_deref())
}

fn ask<'a>(state: &State, server_ids: impl Iterator<Item = &'a str>) {
    let Some(commands) = state.bridge_commands.as_ref() else {
        return;
    };
    if !state.is_connected() {
        return;
    }
    for server_id in server_ids {
        let _ = commands.send(BridgeCommand::MeasureLatency {
            server_id: server_id.to_owned(),
        });
    }
}

/// Asks every host that is up how long it takes to answer, for a picker that just opened.
pub(crate) fn measure(state: &State) {
    let manager = crate::state::host_id(state).into_iter();
    ask(state, manager.chain(online(&state.connected_hosts)));
}

pub(crate) fn picker_open(state: &State) -> bool {
    state.host_management.picker_open
        || state.open_menu == Some(crate::state::ShellMenu::Hosts)
        || crate::view::add_project::picker_open(state)
}

/// A host that went down takes its measurement along; one that came up is measured for an open
/// picker.
pub(crate) fn hosts_changed(state: &mut State, before: &[ConnectedHost]) {
    for host in &state.connected_hosts {
        if let Some(server_id) = &host.server_id.0
            && host.status != HostStatus::Online
        {
            state.host_latency.remove(server_id);
        }
    }
    if picker_open(state) {
        let back = online(&state.connected_hosts)
            .filter(|server_id| online(before).all(|before| before != *server_id));
        ask(state, back);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_name_their_route() {
        let route = |target| {
            let route = Route::parse(target).unwrap();
            (route.kind, route.endpoint.unwrap_or_default())
        };
        for (target, kind, endpoint) in [
            ("unix:///tmp/paseo.sock", RouteKind::Local, ""),
            ("pipe://paseo", RouteKind::Local, ""),
            ("~/paseo.sock", RouteKind::Local, ""),
            ("127.0.0.1:6767", RouteKind::Local, ""),
            ("ws://[::1]:6767", RouteKind::Local, ""),
            (
                "ssh://me@build:22 (daemon port 6767)",
                RouteKind::Ssh,
                "me@build:22",
            ),
            (
                "relay://relay.paseo.sh:443/abc",
                RouteKind::Relay,
                "relay.paseo.sh",
            ),
            (
                "wss://box.tail1.ts.net:443/ws",
                RouteKind::Tailscale,
                "box.tail1.ts.net",
            ),
            ("100.100.1.2:6767", RouteKind::Tailscale, "100.100.1.2:6767"),
            (
                "[fd7a:115c:a1e0::1]:6767",
                RouteKind::Tailscale,
                "[fd7a:115c:a1e0::1]:6767",
            ),
            ("100.128.1.2:6767", RouteKind::Direct, "100.128.1.2:6767"),
            ("http://studio.local:80", RouteKind::Direct, "studio.local"),
        ] {
            assert_eq!(route(target), (kind, endpoint.to_owned()), "{target}");
        }
        assert_eq!(Route::parse(" "), None);
    }

    #[test]
    fn latency_uses_the_unit_that_fits() {
        for (micros, text) in [
            (420, "420µs"),
            (1_000, "1ms"),
            (12_400, "12ms"),
            (1_000_000, "1s"),
            (1_260_000, "1.3s"),
        ] {
            assert_eq!(format_latency(Duration::from_micros(micros)), text);
        }
    }
}
