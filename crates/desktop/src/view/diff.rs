//! The unified and split diffs of the working tree, which the Changes list shares, and of commits.
use crate::{
    State,
    commits::CommitContent,
    explorer::{
        ChangesSurface, DiffDocument as Document, DiffMenu, DiffSource, DiffView, ExplorerTab,
        PendingDiscard,
    },
    i18n::{Lang, tr, trf},
    icons,
    preferences::DiffLayout,
    sidebar_model::compact_count,
    theme::{Theme, type_scale},
};
use paseo_protocol::ReviewCommentSide;
use paseo_protocol::checkout::{DiffLine, DiffLineType, ParsedDiffFile};
use rune::{
    El, GrowthSpec, Phase, PointerButton, PointerEvent, PointerPress, ScrollSpec, SelectionChange,
    Span, Tx, col, el, icon, row, spacer, text,
};
use rune_kit::{
    Kit, Menu, MenuItem, context_menu,
    syntax::{Syntax, SyntaxTheme},
};

use super::ScrollBarExt;
use super::explorer::{comparison_menu, discard_dialog, error_row, other_comparison_link};
use super::review::{FileReview, feedback, number_column};
use crate::sideways::FileScroll;
use rows::{Rows, Shown};
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

mod rows;

pub(super) fn panel(state: &State, copy: u32, t: &Theme, kit: &Kit, layer: &mut Vec<El>) -> El {
    let lang = state.settings.lang();
    let whitespace = if state.prefs.hides_whitespace() {
        tr(lang, "空白を表示")
    } else {
        tr(lang, "空白を非表示")
    };
    let wrapping = if state.prefs.wraps_diffs() {
        tr(lang, "長い行をスクロール")
    } else {
        tr(lang, "長い行を折り返す")
    };
    let toolbar = row()
        .w_full()
        .center_y()
        .px(8.)
        .py(4.)
        .border_sides([0., 0., 1., 0.], t.border)
        .child(comparison_menu(
            state,
            ChangesSurface::Diff(copy),
            t,
            kit,
            layer,
        ))
        .child(spacer())
        .child(
            toolbar_button("changes-toggle-whitespace", whitespace, t)
                .on_press(State::toggle_diff_whitespace),
        )
        .child(
            toolbar_button("changes-toggle-wrap-lines", wrapping, t)
                .on_press(|state: &mut State| state.prefs.toggle_diff_wrapping()),
        )
        .children(layout_button("changes-toggle-layout", state, t));
    discard_dialog(state, ChangesSurface::Diff(copy), t, kit, layer);
    // The explorer's own tabs show the error while they are open.
    let error = state
        .explorer_model()
        .and_then(|m| m.error.as_deref())
        .filter(|_| {
            !state.explorer_visible()
                || !matches!(
                    state.explorer_tab(),
                    ExplorerTab::Files | ExplorerTab::Changes
                )
        });
    col()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .w_full()
        .child(toolbar)
        .children(error.map(|error| error_row(lang, error, t)))
        .child(document(state, &Document::Working(copy), t, kit, layer))
        .children(feedback(state, t, kit, layer))
}

/// What one commit changed (upstream `CommitDiffPanel`).
pub(super) fn commit_panel(
    state: &State,
    sha: &str,
    copy: u32,
    t: &Theme,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let button = layout_button("commit-diff-toggle-layout", state, t);
    let toolbar = button.map(|button| {
        row()
            .key("commit-diff-toolbar")
            .w_full()
            .center_y()
            .px(8.)
            .py(4.)
            .border_sides([0., 0., 1., 0.], t.border)
            .child(spacer())
            .child(button)
    });
    let document = document(
        state,
        &Document::Commit(sha.to_owned(), copy),
        t,
        kit,
        layer,
    );
    col()
        .key("commit-diff-panel")
        .grow(1.)
        .shrink()
        .min_h(0.)
        .w_full()
        .children(toolbar)
        .child(document)
}

fn toolbar_button(key: &'static str, label: &'static str, t: &Theme) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .px(8.)
        .py(4.)
        .hover_fill(t.surface_hover)
        .child(text(label).font(type_scale::sm()).color(t.foreground))
}

/// A narrow window has no room for two sides (upstream `resolveDiffLayout`).
fn layout_of(state: &State) -> DiffLayout {
    if state.narrow_window.get() == Some(true) {
        DiffLayout::Unified
    } else {
        state.prefs.diff_layout()
    }
}

fn layout_button(key: &'static str, state: &State, t: &Theme) -> Option<El> {
    if state.narrow_window.get() == Some(true) {
        return None;
    }
    let label = match layout_of(state) {
        DiffLayout::Unified => "左右比較差分に切り替え",
        DiffLayout::Split => "ユニファイド差分に切り替え",
    };
    let button = toolbar_button(key, tr(state.settings.lang(), label), t);
    Some(button.on_press(|state: &mut State| state.prefs.toggle_diff_layout()))
}

fn view<'a>(state: &'a State, of: &Document) -> Option<&'a DiffView> {
    state.explorer_model()?.view(of)
}

fn view_mut<'a>(state: &'a mut State, of: &Document) -> &'a mut DiffView {
    state.explorer_model_mut().view_mut(of)
}

fn document(state: &State, of: &Document, t: &Theme, kit: &Kit, layer: &mut Vec<El>) -> El {
    let split = layout_of(state) == DiffLayout::Split;
    let side = view(state, of).map_or(Some(ReviewCommentSide::New), |view| view.side);
    let side = side.filter(|_| split);
    let [changed, pressed, moved, menu, shown] = [(); 5].map(|()| of.clone());
    let document = document_body(state, of, side, t, kit)
        .selection_group(true)
        .on_selection_change(move |state: &mut State, change, tx| {
            if split {
                selection_changed(state, &changed, change, tx);
            } else {
                tx.live_only();
            }
        })
        .on_any_press(move |state: &mut State, button, at, tx| {
            let view = view_mut(state, &pressed);
            if split && button == PointerButton::Primary {
                view.drag = side_at(at);
                show_side(view, Some(side_at(at)), tx);
            } else {
                tx.live_only();
            }
        })
        .on_pointer_move_local(move |state: &mut State, at, tx| {
            let view = view_mut(state, &moved);
            if split && at.pressing {
                let side = Some(view.drag).filter(|side| *side == side_at(at));
                show_side(view, side, tx);
            } else {
                tx.live_only();
            }
        })
        .on_secondary_press(move |state: &mut State, point, tx| {
            open_menu(state, &menu, point, None, tx)
        })
        .on_layout(move |state: &mut State, [_, _, width, _]| {
            let sideways = state.explorer_model_mut().sideways.get_mut();
            sideways.entry(shown.clone()).or_default().viewport = width;
        })
        .with_scroll_bar(t);
    source_menu(state, of, document, kit, layer)
}

/// How high the header of a file is (upstream `DIFF_FILE_HEADER_HEIGHT`).
const HEADER: f32 = 30.;
/// How high the scroll bar at the end of a file is.
const SIDEWAYS_BAR: f32 = 10.;

/// The keys of the source of a line, by the side of a split diff it is on.
const OLD_SOURCE: &str = "diff-source-old";
const NEW_SOURCE: &str = "diff-source-new";
/// The key of a line of a unified diff.
const SOURCE: &str = "diff-source";

/// Shows the selection on `side` of a split diff, or on both.
fn show_side(view: &mut DiffView, side: Option<ReviewCommentSide>, tx: &mut Tx) {
    if std::mem::replace(&mut view.side, side) == side {
        tx.live_only();
    }
}

/// The side of a split diff the pointer is on.
fn side_at(at: PointerEvent) -> ReviewCommentSide {
    if at.x < at.w / 2. {
        ReviewCommentSide::Old
    } else {
        ReviewCommentSide::New
    }
}

/// The side where a drag through both sides ended. Beside a line that only one side has, it stays
/// on that.
fn dragged_to(state: &State, of: &Document, view: &DiffView) -> ReviewCommentSide {
    view.ended.unwrap_or_else(|| shown_side(state, of))
}

/// Cmd+A after a drag through both sides selects the one where that ended.
fn selection_changed(state: &mut State, of: &Document, change: &SelectionChange, tx: &mut Tx) {
    let view = view_mut(state, of);
    let dragged = std::mem::replace(&mut view.dragging, change.dragging());
    // The release of a drag is told as a change as well.
    let by_keys = !dragged && !change.dragging() && !change.cleared();
    if let Some(selected) = change.virtual_document_selection()
        && !by_keys
    {
        view.ended = rows::side_at(selected.focus());
    }
    if by_keys && view.side.is_none() {
        let view = view.clone();
        let side = dragged_to(state, of, &view);
        show_side(view_mut(state, of), Some(side), tx);
    } else {
        tx.live_only();
    }
}

fn open_menu(
    state: &mut State,
    of: &Document,
    point: PointerPress,
    line: Option<DiffSource>,
    tx: &Tx,
) {
    let selected = tx.text_selection();
    let selected = selected.map(|selection| selection.text().to_owned());
    let selected = selected.filter(|source| !source.is_empty());
    view_mut(state, of).menu = Some(DiffMenu {
        point,
        selected,
        line,
        file: None,
    });
}

/// The menu of the header of a file (upstream `FileHeaderMenu`).
fn file_menu(state: &State, file: &ParsedDiffFile, copy: u32, menu: Menu) -> Menu {
    let lang = state.settings.lang();
    let of = Document::Working(copy);
    let item = |key: &str, label: String, glyph, act: fn(&mut State, &str, &mut Tx)| {
        let (of, path) = (of.clone(), file.path.clone());
        MenuItem::new(label)
            .key(format!("diff-file-{key}"))
            .icon(glyph)
            .on_select_tx(move |state: &mut State, tx| {
                view_mut(state, &of).menu = None;
                act(state, &path, tx);
            })
    };
    let label = |label: &'static str| tr(lang, label).to_owned();
    let exists = !file.is_deleted;
    let mut menu = menu.label(tr(lang, "ファイル操作"));
    if exists {
        menu = menu
            .item(item(
                "open",
                label("ファイルを開く"),
                &icons::FILE_TEXT,
                |state, path, _| state.open_diff_file(path),
            ))
            .separator();
    }
    menu = menu
        .item(item(
            "copy-path",
            label("パスをコピー"),
            &icons::COPY,
            |state, path, tx| {
                if let Some(file) = state.diff_file(path) {
                    state.copy_file_path(file.absolute, false, tx);
                }
            },
        ))
        .item(item(
            "copy-relative-path",
            label("相対パスをコピー"),
            &icons::COPY,
            |state, path, tx| {
                if let Some(file) = state.diff_file(path) {
                    let path = file.in_workspace.unwrap_or_else(|| path.to_owned());
                    state.copy_file_path(path, true, tx);
                }
            },
        ));
    if state.row_actions.local {
        let label = trf(lang, "{0}で表示", &[crate::editors::FILE_MANAGER.1]);
        menu = menu.item(item(
            "reveal",
            label,
            &icons::FOLDER_OPEN,
            |state, path, _| {
                if let Some(file) = state.diff_file(path) {
                    state.reveal_in_file_manager(file.absolute);
                }
            },
        ));
    }
    if exists {
        menu = menu.item(item(
            "download",
            label("ダウンロード"),
            &icons::DOWNLOAD,
            |state, path, _| {
                if let Some(file) = state.diff_file(path) {
                    state.explorer_download(file.target());
                }
            },
        ));
        if state.file_chat().is_some() {
            let glyph = icons::named("message-square-plus");
            menu = menu.item(item(
                "add-to-chat",
                label("チャットに追加"),
                glyph,
                |state, path, _| {
                    if let Some(file) = state.diff_file(path) {
                        state.explorer_add_to_chat(file.target());
                    }
                },
            ));
        }
        if state.explorer_can_duplicate() {
            let glyph = icons::named("copy-plus");
            menu = menu.separator().item(item(
                "duplicate",
                label("複製"),
                glyph,
                |state, path, _| state.duplicate_diff_file(path),
            ));
        }
    }
    if state.can_discard_changes() {
        let pending = PendingDiscard {
            surface: ChangesSurface::Diff(copy),
            path: file.path.clone(),
            old_path: file.old_path.clone(),
        };
        menu = menu.separator().item(
            MenuItem::new(label("変更を破棄"))
                .key("diff-file-revert")
                .icon(icons::named("undo-2"))
                .danger(true)
                .on_select(move |state: &mut State| {
                    view_mut(state, &of).menu = None;
                    state.request_discard(pending.clone());
                }),
        );
    }
    menu
}

/// The menu of the source (upstream `git/diff-document/source-context-menu`).
fn source_menu(state: &State, of: &Document, document: El, kit: &Kit, layer: &mut Vec<El>) -> El {
    let lang = state.settings.lang();
    let layout = layout_of(state);
    let key = document_key(state, of);
    let view = view(state, of);
    let open = view.and_then(|view| view.menu.as_ref());
    let copy = |key: &str, label: &'static str, source: Option<String>| {
        let of = of.clone();
        MenuItem::new(tr(lang, label).to_owned())
            .key(key)
            .disabled(source.is_none())
            .on_select_tx(move |state: &mut State, tx| {
                view_mut(state, &of).menu = None;
                if let Some(source) = source.clone() {
                    tx.copy(source);
                    let message = tr(state.settings.lang(), "コピーしました");
                    crate::sidebar_archive::toast(state, message);
                }
            })
    };
    let line = open.and_then(|menu| menu.line.as_ref());
    // Beside the lines, the side where the selection ends.
    let side = match line {
        Some(line) => line.side,
        None => open.and_then(|open| {
            open.selected.as_ref()?;
            let view = view?;
            Some(view.side.unwrap_or_else(|| dragged_to(state, of, view)))
        }),
    };
    let line = line.map(|line| line.content.clone());
    // The line stands in for a selection, as in upstream's GPUI surface.
    let selected = open.and_then(|menu| menu.selected.clone());
    let selected = selected.or_else(|| line.clone());
    let (all, closed) = (of.clone(), of.clone());
    let menu = context_menu("diff-source-menu", document, open.map(|menu| menu.point));
    let file = open.and_then(|menu| {
        let files = state.explorer_model()?.changes.as_ref()?.as_ref().ok()?;
        files
            .iter()
            .find(|file| Some(&file.path) == menu.file.as_ref())
    });
    let menu = match (of, file) {
        (Document::Working(copy), Some(file)) => file_menu(state, file, *copy, menu),
        _ => menu
            .label(tr(lang, "ソースの操作"))
            .item(copy("diff-source-copy", "コピー", selected))
            .item(copy("diff-source-copy-line", "行をコピー", line))
            .separator()
            .item(
                MenuItem::new(tr(lang, "すべて選択").to_owned())
                    .key("diff-source-select-all")
                    .on_select_tx(move |state: &mut State, tx| {
                        let shown = side.unwrap_or_else(|| shown_side(state, &all));
                        let view = view_mut(state, &all);
                        view.menu = None;
                        if layout == DiffLayout::Split {
                            view.side = Some(shown);
                        }
                        tx.select_all_text(key.clone());
                    }),
            ),
    };
    menu.on_close(move |state: &mut State| view_mut(state, &closed).menu = None)
        .build(kit, layer)
        // Without a height of its own the document would not scroll.
        .grow(1.)
        .shrink()
        .min_h(0.)
        .w_full()
}

/// The side to select all of when no line says which: the new one, unless it is empty.
fn shown_side(state: &State, of: &Document) -> ReviewCommentSide {
    let model = state.explorer_model();
    let (files, collapsed) = match of {
        Document::Working(_) => (
            model.and_then(|model| model.changes.as_ref()?.as_ref().ok()),
            view(state, of).map(|view| &view.collapsed),
        ),
        Document::Commit(sha, _) => match state.commit_content(sha) {
            CommitContent::Files(files) => (Some(files), None),
            _ => (None, None),
        },
    };
    let files = files.into_iter().flat_map(|files| files.iter());
    let shown =
        files.filter(|file| collapsed.is_none_or(|collapsed| !collapsed.contains(&file.path)));
    let mut lines = shown.flat_map(|file| &file.hunks).flat_map(|h| &h.lines);
    if lines.any(|line| matches!(line.r#type, DiffLineType::Add | DiffLineType::Context)) {
        ReviewCommentSide::New
    } else {
        ReviewCommentSide::Old
    }
}

fn document_key(state: &State, of: &Document) -> String {
    let (key, copy) = match of {
        Document::Working(copy) => (format!("working-diff-{}", state.selected_workspace), *copy),
        Document::Commit(sha, copy) => (format!("commit-diff-{sha}"), *copy),
    };
    match copy {
        0 => key,
        copy => format!("{key}:copy:{copy}"),
    }
}

fn line_menu(of: &Document, row: El, side: Option<ReviewCommentSide>, content: &str) -> El {
    let line = DiffSource {
        side,
        content: content.to_owned(),
    };
    let of = of.clone();
    row.on_secondary_press(move |state: &mut State, point, tx| {
        open_menu(state, &of, point, Some(line.clone()), tx)
    })
}

fn document_body(
    state: &State,
    of: &Document,
    side: Option<ReviewCommentSide>,
    t: &Theme,
    kit: &Kit,
) -> El {
    let lang = state.settings.lang();
    let document = col()
        .key(document_key(state, of))
        .grow(1.)
        .shrink()
        .min_h(0.)
        .w_full()
        .scroll(ScrollSpec::default());
    match of {
        Document::Working(_) => working_body(state, document, of, side, t, kit),
        Document::Commit(sha, _) => {
            let (notice, color) = match state.commit_content(sha) {
                CommitContent::Files(files) if !files.is_empty() => {
                    let rows = file_rows(state, of, files, &BTreeSet::new(), side, t, kit);
                    return document.child(rows);
                }
                CommitContent::Files(_) => ("変更はありません", t.foreground_muted),
                CommitContent::Loading => ("読み込み中...", t.foreground_muted),
                CommitContent::Unsupported => (
                    "コミット差分を表示するにはホストを更新してください。",
                    t.foreground_muted,
                ),
                CommitContent::Failed => ("差分の読み込みに失敗しました", t.destructive),
            };
            document.child(message(tr(lang, notice), t).color(color))
        }
    }
}

fn working_body(
    state: &State,
    mut document: El,
    of: &Document,
    side: Option<ReviewCommentSide>,
    t: &Theme,
    kit: &Kit,
) -> El {
    let lang = state.settings.lang();
    let Some(model) = state.explorer_model() else {
        return document.child(message(tr(lang, "変更を読み込み中..."), t));
    };
    if model.nothing_fits() {
        document.push_child(message(
            tr(lang, "この差分は大きすぎるためプレビューできません"),
            t,
        ));
    }
    let files = match &model.changes {
        None => return document.child(message(tr(lang, "変更を読み込み中..."), t)),
        Some(Err(error)) => return document.child(message(tr(lang, error), t)),
        Some(Ok(files)) => files,
    };
    if files.is_empty() && !model.diff_too_large {
        return document
            .child(message(tr(lang, "表示する変更はありません"), t))
            .children(other_comparison_link(state, ChangesSurface::Diff(0), t));
    }
    let none = BTreeSet::new();
    let collapsed = model.view(of).map_or(&none, |view| &view.collapsed);
    let rows = file_rows(state, of, files, collapsed, side, t, kit);
    document.child(rows)
}

/// The rows of the files. `side` is the one of a split diff that is selected in.
fn file_rows(
    state: &State,
    of: &Document,
    files: &Arc<Vec<ParsedDiffFile>>,
    collapsed: &BTreeSet<String>,
    side: Option<ReviewCommentSide>,
    t: &Theme,
    kit: &Kit,
) -> El {
    let layout = layout_of(state);
    let rows = Rc::new(Rows::new(of.clone(), files, layout, collapsed));
    let mut revision = DefaultHasher::new();
    Arc::as_ptr(files).hash(&mut revision);
    (layout == DiffLayout::Split).hash(&mut revision);
    let wrap = state.prefs.wraps_diffs();
    wrap.hash(&mut revision);
    let scrolls = state.explorer_model().map(|model| {
        let mut sideways = model.sideways.borrow_mut();
        let scope = match of {
            Document::Working(copy) => format!("{copy}-{}", state.diff_scope()),
            Document::Commit(sha, copy) => format!("{copy}-{sha}"),
        };
        sideways.entry(of.clone()).or_default().of(scope, files)
    });
    // Also while they wrap, files that are gone lose how far they were scrolled.
    let scrolls = scrolls.filter(|_| !wrap).unwrap_or_default();
    let headers: Vec<_> = rows.headers().collect();
    collapsed.hash(&mut revision);
    let (keys, source) = (rows.clone(), rows.clone());
    let palette = crate::theme::preview_syntax(t, &crate::theme::kit(t.dark));
    let (count, t, kit) = (rows.len(), *t, kit.clone());
    col()
        .key("diff-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .instant_changes()
        .virtual_rows(
            count,
            type_scale::code().line_height,
            move |_: &State, index| keys.key(index).into(),
            move |state: &State, index| {
                let scroll = scrolls.get(rows.file_index(index));
                diff_row(state, &rows, index, scroll, &palette, &t, &kit)
            },
        )
        .virtual_sticky_headers(headers)
        .virtual_document_copy(revision.finish(), move |selected| {
            source.selected(selected.start(), selected.end(), side)
        })
}

fn diff_row(
    state: &State,
    rows: &Rows,
    index: usize,
    scroll: Option<&FileScroll>,
    palette: &SyntaxTheme,
    t: &Theme,
    kit: &Kit,
) -> El {
    use ReviewCommentSide::{New, Old};
    let lang = state.settings.lang();
    let of = rows.document();
    let tab = match of {
        Document::Working(copy) => Some(*copy),
        Document::Commit(..) => None,
    };
    let working = tab.is_some();
    let selected = view(state, of).map_or(Some(New), |view| view.side);
    let (file, shown) = rows.row(index);
    let review = FileReview {
        lang,
        path: &file.path,
        writable: working,
        comments: if working {
            state.review_comments()
        } else {
            &[]
        },
        editor: state.review_editor().filter(|_| working),
        t,
        kit,
    };
    let gutter = gutter_width(file);
    let bar = scroll.filter(|_| rows.ends_file(index)).and_then(|scroll| {
        sideways_bar(rows.file_index(index), scroll, gutter, rows.layout(), kit)
    });
    match shown {
        Shown::File => {
            let view = view(state, of);
            let collapsed = view.is_some_and(|view| view.collapsed.contains(&file.path));
            let working = tab.map(|tab| (tab, collapsed));
            let mut header = header(lang, rows.key(index), file, working, t);
            if working.is_some()
                && !file.is_deleted
                && let Some(at) = state.diff_file(&file.path)
            {
                header = header.drag_payload(crate::composer::DraggedFile {
                    workspace: state.selected_workspace.clone(),
                    path: at.target().to_owned(),
                });
            }
            let scroll = scroll.filter(|_| !collapsed && !file.hunks.is_empty());
            header.children(scroll.map(|scroll| sideways_viewport(scroll, gutter, rows.layout())))
        }
        Shown::Notice(notice) => message(tr(lang, notice), t),
        Shown::Hunk(title) => {
            let header = hunk_header(of, title, gutter, rows.layout(), selected, scroll, t);
            scrolls_file(header, scroll)
        }
        Shown::Unified(line, numbers) => {
            let [old, new] = numbers;
            let (side, number) = match line.r#type {
                DiffLineType::Remove => (Old, old),
                _ => (New, new),
            };
            let gutter = review.gutter(line.r#type, gutter, side, number);
            let source = source_text(line, scroll, t, palette).key(SOURCE);
            let source = source_cell(source, scroll);
            let cell = line_cell(line, gutter, source, t).w_full();
            let cell = scrolls_file(cell, scroll);
            col()
                .w_full()
                .child(line_menu(of, cell, Some(side), &line.content))
                .children(review.thread(side, number))
                .children(bar)
        }
        Shown::Split([left, right], [old, new]) => {
            let threads = [
                left.and_then(|_| review.thread(Old, old)),
                right.and_then(|_| review.thread(New, new)),
            ];
            let commented = threads.iter().any(Option::is_some).then(|| {
                row().w_full().items_start().children(
                    threads.map(|thread| thread.unwrap_or_else(col).w(0.).grow(1.).min_w(0.)),
                )
            });
            let cells = row()
                .w_full()
                .child(split_cell(
                    of,
                    (left, old),
                    Old,
                    selected,
                    &review,
                    (gutter, scroll),
                    palette,
                ))
                .child(
                    split_cell(
                        of,
                        (right, new),
                        New,
                        selected,
                        &review,
                        (gutter, scroll),
                        palette,
                    )
                    .border_sides([0., 0., 0., 1.], t.border),
                );
            let cells = scrolls_file(cells, scroll);
            col()
                .w_full()
                .child(cells)
                .children(commented)
                .children(bar)
        }
    }
}

/// How wide the line numbers of a file are (upstream `lineNumberGutterWidth`).
fn gutter_width(file: &ParsedDiffFile) -> f32 {
    let ends = file.hunks.iter().flat_map(|hunk| {
        [
            hunk.old_start + hunk.old_count,
            hunk.new_start + hunk.new_count,
        ]
    });
    let longest = ends.fold(0., f64::max) as u64;
    let digits = longest.to_string().len().max(2);
    digits as f32 * (type_scale::code().size * 0.62).ceil() + 12.
}

/// How wide what scrolls the lines of a file is: as the diff, and what does not fit. The header of
/// a hunk has all of that, a line one side if it is split.
fn sideways_width(scroll: &FileScroll, gutter: f32, layout: DiffLayout) -> f32 {
    let side = match layout {
        DiffLayout::Unified => scroll.viewport,
        DiffLayout::Split => scroll.viewport / 2.,
    };
    let more = (scroll.lines - side).max(scroll.hunks - scroll.viewport);
    scroll.viewport + (gutter + 2. * SOURCE_PADDING + more).max(0.)
}

/// A wheel over the lines of a file scrolls all of them.
fn scrolls_file(lines: El, scroll: Option<&FileScroll>) -> El {
    match scroll {
        Some(scroll) => lines.wheel_scrolls(scroll.key.clone()),
        None => lines,
    }
}

/// The source of a line, which moves inside its cell where it does not wrap.
fn source_cell(source: El, scroll: Option<&FileScroll>) -> El {
    let Some(scroll) = scroll else {
        return row()
            .w(0.)
            .grow(1.)
            .min_w(0.)
            .pr(SOURCE_PADDING)
            .child(source);
    };
    // The space after it is where it ends, see `sideways_width`.
    let source = source.live_offset(&scroll.moved);
    row().w(0.).grow(1.).min_w(0.).clip_soft(0.).child(source)
}

/// Scrolls the lines of a file, from its header: that stays while any of them shows.
fn sideways_viewport(scroll: &FileScroll, gutter: f32, layout: DiffLayout) -> El {
    let (moved, thumb) = (scroll.moved.clone(), scroll.thumb.clone());
    let (scrolled, left) = (scroll.key.clone(), -moved.get()[0]);
    row()
        .key(scroll.key.clone())
        .pin(Some(0.), None, Some(0.), Some(0.))
        .h(1.)
        .scroll_x()
        .on_mount(move |_: &mut State, tx| tx.scroll_to_x(scrolled.clone(), left))
        .on_scroll_offset(move |at| {
            let ([left, _], [max, _], [width, _]) = (at.offset, at.max, at.viewport);
            moved.set([-left, 0.]);
            let room = width - thumb_width(width, width + max);
            thumb.set([left / max.max(1.) * room, 0.]);
        })
        .child(el().w(sideways_width(scroll, gutter, layout)).h(1.))
}

/// How wide the thumb of the scroll bar of a file is.
fn thumb_width(viewport: f32, content: f32) -> f32 {
    (viewport * viewport / content.max(1.)).clamp(24_f32.min(viewport), viewport)
}

/// The scroll bar below the last line of a file, if its lines do not fit. It always shows, so it
/// covers none of them.
fn sideways_bar(
    file: usize,
    scroll: &FileScroll,
    gutter: f32,
    layout: DiffLayout,
    kit: &Kit,
) -> Option<El> {
    let (viewport, content) = (scroll.viewport, sideways_width(scroll, gutter, layout));
    // Before the first layout, what fits is not known.
    if viewport <= 0. || content - viewport < 1. {
        return None;
    }
    let width = thumb_width(viewport, content);
    let (key, at) = (scroll.key.clone(), scroll.thumb.clone());
    let thumb = el()
        .w(width)
        .h(6.)
        .radius(3.)
        .fill(kit.c.border_base)
        .live_offset(&scroll.thumb);
    let bar = row()
        .key(format!("diff-sideways-bar-{file}"))
        .w_full()
        .h(SIDEWAYS_BAR)
        .center_y()
        .wheel_scrolls(key.clone())
        .on_drag(move |_: &mut State, drag, tx| {
            if drag.phase == Phase::Down {
                let grabbed = drag.x - at.get()[0];
                // A press beside the thumb brings it there.
                let on_thumb = (0. ..=width).contains(&grabbed);
                drag.data = if on_thumb { grabbed } else { width / 2. };
            }
            let part = (drag.x - drag.data) / (viewport - width).max(1.);
            tx.scroll_to_x(key.clone(), part.clamp(0., 1.) * (content - viewport));
            tx.live_only();
        })
        .child(thumb);
    Some(bar)
}

fn message(label: &str, t: &Theme) -> El {
    text(label.to_owned())
        .padding(16.)
        .font(type_scale::base())
        .color(t.foreground_muted)
        .wrap()
}

/// `working` tells of the header of a working diff which of its tabs it is in, and whether its file
/// is collapsed and can be discarded. That of a commit does nothing.
/// The header of a file (upstream `FileHeader`). That of the working diff folds the file.
fn header(
    lang: Lang,
    key: String,
    file: &ParsedDiffFile,
    working: Option<(u32, bool)>,
    t: &Theme,
) -> El {
    let path = file.path.clone();
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
    let (status, glyph, color) = if file.is_new {
        ("新規", "square-plus", t.status_success)
    } else if file.is_deleted {
        ("削除", "square-minus", t.status_danger)
    } else {
        ("変更", "square-dot", t.status_warning)
    };
    let status = tr(lang, status);
    let count = |sign: char, count: f64, color| {
        text(format!("{sign}{}", compact_count(count as u64)))
            .font(type_scale::sm())
            .color(color)
    };
    let stat = row()
        .gap(4.)
        .child(count('+', file.additions, t.status_success))
        .child(count('-', file.deletions, t.status_danger));
    let header = row()
        .key(key)
        .label(format!("{path} {status}"))
        .help(path.clone())
        .w_full()
        .h(HEADER)
        .pl(12.)
        .pr(8.)
        .gap(8.)
        .center_y()
        .fill(t.surface0)
        .border_sides([0., 0., 1., 0.], t.border_accent)
        .child(
            row()
                .grow(1.)
                .shrink()
                .min_w(0.)
                .gap(4.)
                .child(
                    text(name.to_owned())
                        .font(type_scale::base())
                        .color(t.foreground)
                        .shrink()
                        .min_w(0.)
                        .truncate(),
                )
                .child(
                    text(folder.to_owned())
                        .font(type_scale::base())
                        .color(t.foreground_muted)
                        .grow(1.)
                        .w(0.)
                        .min_w(0.)
                        .truncate(),
                ),
        )
        .child(stat)
        .child(icon(icons::named(glyph), 14.).color(color));
    let Some((tab, collapsed)) = working else {
        return header;
    };
    let target = path.clone();
    header
        .role("button")
        .expanded(!collapsed)
        .hover_fill(t.surface_hover)
        .on_press(move |state: &mut State| state.toggle_diff_file(tab, &path))
        .on_secondary_press(move |state: &mut State, point, _| {
            view_mut(state, &Document::Working(tab)).menu = Some(DiffMenu {
                point,
                selected: None,
                line: None,
                file: Some(target.clone()),
            });
        })
}

fn hunk_header(
    of: &Document,
    title: String,
    gutter: f32,
    layout: DiffLayout,
    selected: Option<ReviewCommentSide>,
    scroll: Option<&FileScroll>,
    t: &Theme,
) -> El {
    let header = text(title.clone())
        .font(type_scale::code())
        .grow(1.)
        .color(t.foreground_muted)
        .selectable(true);
    let header = match scroll {
        Some(_) => header,
        None => header.min_w(0.).wrap().wrap_anywhere(),
    };
    // A split diff has it on the old side only, as upstream.
    let header = match layout {
        DiffLayout::Unified => header.key(SOURCE),
        DiffLayout::Split => side_source(header, ReviewCommentSide::Old, selected, t),
    };
    let gutter = number_column(gutter, t);
    let header = beside_numbers(gutter, source_cell(header, scroll)).w_full();
    col().w_full().child(line_menu(of, header, None, &title))
}

fn split_cell(
    of: &Document,
    (line, number): (Option<&DiffLine>, u64),
    side: ReviewCommentSide,
    selected: Option<ReviewCommentSide>,
    review: &FileReview<'_>,
    (gutter, scroll): (f32, Option<&FileScroll>),
    palette: &SyntaxTheme,
) -> El {
    let cell = match line {
        Some(line) => {
            let gutter = review.gutter(line.r#type, gutter, side, number);
            let source = source_text(line, scroll, review.t, palette);
            let source = side_source(source, side, selected, review.t);
            let source = source_cell(source, scroll);
            line_menu(
                of,
                line_cell(line, gutter, source, review.t),
                Some(side),
                &line.content,
            )
        }
        None => row(),
    };
    cell.w(0.).grow(1.).min_w(0.)
}

/// The source on one side of a split diff.
fn side_source(
    source: El,
    side: ReviewCommentSide,
    selected: Option<ReviewCommentSide>,
    t: &Theme,
) -> El {
    let source = source.key(match side {
        ReviewCommentSide::Old => OLD_SOURCE,
        ReviewCommentSide::New => NEW_SOURCE,
    });
    // A selection goes through both sides, but is of one.
    if selected.is_none_or(|selected| side == selected) {
        source
    } else {
        source.selection_color(t.foreground.alpha(0.))
    }
}

fn source_text(
    line: &DiffLine,
    scroll: Option<&FileScroll>,
    t: &Theme,
    palette: &SyntaxTheme,
) -> El {
    // An empty text cannot be selected.
    let source = if line.content.is_empty() {
        text(" ").uncopied(0..1)
    } else {
        text(line.content.clone())
    };
    let source = source
        .font(type_scale::code())
        .grow(1.)
        .color(t.foreground)
        .spans(line_spans(line, palette, t.dark))
        .selectable(true);
    match scroll {
        Some(_) => source,
        None => source.min_w(0.).wrap().wrap_anywhere(),
    }
}

/// The space on both sides of the source of a line.
const SOURCE_PADDING: f32 = 8.;

fn beside_numbers(gutter: El, source: El) -> El {
    // The line at the end of the gutter is in the padding.
    let source = row()
        .w(0.)
        .grow(1.)
        .min_w(0.)
        .pl(SOURCE_PADDING - 1.)
        .child(source);
    row().child(gutter).child(source)
}

fn line_cell(line: &DiffLine, gutter: El, source: El, t: &Theme) -> El {
    let cell = beside_numbers(gutter, source).hover_group();
    match line.r#type {
        DiffLineType::Add => cell.fill(t.status_success.alpha(0.15)),
        DiffLineType::Remove => cell.fill(t.status_danger.alpha(0.1)),
        _ => cell,
    }
}

fn line_spans(line: &DiffLine, palette: &SyntaxTheme, dark: bool) -> Vec<Span> {
    let Some(tokens) = &line.tokens else {
        return Vec::new();
    };
    let (class, tag) =
        crate::theme::syntax_class_tag(crate::theme::appearance().syntax_theme, dark);
    let mut spans = Vec::new();
    let mut offset = 0;
    for token in tokens {
        let start = offset;
        offset += token.text.len();
        if line.content.get(start..offset) != Some(token.text.as_str()) {
            return Vec::new();
        }
        if start == offset {
            continue;
        }
        let color = match token.style.0.as_deref().unwrap_or_default() {
            "keyword" => palette.color(Syntax::Keyword),
            "type" => palette.color(Syntax::Type),
            "comment" | "meta" => palette.color(Syntax::Comment),
            "string" => palette.color(Syntax::String),
            "regexp" => palette.color(Syntax::Regex),
            "link" => palette.color(Syntax::Link),
            "function" | "definition" => palette.color(Syntax::Function),
            "number" | "literal" | "escape" => palette.color(Syntax::Number),
            "attribute" => palette.color(Syntax::Attribute),
            "property" => palette.color(Syntax::Property),
            "operator" => palette.color(Syntax::Operator),
            "variable" => palette.color(Syntax::Variable),
            "punctuation" => palette.color(Syntax::Punctuation),
            "heading" => palette.color(Syntax::Heading),
            "class" => class,
            "tag" => tag,
            _ => continue,
        };
        let mut span = Span::new(start, offset);
        span.color = Some(color);
        spans.push(span);
    }
    if offset != line.content.len() {
        spans.clear();
    }
    spans
}

/// The lines beside each other in a split diff, by their index.
fn split_rows(lines: &[DiffLine]) -> Vec<[Option<usize>; 2]> {
    let mut rows = Vec::new();
    let (mut left, mut right) = (0, 0);
    for (index, line) in lines.iter().enumerate() {
        match line.r#type {
            DiffLineType::Header => continue,
            DiffLineType::Context => {
                rows.push([Some(index); 2]);
                left = rows.len();
                right = rows.len();
            }
            DiffLineType::Remove | DiffLineType::Add => {
                // Each side fills its next available row until context realigns them.
                let removed = line.r#type == DiffLineType::Remove;
                let (row, side) = if removed {
                    (&mut left, 0)
                } else {
                    (&mut right, 1)
                };
                if *row == rows.len() {
                    rows.push([None; 2]);
                }
                rows[*row][side] = Some(index);
                *row += 1;
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiffLineType::*;

    #[test]
    fn spans_require_exact_utf8_content() {
        let palette = SyntaxTheme::neutral(false);
        let mut line = DiffLine {
            r#type: Add,
            content: "猫fn".into(),
            tokens: Some(vec![paseo_protocol::checkout::HighlightToken {
                text: "猫fn".into(),
                style: Some("keyword".into()).into(),
            }]),
        };
        assert_eq!(line_spans(&line, &palette, false).len(), 1);
        for mismatch in ["猫fn!", "猫if", "猫猫"] {
            line.content = mismatch.into();
            assert!(line_spans(&line, &palette, false).is_empty());
        }
    }

    fn pairs(types: &[DiffLineType]) -> Vec<(Option<usize>, Option<usize>)> {
        let lines: Vec<_> = types
            .iter()
            .enumerate()
            .map(|(i, &kind)| DiffLine {
                r#type: kind,
                content: i.to_string(),
                tokens: None,
            })
            .collect();
        let rows = split_rows(&lines).into_iter();
        rows.map(|[left, right]| (left, right)).collect()
    }

    #[test]
    fn only_removed() {
        assert_eq!(pairs(&[Remove, Remove]), [(Some(0), None), (Some(1), None)]);
    }

    #[test]
    fn only_added() {
        assert_eq!(pairs(&[Add, Add]), [(None, Some(0)), (None, Some(1))]);
    }

    #[test]
    fn context_appears_on_both_sides_without_header() {
        assert_eq!(pairs(&[Header, Context]), [(Some(1), Some(1))]);
    }

    #[test]
    fn unequal_runs_realign_at_context() {
        assert_eq!(
            pairs(&[Remove, Remove, Add, Context, Remove, Add, Add]),
            [
                (Some(0), Some(2)),
                (Some(1), None),
                (Some(3), Some(3)),
                (Some(4), Some(5)),
                (None, Some(6)),
            ]
        );
    }

    #[test]
    fn diff_tokens_follow_the_selected_syntax_palette() {
        use crate::preferences::{AppSettings, SyntaxThemeId};
        use crate::theme::{self, appearance, install_appearance};

        let original = appearance();
        let mut settings = AppSettings::default();
        settings.syntax_theme = SyntaxThemeId::One;
        install_appearance(theme::Appearance::from_settings(&settings));
        // (text, token style, light colour, dark colour) from the One palette.
        let tokens = [
            ("kw ", "keyword", "#a626a4", "#c678dd"),
            ("ty ", "type", "#c18401", "#e5c07b"),
            ("cm ", "comment", "#a0a1a7", "#5c6370"),
            ("mt ", "meta", "#a0a1a7", "#5c6370"),
            ("st ", "string", "#50a14f", "#98c379"),
            ("rx ", "regexp", "#50a14f", "#98c379"),
            ("ln ", "link", "#50a14f", "#98c379"),
            ("fn ", "function", "#4078f2", "#61afef"),
            ("df ", "definition", "#4078f2", "#61afef"),
            ("nm ", "number", "#986801", "#d19a66"),
            ("lt ", "literal", "#986801", "#d19a66"),
            ("es ", "escape", "#986801", "#d19a66"),
            ("at ", "attribute", "#986801", "#d19a66"),
            ("pr ", "property", "#986801", "#d19a66"),
            ("op ", "operator", "#0184bc", "#56b6c2"),
            ("vr ", "variable", "#383a42", "#abb2bf"),
            ("pn ", "punctuation", "#383a42", "#abb2bf"),
            ("hd ", "heading", "#4078f2", "#61afef"),
            ("cl ", "class", "#c18401", "#e5c07b"),
            ("tg ", "tag", "#e45649", "#e06c75"),
        ];
        for dark in [false, true] {
            let palette = theme::preview_syntax(theme::theme(dark), &theme::kit(dark));
            let line = DiffLine {
                r#type: Add,
                content: tokens.iter().map(|(text, ..)| *text).collect(),
                tokens: Some(
                    tokens
                        .iter()
                        .map(
                            |(text, style, ..)| paseo_protocol::checkout::HighlightToken {
                                text: (*text).into(),
                                style: Some((*style).into()).into(),
                            },
                        )
                        .collect(),
                ),
            };
            let spans = line_spans(&line, &palette, dark);
            assert_eq!(spans.len(), tokens.len(), "dark={dark}");
            for (span, (_, style, light, dark_color)) in spans.iter().zip(&tokens) {
                let hex = if dark { dark_color } else { light };
                assert_eq!(
                    span.color,
                    Some(rune::color::hex(hex).unwrap()),
                    "{style} should use {hex} (dark={dark})"
                );
            }
        }
        settings.syntax_theme = SyntaxThemeId::Github;
        install_appearance(theme::Appearance::from_settings(&settings));
        let github = [
            ("cl ", "class", "#953800", "#ffa657"),
            ("tg ", "tag", "#116329", "#7ee787"),
        ];
        for dark in [false, true] {
            let palette = theme::preview_syntax(theme::theme(dark), &theme::kit(dark));
            let line = DiffLine {
                r#type: Add,
                content: github.iter().map(|(text, ..)| *text).collect(),
                tokens: Some(
                    github
                        .iter()
                        .map(
                            |(text, style, ..)| paseo_protocol::checkout::HighlightToken {
                                text: (*text).into(),
                                style: Some((*style).into()).into(),
                            },
                        )
                        .collect(),
                ),
            };
            let spans = line_spans(&line, &palette, dark);
            assert_eq!(spans.len(), github.len(), "dark={dark}");
            for (span, (_, style, light, dark_color)) in spans.iter().zip(&github) {
                let hex = if dark { dark_color } else { light };
                assert_eq!(
                    span.color,
                    Some(rune::color::hex(hex).unwrap()),
                    "GitHub {style} should use {hex} (dark={dark})"
                );
            }
        }
        install_appearance(original);
    }

    #[test]
    fn the_line_numbers_take_as_much_as_the_longest_of_the_file() {
        let file = |old_start, new_start| ParsedDiffFile {
            path: "a".into(),
            old_path: None,
            is_new: false,
            is_deleted: false,
            additions: 0.,
            deletions: 0.,
            hunks: vec![paseo_protocol::checkout::DiffHunk {
                old_start,
                old_count: 3.,
                new_start,
                new_count: 3.,
                lines: Vec::new(),
            }],
            status: None,
        };
        let digit = (type_scale::code().size * 0.62).ceil();
        let digits = |old, new| (gutter_width(&file(old, new)) - 12.) / digit;
        assert_eq!(digits(1., 1.), 2.);
        assert_eq!(digits(10., 97.), 3.);
        assert_eq!(digits(12_345., 1.), 5.);
    }
}
