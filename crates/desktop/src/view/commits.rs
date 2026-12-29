//! The commits below the list of changes (upstream `git/commits-section`).
use paseo_protocol::checkout::CheckoutCommit;
use rune::{El, GrowthSpec, ScrollSpec, col, el, icon, row, text};

use super::ScrollBarExt;
use crate::commits::CommitList;
use crate::i18n::{Lang, tr, tr_en, trf};
use crate::theme::{Theme, type_scale};
use crate::{State, icons};

const ROW_HEIGHT: f32 = 28.;
const MARKER: f32 = 8.;
const RAIL: f32 = 2.;

/// Nothing for a host that does not list commits. The list takes up to half of the `panel`, so
/// that the changed files keep some room.
pub(super) fn section(state: &State, panel: &str, t: &Theme) -> Option<El> {
    if !state.host_lists_commits() {
        return None;
    }
    let lang = state.settings.lang();
    let open = state.commits_open();
    let listed = state.commits().and_then(|commits| commits.listed.as_ref());
    let count = match listed {
        Some(Ok(listed)) => Some(listed.of_workspace().count()),
        _ => None,
    };
    let chevron = if open {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    let title = tr_en(lang, "コミット", "Commits");
    let header = row()
        .key("commits-section-header")
        .role("button")
        .label(title)
        .expanded(open)
        .focusable(true)
        .w_full()
        .px(8.)
        .py(8.)
        .gap(8.)
        .center_y()
        .child(icon(chevron, 14.).color(t.foreground_muted))
        .child(text(title).font(type_scale::base()).color(t.foreground))
        .children(count.map(|count| {
            let count = count.to_string();
            text(count.clone())
                .label(trf(lang, "ワークスペースのコミット数: {0}", &[&count]))
                .font(type_scale::sm())
                .color(t.foreground_muted)
        }))
        .on_press(State::toggle_commits);
    let mut section = col()
        .key("commits-section")
        .w_full()
        .shrink()
        .min_h(0.)
        .border_sides([1., 0., 0., 0.], t.border)
        .child(header);
    let height = rune::memo::layout_with(panel, |rect| rect[3]).unwrap_or(0.);
    if height > 0. {
        section = section.max_h(height / 2.);
    }
    if !open {
        return Some(section);
    }
    let message = |label: String| {
        text(label)
            .key("commits-section-message")
            .px(8.)
            .pb(8.)
            .font(type_scale::sm())
            .color(t.foreground_muted)
            .wrap()
    };
    Some(section.child(match listed {
        None => message(tr(lang, "コミットを読み込み中…").into()),
        Some(Err(_)) => {
            message(tr(lang, "コミットの読み込みに失敗しました").into()).color(t.status_danger)
        }
        Some(Ok(listed)) if count == Some(0) => {
            let base = base_name(listed, lang);
            message(trf(lang, "{0} より先のコミットはまだありません", &[&base]))
        }
        Some(Ok(listed)) => list(listed, lang, t),
    }))
}

/// Upstream `normalizeBranchOptionName`.
fn base_name(listed: &CommitList, lang: Lang) -> String {
    let base = listed.base.as_deref().unwrap_or_default().trim();
    match super::header_actions::base_label(base) {
        "" | "HEAD" => tr_en(lang, "ベース", "base").into(),
        name => name.to_owned(),
    }
}

fn list(listed: &CommitList, lang: Lang, t: &Theme) -> El {
    let commits: Vec<_> = listed.of_workspace().cloned().collect();
    let keys: Vec<_> = commits.iter().map(|commit| row_key(&commit.sha)).collect();
    let (count, now, t) = (commits.len(), crate::pull_request::now_millis(), *t);
    let rows = col()
        .key("commits-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .instant_changes()
        .virtual_rows(
            count,
            ROW_HEIGHT,
            move |_: &State, index| keys[index].clone().into(),
            move |_: &State, index| {
                let ends = (index == 0, index + 1 == count);
                commit_row(&commits[index], ends, now, lang, &t)
            },
        );
    col()
        .key("commits-list")
        .w_full()
        .shrink()
        .min_h(0.)
        .scroll(ScrollSpec::default())
        .child(rows)
        .with_scroll_bar(&t)
}

fn row_key(sha: &str) -> String {
    format!("commit-row-{sha}")
}

fn commit_row(commit: &CheckoutCommit, ends: (bool, bool), now: i64, lang: Lang, t: &Theme) -> El {
    let age = crate::locale_time::format_time_ago(&commit.author_date, now, lang);
    let sha = commit.sha.clone();
    row()
        .key(row_key(&commit.sha))
        .role("button")
        .label(format!("{} {}", commit.short_sha, commit.subject))
        .w_full()
        .h(ROW_HEIGHT)
        .px(8.)
        .gap(8.)
        .center_y()
        .hover_fill(t.surface_hover)
        .child(graph_node(commit.is_on_remote, ends, t))
        .child(
            text(commit.short_sha.clone())
                .font(type_scale::code())
                .color(t.foreground_muted)
                .w(70.)
                .truncate(),
        )
        .child(
            text(commit.subject.clone())
                .font(type_scale::base())
                .color(t.foreground)
                .grow(1.)
                .min_w(0.)
                .truncate(),
        )
        .children(age.map(|age| text(age).font(type_scale::sm()).color(t.foreground_muted)))
        .child(icon(&icons::CHEVRON_RIGHT, 14.).color(t.foreground_muted))
        .on_press(move |state: &mut State| state.open_commit(&sha))
}

/// The commit on the line through all of them. It is hollow until it is pushed.
fn graph_node(pushed: bool, (first, last): (bool, bool), t: &Theme) -> El {
    let middle = ROW_HEIGHT / 2.;
    let top = if first { middle } else { 0. };
    let bottom = if last { middle } else { 0. };
    let rail = (!(first && last)).then(|| {
        el().absolute((MARKER - RAIL) / 2., top)
            .w(RAIL)
            .h(ROW_HEIGHT - top - bottom)
            .fill(t.accent)
    });
    let marker = el()
        .absolute(0., middle - MARKER / 2.)
        .size(MARKER, MARKER)
        .radius(MARKER / 2.)
        .fill(if pushed { t.accent } else { t.surface0 })
        .border(2., t.accent);
    el().w(MARKER).h(ROW_HEIGHT).children(rail).child(marker)
}
