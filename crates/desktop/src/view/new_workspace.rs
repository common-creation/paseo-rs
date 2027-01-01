//! The New workspace form over its composer: the title and a row with one trigger per choice
//! (upstream `screens/new-workspace/form`).
use rune::{El, Tx, col, el, icon, row, spacer, text};
use rune_kit::{Kit, Menu, MenuItem, Placement, Popover, TextInput};

use super::{Chrome, ScrollBarExt, plugin_controls};
use crate::composer::launch::{self, LaunchTarget};
use crate::composer::{self, NewWorkspaceForm, WorkspaceIsolation, choose_workspace_isolation};
use crate::i18n::{tr, trf};
use crate::icons;
use crate::state::{ComposerDraftKey, ShellMenu, State, set_open_menu};
use crate::theme::{Theme, metrics, type_scale};

/// Upstream `FIELD_BADGE_HEIGHT` and `FIELD_HEIGHT`.
const BADGE_HEIGHT: f32 = 28.0;
const FIELD_HEIGHT: f32 = 56.0;
const BADGE_MAX_WIDTH: f32 = 240.0;

/// What opens a picker. In a narrow window each fills a line of its own and shows its name.
pub(super) struct Trigger<'a> {
    id: &'a str,
    name: &'a str,
    glyph: El,
    /// A word before the value, such as "from".
    qualifier: Option<&'a str>,
    value: String,
    /// Secondary text after the value.
    detail: Option<String>,
    /// Whether what a press opens is open, or nothing for a plain button.
    open: Option<bool>,
    pub(super) locked: bool,
}

impl<'a> Trigger<'a> {
    pub(super) fn new(
        id: &'a str,
        name: &'a str,
        glyph: El,
        value: impl Into<String>,
        open: bool,
    ) -> Self {
        Self {
            id,
            name,
            glyph,
            qualifier: None,
            value: value.into(),
            detail: None,
            open: Some(open),
            locked: false,
        }
    }

    pub(super) fn build(self, compact: bool, t: &Theme) -> El {
        // They end as one text would: the detail goes before the value, the qualifier stays.
        let part = |value: String, ink, shrink| {
            let value = text(value).font(type_scale::base()).color(ink);
            value.shrink_by(shrink).truncate()
        };
        let mut label = String::new();
        let mut line = row()
            .center_y()
            .gap(4.0)
            .shrink()
            .min_w(0.0)
            .child(el().size(16.0, 16.0).center().child(self.glyph));
        if let Some(qualifier) = self.qualifier.filter(|_| !compact) {
            label = format!("{qualifier} ");
            let word = text(qualifier.to_owned()).font(type_scale::base());
            line.push_child(word.color(t.foreground_extra_muted));
        }
        label.push_str(&self.value);
        let ink = if compact {
            t.foreground
        } else {
            t.foreground_muted
        };
        line.push_child(part(self.value, ink, 1.0));
        if let Some(detail) = self.detail {
            label = format!("{label} {detail}");
            line.push_child(part(detail, t.foreground_extra_muted, 1000.0));
        }
        let mut trigger = row()
            .key(self.id.to_owned())
            .role("button")
            .label(format!("{}: {label}", self.name))
            .focusable(!self.locked)
            .disabled(self.locked)
            .center_y()
            .hover_fill(t.surface2);
        trigger = if compact {
            let name = text(self.name.to_owned())
                .font(type_scale::sm())
                .color(t.foreground_muted);
            trigger
                .w_full()
                .h(FIELD_HEIGHT)
                .px(12.0)
                .gap(8.0)
                .radius(12.0)
                .fill(t.surface1)
                .child(col().grow(1.0).min_w(0.0).gap(2.0).child(name).child(line))
        } else {
            trigger
                .h(BADGE_HEIGHT)
                .max_w(BADGE_MAX_WIDTH)
                .shrink()
                .min_w(0.0)
                .px(8.0)
                .gap(4.0)
                .radius(BADGE_HEIGHT / 2.0)
                .child(line)
        };
        if self.locked {
            trigger = trigger.opacity(0.6);
        }
        if let Some(open) = self.open {
            let chevron = icon(&icons::CHEVRON_DOWN, metrics::ICON_SM);
            let chevron = chevron.color(t.foreground_extra_muted);
            trigger = trigger.expanded(open).child(chevron);
        }
        trigger
    }
}

/// The trigger of a plugin's item, which stands among the form's own.
pub(super) fn picker_trigger(
    id: &str,
    label: String,
    glyph: El,
    open: Option<bool>,
    locked: bool,
    t: &Theme,
) -> El {
    let trigger = Trigger {
        open,
        locked,
        ..Trigger::new(id, "", glyph, label.clone(), false)
    };
    trigger.build(false, t).label(label)
}

/// Closes a picker and goes back to what is being typed.
fn close(state: &mut State, tx: &mut Tx) {
    set_open_menu(state, None);
    if let Some(key) = state.workspace_composer_key()
        && composer::form_host::shown(state)
        && launch::fixed_command(state, &key).is_none()
    {
        tx.focus(state.composer_input_key(&key), false);
    }
}

fn toggle(state: &mut State, menu: ShellMenu) -> bool {
    let open = state.open_menu != Some(menu);
    set_open_menu(state, open.then_some(menu));
    open
}

/// What every picker of the form needs.
struct Form<'a> {
    state: &'a State,
    form: &'a NewWorkspaceForm,
    key: &'a ComposerDraftKey,
    locked: bool,
    compact: bool,
    t: &'a Theme,
    kit: std::rc::Rc<Kit>,
}

/// The title, which a narrow window leaves out, and the fields.
pub(super) fn fields(
    state: &State,
    layer: &mut Vec<El>,
    form: &NewWorkspaceForm,
    key: &ComposerDraftKey,
    t: &Theme,
    chrome: Chrome,
) -> El {
    let lang = state.settings.lang();
    let compact = super::is_compact(chrome.window_width);
    let this = Form {
        state,
        form,
        key,
        locked: state.compose.creating.contains_key(key),
        compact,
        t,
        kit: crate::theme::kit(t.dark),
    };
    let mut line = if compact {
        col().gap(8.0)
    } else {
        row().center_y().gap(8.0).min_h(BADGE_HEIGHT)
    }
    .key("new-workspace-fields")
    .w_full()
    .px(16.0)
    .child(this.project(layer))
    .child(this.host(layer));
    if form.project.is_git {
        line.push_child(this.isolation(layer));
        line = line.children(this.base(layer));
    }
    for part in &plugin_controls::parts(state, true) {
        let item = plugin_controls::field(state, part, this.locked, t, layer);
        line.push_child(item);
    }
    if !compact {
        line.push_child(spacer());
    }
    line.push_child(this.launch(layer));

    let mut source = super::content_width(col().key("fork-workspace-source"));
    if !compact {
        source.push_child(
            text(tr(lang, "新しいワークスペース"))
                .font(type_scale::screen_title())
                .color(t.foreground)
                .pl(24.0)
                .pr(16.0)
                .mb(32.0),
        );
    }
    source.push_child(line);
    if form.isolation == WorkspaceIsolation::Worktree
        && !form.worktree.checkout
        && let Some(inputs) = state.compose.branches.get(key)
        && let Some(Err(error)) = inputs.validation.get()
    {
        let name = &form.worktree.branch_name;
        let message = if *error == format!("Branch '{name}' already exists") {
            trf(lang, "ブランチ「{0}」はすでに存在します", &[name])
        } else {
            error.clone()
        };
        source.push_child(
            text(message)
                .key("new-workspace-branch-error")
                .font(type_scale::sm())
                .color(t.destructive)
                .px(24.0)
                .pt(8.0),
        );
    }
    source
}

impl Form<'_> {
    fn muted(&self, glyph: &'static rune::Icon) -> El {
        icon(glyph, metrics::ICON_SM).color(self.t.foreground_muted)
    }

    fn trigger(&self, trigger: Trigger<'_>, tip: String) -> El {
        let trigger = Trigger {
            locked: self.locked,
            ..trigger
        };
        trigger.build(self.compact, self.t).help(tip)
    }

    fn menu(&self, name: &str, trigger: El, open: bool, width: f32) -> Menu {
        Menu::new(format!("new-workspace-{name}-menu"))
            .placement(Placement::BottomStart)
            .trigger(trigger)
            .open(open)
            .min_width(width)
    }

    fn project(&self, layer: &mut Vec<El>) -> El {
        let state = self.state;
        let lang = state.settings.lang();
        let project = &self.form.project;
        let open = state.open_menu == Some(ShellMenu::WorkspaceProject);
        let no_project = tr(lang, "プロジェクトなし");
        let unplaced = composer::form_host::is_unplaced(state, self.key);
        let without = self.form.has_no_project() && !unplaced;
        let name = |name: &str, path: &str| {
            crate::sidebar_model::project_display_name(name, path).to_string()
        };
        let host = crate::state::displayed_host_id(state);
        let image = |project: &crate::sidebar_model::ProjectInfo| {
            let key = if project.view_key.is_empty() {
                &project.id
            } else {
                &project.view_key
            };
            super::sidebar::project_icon(state, &host, &project.id, key, &project.name)
        };
        let known = state.projects.iter().find(|p| p.id == project.id);
        let (glyph, value) = if unplaced {
            let label = tr(lang, "プロジェクトを選択");
            (self.muted(&icons::FOLDER), label.to_owned())
        } else if without {
            (self.muted(&icons::FOLDER), no_project.to_owned())
        } else {
            let glyph = known.map_or_else(|| self.muted(&icons::FOLDER), image);
            (glyph, name(&project.name, &project.checkout))
        };
        let label = tr(lang, "プロジェクト");
        let trigger = Trigger::new("new-workspace-project", label, glyph, value, open);
        let draft = self.key.clone();
        let trigger = self
            .trigger(trigger, tr(lang, "プロジェクトを選択").to_owned())
            .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                if toggle(s, ShellMenu::WorkspaceProject) {
                    let inputs = s.compose.branches.entry(draft.clone()).or_default();
                    inputs.project_search = Default::default();
                    tx.focus(PROJECT_SEARCH, false);
                }
            });
        let empty = rune::TextEdit::default();
        let inputs = state.compose.branches.get(self.key);
        let search = inputs.map_or(&empty, |inputs| &inputs.project_search);
        let edit = self.key.clone();
        let placeholder = tr(lang, "プロジェクトを検索");
        let field = TextInput::new(search)
            .label(placeholder)
            .placeholder(placeholder)
            .leading_icon(&icons::SEARCH)
            .width(None)
            .on_edit(move |s: &mut State| {
                let inputs = s.compose.branches.entry(edit.clone()).or_default();
                &mut inputs.project_search
            })
            .build(&self.kit)
            .key(PROJECT_SEARCH);
        let mut menu = self
            .menu("project", trigger, open, 360.0)
            .label(label)
            .max_width(560.0)
            .custom(col().w_full().px(8.0).py(8.0).child(field));
        let wanted = search.text.trim().to_lowercase();
        let matches = |text: &str| text.to_lowercase().contains(&wanted);
        let mut found = false;
        if crate::sidebar_actions::supports_no_project(state) && matches(no_project) {
            found = true;
            let key = self.key.clone();
            menu = menu.item(
                MenuItem::new(no_project)
                    .key("new-workspace-no-project")
                    .icon(&icons::FOLDER)
                    .checked(without)
                    .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                        composer::choose_project(s, &key, "");
                        close(s, tx);
                    }),
            );
        }
        for item in &state.projects {
            let label = name(&item.name, &item.root_path);
            if !matches(&label) && !matches(&item.root_path) {
                continue;
            }
            found = true;
            let (key, id) = (self.key.clone(), item.id.clone());
            menu = menu.item(
                MenuItem::new(label)
                    .key(format!("new-workspace-project-{id}"))
                    .lead(image(item))
                    .description(super::workspace_card::shorten_path(&item.root_path))
                    .checked(project.id == id && !unplaced)
                    .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                        composer::choose_project(s, &key, &id);
                        close(s, tx);
                    }),
            );
        }
        if !found {
            let message = tr(lang, "プロジェクトがありません。");
            menu = menu.item(MenuItem::new(message).disabled(true));
        }
        let mut add = MenuItem::new(tr(lang, "プロジェクトを追加"))
            .key("new-workspace-project-add")
            .icon(&icons::FOLDER_PLUS)
            .on_select(crate::sidebar_actions::add_project_here);
        let shortcut = crate::shortcuts::binding(crate::shortcuts::ADD_PROJECT);
        if let Some(keys) = shortcut.keys(&state.prefs) {
            add = add.shortcut(keys);
        }
        menu.separator()
            .item(add)
            .on_close_tx(close)
            .build(&self.kit, layer)
            .shrink()
            .min_w(0.0)
    }

    /// Shown for a single host too, so that the menu's last row leads to more of them.
    fn host(&self, layer: &mut Vec<El>) -> El {
        use super::settings::host;
        use paseo_protocol::HostStatus;

        let (state, t) = (self.state, self.t);
        let lang = state.settings.lang();
        let open = state.open_menu == Some(ShellMenu::WorkspaceHost);
        let server_id = crate::state::displayed_host_id(state);
        let status = if state.is_connected() {
            HostStatus::Online
        } else {
            HostStatus::Offline
        };
        let label = tr(lang, "ホスト");
        let trigger = Trigger::new(
            "new-workspace-host",
            label,
            host::dot(state, Some(&server_id), status, t),
            crate::state::displayed_host_label(state),
            open,
        );
        let trigger = self
            .trigger(trigger, tr(lang, "ホストを選択").to_owned())
            .on_press(|state: &mut State| {
                if toggle(state, ShellMenu::WorkspaceHost) {
                    crate::host_route::measure(state);
                }
            });
        let mut picker = Popover::new("new-workspace-host-menu")
            .label(label)
            .trigger(trigger)
            .open(open)
            .placement(Placement::BottomStart)
            .width(320.)
            .padding(6.);
        if open {
            let key = self.key.clone();
            let options = host::options(state, t, "", Some(&server_id), move |state, id| {
                set_open_menu(state, None);
                let id = id.or_else(|| crate::state::host_id(state).map(str::to_owned));
                composer::form_host::choose_host(state, &key, &id.unwrap_or_default());
            });
            picker = picker.child(
                col()
                    .w_full()
                    .max_h(288.)
                    .scroll(rune::ScrollSpec::default())
                    .children(options)
                    .with_scroll_bar(t),
            );
            if state.manager_supports("connectedHosts") {
                let label = tr(lang, "ホストを追加");
                picker = picker.child(
                    host::picker_row(t)
                        .key("new-workspace-host-add")
                        .label(label)
                        .child(self.muted(&icons::PLUS))
                        .child(text(label).font(type_scale::base()).color(t.foreground))
                        .on_press(crate::sidebar_actions::add_host),
                );
            }
        }
        picker
            .on_close_tx(close)
            .build(&self.kit, layer)
            .shrink()
            .min_w(0.0)
    }

    fn isolation(&self, layer: &mut Vec<El>) -> El {
        let state = self.state;
        let lang = state.settings.lang();
        let open = state.open_menu == Some(ShellMenu::WorkspaceIsolation);
        let existing = self.form.worktree.existing.as_deref();
        let inputs = state.compose.branches.get(self.key);
        // The newest worktree is the likeliest one to return to.
        let newest = inputs.and_then(|inputs| {
            let worktrees = inputs.existing_worktrees();
            worktrees.first().map(|worktree| worktree.path.clone())
        });
        let options = [
            (
                Some(WorkspaceIsolation::Directory),
                "new-workspace-local",
                tr(lang, "プロジェクトディレクトリ"),
                &icons::FOLDER,
            ),
            (
                Some(WorkspaceIsolation::Worktree),
                "new-workspace-worktree",
                tr(lang, "新しいワークツリー"),
                &icons::GIT_BRANCH,
            ),
            (
                None,
                "new-workspace-existing",
                tr(lang, "既存のワークツリー"),
                &icons::FOLDER_GIT_2,
            ),
        ];
        let chosen = |choice: Option<WorkspaceIsolation>| match choice {
            Some(isolation) => existing.is_none() && self.form.isolation == isolation,
            None => existing.is_some(),
        };
        let current = options.iter().find(|option| chosen(option.0));
        let (_, _, value, glyph) = current.unwrap_or(&options[0]);
        let label = tr(lang, "分離方法");
        let id = "new-workspace-isolation";
        let trigger = Trigger::new(id, label, self.muted(glyph), *value, open);
        let trigger = self
            .trigger(trigger, tr(lang, "分離方法を選択").to_owned())
            .on_press(|s: &mut State| {
                toggle(s, ShellMenu::WorkspaceIsolation);
            });
        let mut menu = self.menu("isolation", trigger, open, 280.0).label(label);
        for (choice, id, label, glyph) in options {
            let path = existing.map(str::to_owned).or_else(|| newest.clone());
            if choice.is_none() && path.is_none() {
                continue;
            }
            let key = self.key.clone();
            let mut item = MenuItem::new(label)
                .key(id)
                .icon(glyph)
                .checked(chosen(choice))
                .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                    match (choice, &path) {
                        (Some(isolation), _) => choose_workspace_isolation(s, &key, isolation),
                        (None, Some(path)) => composer::choose_existing_worktree(s, &key, path),
                        (None, None) => {}
                    }
                    close(s, tx);
                });
            if choice == Some(WorkspaceIsolation::Directory) {
                let path = &self.form.project.checkout;
                item = item.description(super::workspace_card::shorten_path(path));
            }
            menu = menu.item(item);
        }
        menu.on_close_tx(close)
            .build(&self.kit, layer)
            .shrink()
            .min_w(0.0)
    }

    /// The worktree to work in, or what a new one starts from.
    fn base(&self, layer: &mut Vec<El>) -> Option<El> {
        let inputs = self.state.compose.branches.get(self.key)?;
        if let Some(path) = self.form.worktree.existing.as_deref() {
            return Some(self.worktree(&inputs.existing_worktrees(), path, layer));
        }
        let worktree = self.form.isolation == WorkspaceIsolation::Worktree;
        worktree.then(|| self.start(inputs, layer))
    }

    fn launch(&self, layer: &mut Vec<El>) -> El {
        let (state, t) = (self.state, self.t);
        let lang = state.settings.lang();
        let open = state.open_menu == Some(ShellMenu::WorkspaceLaunch);
        let target = launch::target(state, self.key);
        let profile = launch::profile(state, self.key);
        let terminal = crate::i18n::tr_en(lang, "ターミナル", "Terminal");
        let chat = tr(lang, "チャット");
        let label = tr(lang, "起動するもの");
        let glyph = match (&target, &profile) {
            (LaunchTarget::Chat, _) => self.muted(&icons::MESSAGE_CIRCLE),
            (_, Some(profile)) => profile_glyph(profile, t),
            _ => self.muted(&icons::SQUARE_TERMINAL),
        };
        let value = if target == LaunchTarget::Chat {
            chat
        } else {
            terminal
        };
        let trigger = Trigger {
            detail: profile.map(|profile| profile.name),
            ..Trigger::new("new-workspace-launch", label, glyph, value, open)
        };
        let trigger = self
            .trigger(trigger, tr(lang, "起動するものを選択").to_owned())
            .on_press(|s: &mut State| {
                toggle(s, ShellMenu::WorkspaceLaunch);
            });
        let choose = |target: LaunchTarget| {
            let key = self.key.clone();
            move |s: &mut State, tx: &mut Tx| {
                launch::choose(s, &key, target.clone());
                close(s, tx);
            }
        };
        let mut menu = self
            .menu("launch", trigger, open, 260.0)
            .label(label)
            .placement(Placement::BottomEnd)
            .max_width(420.0)
            .item(
                MenuItem::new(chat)
                    .key("new-workspace-launch-chat")
                    .icon(&icons::MESSAGE_CIRCLE)
                    .checked(target == LaunchTarget::Chat)
                    .on_select_tx(choose(LaunchTarget::Chat)),
            )
            .group_label(terminal)
            .item(
                MenuItem::new(terminal)
                    .key("new-workspace-launch-blank")
                    .icon(&icons::SQUARE_TERMINAL)
                    .checked(target == LaunchTarget::Shell)
                    .on_select_tx(choose(LaunchTarget::Shell)),
            );
        for profile in crate::terminal::displayed_profiles(state) {
            let this = LaunchTarget::Profile(profile.id.clone());
            menu = menu.item(
                MenuItem::new(profile.name.clone())
                    .key(format!("new-workspace-launch-profile-{}", profile.id))
                    .lead(profile_glyph(&profile, t))
                    .badge(crate::terminal_profiles::command_line(&profile, ""))
                    .checked(target == this)
                    .on_select_tx(choose(this)),
            );
        }
        let edit = crate::i18n::tr_en(lang, "プロファイルを編集", "Manage profiles");
        menu.separator()
            .item(
                MenuItem::new(edit)
                    .key("new-workspace-launch-edit")
                    .on_select(crate::terminal::edit_profiles),
            )
            .on_close_tx(close)
            .build(&self.kit, layer)
    }

    /// Picks which existing worktree the workspace works in.
    fn worktree(
        &self,
        worktrees: &[&paseo_protocol::CheckoutWorktree],
        chosen: &str,
        layer: &mut Vec<El>,
    ) -> El {
        let (state, key, kit) = (self.state, self.key, &self.kit);
        let lang = state.settings.lang();
        let open = state.open_menu == Some(ShellMenu::WorkspaceWorktree);
        let selected = worktrees.iter().find(|worktree| worktree.path == chosen);
        let draft = key.clone();
        let trigger = Trigger::new(
            "new-workspace-worktree-picker",
            tr(lang, "ワークツリー"),
            self.muted(&icons::GIT_BRANCH),
            selected.map_or(chosen, |worktree| composer::worktree_name(worktree)),
            open,
        );
        let tip = tr(lang, "作業するワークツリーを選択").to_owned();
        let trigger = self.trigger(trigger, tip).on_press(move |s: &mut State| {
            if toggle(s, ShellMenu::WorkspaceWorktree) {
                let inputs = s.compose.branches.entry(draft.clone()).or_default();
                inputs.worktree_search = Default::default();
                composer::request_worktrees(s, &draft);
            }
        });
        let search = &state.compose.branches[key].worktree_search;
        let edit = key.clone();
        let placeholder = tr(lang, "ワークツリーを検索");
        let field = TextInput::new(search)
            .label(placeholder)
            .placeholder(placeholder)
            .leading_icon(&icons::SEARCH)
            .width(None)
            .on_edit(move |s: &mut State| {
                let inputs = s.compose.branches.entry(edit.clone()).or_default();
                &mut inputs.worktree_search
            })
            .build(kit)
            .key("new-workspace-worktree-search");
        let mut menu = self
            .menu("worktree", trigger, open, 360.0)
            .label(tr(lang, "ワークツリー"))
            .custom(col().w_full().px(8.0).py(8.0).child(field));
        let wanted = search.text.trim().to_lowercase();
        let now = crate::pull_request::now_millis();
        let mut found = false;
        for worktree in worktrees {
            let name = composer::worktree_name(worktree);
            if !name.to_lowercase().contains(&wanted)
                && !worktree.path.to_lowercase().contains(&wanted)
            {
                continue;
            }
            found = true;
            let (draft, path) = (key.clone(), worktree.path.clone());
            let mut item = MenuItem::new(name.to_owned())
                .key(format!("new-workspace-worktree-{path}"))
                .icon(&icons::GIT_BRANCH)
                .checked(path == chosen)
                .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                    composer::choose_existing_worktree(s, &draft, &path);
                    close(s, tx);
                });
            if let Some(age) = crate::locale_time::format_time_ago(&worktree.created_at, now, lang)
            {
                item = item.badge(age);
            }
            menu = menu.item(item);
        }
        if !found {
            let message = tr(lang, "一致するワークツリーがありません。");
            menu = menu.item(MenuItem::new(message.to_owned()).disabled(true));
        }
        menu.on_close_tx(close)
            .build(kit, layer)
            .shrink()
            .min_w(0.0)
    }

    /// Picks the branch or pull request that a new worktree starts from.
    fn start(&self, inputs: &composer::BranchInputs, layer: &mut Vec<El>) -> El {
        let (state, form, key) = (self.state, self.form, self.key);
        let (t, kit) = (self.t, &self.kit);
        let lang = state.settings.lang();
        let gitlab = inputs.names_gitlab(form);
        let open = state.open_menu == Some(ShellMenu::WorkspaceRef);
        let checkout = form.worktree.checkout;
        let resolved = form.resolved_ref();
        let current = resolved.as_deref().unwrap_or(tr(lang, "デフォルト"));
        let draft = key.clone();
        let selected_pr = form.worktree.pull_request.as_ref().map(|pr| pr.number);
        // Branch suggestions can represent a different remote with the same short name.
        let missing_base = resolved.as_ref().filter(|base| {
            !checkout
                && selected_pr.is_none()
                && inputs.search.text.is_empty()
                && matches!(inputs.suggestions.get(), Some(Ok(names)) if !names.contains(base))
        });
        let mut current_label = composer::branch_label(current).to_owned();
        if let Some(base) = missing_base
            && let Some(Ok(names)) = inputs.suggestions.get()
            && names
                .iter()
                .any(|name| composer::branch_label(name) == current_label)
        {
            if let Some((remote, _)) = base
                .strip_prefix("refs/remotes/")
                .and_then(|r| r.split_once('/'))
            {
                current_label = format!("{current_label} ({remote})");
            } else if base.starts_with("refs/heads/") {
                current_label = trf(lang, "{0}（ローカル）", &[&current_label]);
            }
        }
        let pull_request = form.worktree.pull_request.as_ref();
        let name = match pull_request {
            _ if !checkout => tr(lang, "ベース"),
            Some(_) if gitlab => tr(lang, "マージリクエスト"),
            Some(_) => tr(lang, "プルリクエスト"),
            None => tr(lang, "ブランチ"),
        };
        let glyph = match pull_request {
            Some(_) => &icons::GIT_PULL_REQUEST,
            None => &icons::GIT_BRANCH,
        };
        let value = match pull_request {
            Some(pr) => format!("#{} {current}", pr.number),
            None => current_label.clone(),
        };
        let new_name = &form.worktree.branch_name;
        let trigger = Trigger {
            qualifier: (!checkout).then(|| tr(lang, "起点")),
            // The user named the new branch.
            detail: (!checkout && !new_name.is_empty()).then(|| format!("→ {new_name}")),
            ..Trigger::new("new-workspace-ref", name, self.muted(glyph), value, open)
        };
        let tip = tr(lang, "開始点を選択").to_owned();
        let trigger = self.trigger(trigger, tip).on_press(move |s: &mut State| {
            if toggle(s, ShellMenu::WorkspaceRef) {
                let inputs = s.compose.branches.entry(draft.clone()).or_default();
                inputs.pr_tab = selected_pr.is_some();
                inputs.checkout = checkout;
                inputs.search = Default::default();
                composer::query_branches(s, &draft, false);
            }
        });
        let edit = key.clone();
        let changed = key.clone();
        let placeholder = match (inputs.pr_tab, gitlab) {
            (true, true) => tr(lang, "マージリクエストを検索"),
            (true, false) => tr(lang, "プルリクエストを検索"),
            _ => tr(lang, "ブランチを検索"),
        };
        let search = TextInput::new(&inputs.search)
            .label(placeholder)
            .placeholder(placeholder)
            .leading_icon(&icons::SEARCH)
            .width(None)
            .on_edit(move |s: &mut State| {
                &mut s.compose.branches.entry(edit.clone()).or_default().search
            })
            .on_change(move |s: &mut State, _| composer::query_branches(s, &changed, false))
            .build(kit)
            .key("new-workspace-ref-search");
        let requests = if gitlab {
            tr(lang, "マージリクエスト")
        } else {
            tr(lang, "プルリクエスト")
        };
        let mut toolbar = row().w_full().px(8.0).py(4.0).gap(4.0).center_y();
        for (pr, label) in [(false, tr(lang, "ブランチ")), (true, requests)] {
            let draft = key.clone();
            let active = inputs.pr_tab == pr;
            toolbar.push_child(
                row()
                    .key(format!("new-workspace-pr-tab-{pr}"))
                    .role("radio")
                    .checked(active)
                    .focusable(true)
                    .label(label)
                    .center_y()
                    .px(6.0)
                    .h(32.0)
                    .radius(8.0)
                    .fill(if active {
                        t.surface_selected
                    } else {
                        t.surface1
                    })
                    .hover_fill(t.surface_hover)
                    .child(
                        text(label)
                            .font(type_scale::sm_medium())
                            .color(t.foreground),
                    )
                    .on_press(move |s: &mut State| {
                        let inputs = s.compose.branches.entry(draft.clone()).or_default();
                        if inputs.pr_tab != pr {
                            inputs.pr_tab = pr;
                            inputs.checkout = if pr == selected_pr.is_some() {
                                checkout
                            } else {
                                pr && !inputs.pr_new_branch
                            };
                            composer::query_branches(s, &draft, false);
                        }
                    }),
            );
        }
        toolbar.push_child(spacer());
        for (mode, label, hint) in [
            (
                false,
                tr(lang, "新しいブランチ"),
                tr(lang, "ここから新しいブランチを作成します"),
            ),
            (true, tr(lang, "チェックアウト"), tr(lang, "直接作業します")),
        ] {
            let draft = key.clone();
            let selected = inputs.checkout == mode;
            toolbar.push_child(
                row()
                    .key(format!("new-workspace-checkout-{mode}"))
                    .role("radio")
                    .checked(selected)
                    .focusable(true)
                    .label(label)
                    .help(hint)
                    .center_y()
                    .px(8.0)
                    .h(32.0)
                    .radius(8.0)
                    .fill(if selected {
                        t.surface_selected
                    } else {
                        t.surface1
                    })
                    .hover_fill(t.surface_hover)
                    .child(
                        text(label)
                            .font(type_scale::sm_medium())
                            .color(t.foreground),
                    )
                    .on_press(move |s: &mut State| {
                        let inputs = s.compose.branches.entry(draft.clone()).or_default();
                        inputs.checkout = mode;
                        if inputs.pr_tab {
                            inputs.pr_new_branch = !mode;
                        }
                        if selected_pr.is_some()
                            && s.compose.branches[&draft].pr_tab
                            && let Some(form) = composer::workspace_form_mut(s, &draft)
                        {
                            form.worktree.checkout = mode;
                        }
                    }),
            );
        }
        let mut menu = self
            .menu("ref", trigger, open, 440.0)
            .label(tr(lang, "開始点"))
            .max_width(560.0)
            .custom(col().w_full().px(8.0).pt(8.0).child(search))
            .custom(toolbar);
        if !inputs.checkout {
            let (edit, changed) = (key.clone(), key.clone());
            let field = TextInput::new(&inputs.name)
                .label(tr(lang, "ブランチ名"))
                .placeholder(tr(lang, "ブランチ名（空欄で自動生成）"))
                .width(None)
                .on_edit(move |s: &mut State| {
                    &mut s.compose.branches.entry(edit.clone()).or_default().name
                })
                .on_change(move |s: &mut State, _| composer::query_branches(s, &changed, true))
                .build(kit)
                .key("new-workspace-branch-name");
            menu = menu.custom(col().w_full().px(8.0).pb(8.0).child(field));
        }
        let checkout = inputs.checkout;
        if inputs.pr_tab {
            match inputs.prs.get() {
                Some(Ok(items)) if !items.is_empty() => {
                    for item in items {
                        let draft = key.clone();
                        let item = item.clone();
                        let head = item.head_ref_name.as_value().map_or("", String::as_str);
                        menu = menu.item(
                            MenuItem::new(format!("#{} {}  ·  {head}", item.number, item.title))
                                .key(format!("new-workspace-pr-{}", item.number))
                                .checked(selected_pr == Some(item.number))
                                .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                                    composer::choose_workspace_pr(
                                        s,
                                        &draft,
                                        item.clone(),
                                        checkout,
                                    );
                                    close(s, tx);
                                }),
                        );
                    }
                }
                result => {
                    let message = match result {
                        None => tr(lang, "検索中..."),
                        Some(Err(error)) => tr(lang, error),
                        _ if gitlab => tr(lang, "一致するマージリクエストがありません。"),
                        _ => tr(lang, "一致するプルリクエストがありません。"),
                    };
                    menu = menu.item(MenuItem::new(message.to_owned()).disabled(true));
                }
            }
            return menu
                .on_close_tx(close)
                .build(kit, layer)
                .shrink()
                .min_w(0.0);
        }
        if !checkout {
            let draft = key.clone();
            menu = menu.item(MenuItem::new(tr(lang, "デフォルト")).on_select_tx(
                move |s: &mut State, tx: &mut Tx| {
                    if let Some(form) = composer::workspace_form_mut(s, &draft) {
                        form.worktree.selected_ref = None;
                        form.worktree.checkout = false;
                    }
                    composer::clear_workspace_pr(s, &draft);
                    close(s, tx);
                },
            ));
        }
        match inputs.suggestions.get() {
            Some(Ok(names)) if !names.is_empty() || missing_base.is_some() => {
                let mut shown = std::collections::HashSet::new();
                for reference in missing_base.into_iter().chain(names) {
                    let label = if Some(reference) == missing_base {
                        current_label.as_str()
                    } else {
                        composer::branch_label(reference)
                    };
                    let duplicate = !shown.insert(label);
                    if checkout && duplicate {
                        continue;
                    }
                    let draft = key.clone();
                    let name = if checkout {
                        label.to_owned()
                    } else {
                        reference.clone()
                    };
                    let id = if duplicate {
                        format!("{label} (local)")
                    } else {
                        label.to_owned()
                    };
                    let holder = checkout.then(|| inputs.worktree_holding(&name)).flatten();
                    let mut item = MenuItem::new(if duplicate {
                        trf(lang, "{0}（ローカル）", &[label])
                    } else {
                        label.to_owned()
                    })
                    .key(format!("new-workspace-ref-{id}"))
                    .checked(form.ref_checked(&name))
                    .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                        if checkout {
                            composer::choose_checkout_branch(s, &draft, &name);
                        } else if let Some(form) = composer::workspace_form_mut(s, &draft) {
                            form.worktree.selected_ref = Some(name.clone());
                            form.worktree.checkout = false;
                        }
                        composer::clear_workspace_pr(s, &draft);
                        close(s, tx);
                    });
                    // Checking it out means working there.
                    if let Some(worktree) = holder {
                        item = item.badge(if worktree.contains_cwd {
                            tr(lang, "プロジェクトディレクトリ内")
                        } else {
                            tr(lang, "ワークツリー内")
                        });
                    }
                    menu = menu.item(item);
                }
            }
            result => {
                let message = match result {
                    None => tr(lang, "検索中..."),
                    Some(Err(error)) => error,
                    _ => tr(lang, "一致するブランチがありません。"),
                };
                menu = menu.item(MenuItem::new(message.to_owned()).disabled(true));
            }
        }
        menu.on_close_tx(close)
            .build(kit, layer)
            .shrink()
            .min_w(0.0)
    }
}

const PROJECT_SEARCH: &str = "new-workspace-project-search";

fn profile_glyph(profile: &crate::terminal::Profile, t: &Theme) -> El {
    let provider = crate::terminal_profiles::icon_key(profile).unwrap_or_default();
    crate::plugin_icons::agent_provider_glyph_or(
        &provider,
        None,
        metrics::ICON_SM,
        t.foreground_muted,
        &icons::SQUARE_TERMINAL,
    )
}
