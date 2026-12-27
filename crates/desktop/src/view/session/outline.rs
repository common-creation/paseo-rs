//! The prompt rail lives in the left gutter of the parent timeline.
use std::ops::Range;
use std::time::Duration;

use paseo_protocol::AgentTimelinePrompt;
use rune::{Align, Color, Curve, Easing, El, ScrollSpec, Side, Spring, Tx, col, el, row, text};

use super::{
    AgentSession, SENT_ATTACHMENT, State, Theme, TimelineEntry, TimelineKind, metrics, type_scale,
};
use crate::view::ScrollBarExt;

const MIN_PANE: f32 = 918.0;
use super::TIMELINE_PADDING as PANE_PADDING;
const RAIL: f32 = 36.0;
const RAIL_LEFT: f32 = 8.0;
const SLOT: f32 = 8.0;
const DURATION: f32 = 0.14;
/// Upstream `CHAT_OUTLINE_MAX_TICKS`: a longer conversation caps the rail and opens a list.
const MAX_TICKS: usize = 24;
const LIST_WIDTH: f32 = 320.0;
const LIST_ROW_HEIGHT: f32 = 28.0;
const LIST_VISIBLE_ROWS: usize = 11;
const LIST_PADDING_Y: f32 = 4.0;
const LIST_HEIGHT: f32 = LIST_VISIBLE_ROWS as f32 * LIST_ROW_HEIGHT + LIST_PADDING_Y * 2.0;
const POPOVER_GAP: f32 = 4.0;
const LIST_CLOSE_GRACE_MS: u64 = 160;

#[derive(Default)]
pub(crate) struct Outline {
    pub size: [f32; 2],
    pub hovered: Option<usize>,
    focused: Option<usize>,
    /// The pointer is over the rail (with the same grace as the list).
    rail_hovered: bool,
    /// The pointer is over the capped outline's prompt list.
    list_hovered: bool,
    /// Focus is inside the capped outline's prompt list.
    list_focused: bool,
    /// The capped outline's list is open.
    list_open: bool,
    /// The last prompt that starts at or above the viewport's top. It can name a row since
    /// evicted, so the reading position is resolved against the current timeline.
    reading: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Seq(u64),
    Local(String),
}

struct Prompt {
    target: Target,
    preview: String,
}

fn local_target(entry: &TimelineEntry) -> Target {
    match &entry.position {
        Some(pos) => Target::Seq(pos.seq),
        None => Target::Local(entry.id.clone()),
    }
}

fn local_preview(body: &str) -> String {
    // The daemon caps the collapsed preview at 120 UTF-16 code units.
    // Stop reading once the preview is full, even for pasted logs.
    let mut units = Vec::new();
    for word in body.split_whitespace() {
        if !units.is_empty() {
            units.push(u16::from(b' '));
        }
        units.extend(word.encode_utf16().take(121 - units.len()));
        if units.len() > 120 {
            units.truncate(119);
            units.push(0x2026);
            break;
        }
    }
    if units.is_empty() {
        SENT_ATTACHMENT.into()
    } else {
        String::from_utf16_lossy(&units)
    }
}

/// Merge the ordered index with prompts sent since the last refresh. With an
/// unsupported daemon the index is empty, including for unsequenced histories.
fn prompts(index: &[AgentTimelinePrompt], rows: &[TimelineEntry]) -> Vec<Prompt> {
    let mut prompts = Vec::with_capacity(index.len());
    let mut indexed = index
        .iter()
        .map(|p| Prompt {
            target: Target::Seq(p.seq),
            preview: p.preview.clone(),
        })
        .peekable();
    for entry in rows.iter().filter(|row| row.kind == TimelineKind::User) {
        let target = local_target(entry);
        if let Target::Seq(seq) = target {
            while let Some(p) = indexed.next_if(|p| matches!(p.target, Target::Seq(n) if n < seq)) {
                prompts.push(p);
            }
            if let Some(p) = indexed.next_if(|p| p.target == target) {
                prompts.push(p);
                continue;
            }
        }
        prompts.push(Prompt {
            target,
            preview: local_preview(&entry.body),
        });
    }
    prompts.extend(indexed);
    prompts
}

/// Upstream `isLongChatOutline`: more than 24 prompts cap the rail at 24 range ticks.
fn is_long(prompt_count: usize) -> bool {
    prompt_count > MAX_TICKS
}

/// Upstream `resolveChatOutlineTickRange`: partitions `prompt_count` prompts across the 24
/// ticks as `[floor(k * n / K), floor((k + 1) * n / K))`.
fn tick_range(tick_index: usize, prompt_count: usize) -> Range<usize> {
    if prompt_count == 0 {
        return 0..0;
    }
    let tick = tick_index.min(MAX_TICKS - 1);
    let start = tick * prompt_count / MAX_TICKS;
    let end = (tick + 1) * prompt_count / MAX_TICKS;
    start..end
}

/// Upstream `resolveActiveChatOutlineTick`: the capped tick that contains `active`.
fn active_tick(active: Option<usize>, prompt_count: usize) -> Option<usize> {
    let index = active?;
    if prompt_count == 0 || index >= prompt_count {
        return None;
    }
    let tick = ((index + 1) * MAX_TICKS - 1) / prompt_count;
    Some(tick.min(MAX_TICKS - 1))
}

/// Upstream `resolveTickRepresentativePromptIndex`: endpoints jump to the first and last
/// prompts, and intermediate ticks jump to the centre of their range.
fn representative_prompt(tick_index: usize, prompt_count: usize) -> Option<usize> {
    if prompt_count == 0 {
        return None;
    }
    let tick = tick_index.min(MAX_TICKS - 1);
    if tick == 0 {
        return Some(0);
    }
    if tick == MAX_TICKS - 1 {
        return Some(prompt_count - 1);
    }
    let range = tick_range(tick, prompt_count);
    if range.end <= range.start {
        Some(range.start.min(prompt_count - 1))
    } else {
        Some((range.start + range.end - 1) / 2)
    }
}

fn target_key(prefix: &str, target: &Target) -> String {
    match target {
        Target::Seq(seq) => format!("{prefix}-{seq}"),
        Target::Local(id) => format!("{prefix}-local-{id}"),
    }
}

impl Outline {
    /// A history reset leaves the same viewport mounted. Rune will only
    /// publish its geometry again when the pane moves or changes size.
    pub(crate) fn reset(&mut self) {
        self.dismiss();
        self.rail_hovered = false;
        self.reading = None;
    }

    fn dismiss(&mut self) {
        self.hovered = None;
        self.focused = None;
        self.list_hovered = false;
        self.list_focused = false;
        self.list_open = false;
    }

    fn long_list_open(&self) -> bool {
        self.list_open
    }

    fn tick_changed(&mut self, index: usize, hover: bool, on: bool) {
        let current = if hover {
            &mut self.hovered
        } else {
            &mut self.focused
        };
        let changed = if on {
            *current = Some(index);
            true
        } else if *current == Some(index) {
            *current = None;
            true
        } else {
            false
        };
        if on {
            self.list_open = true;
        } else if changed {
            self.maybe_close_long();
        }
    }

    fn maybe_close_long(&mut self) {
        if self.hovered.is_none()
            && self.focused.is_none()
            && !self.rail_hovered
            && !self.list_hovered
            && !self.list_focused
        {
            self.list_open = false;
        }
    }

    /// Notes the prompt being read; whether it changed.
    pub(super) fn read(&mut self, prompt: Option<&String>) -> bool {
        let changed = self.reading.as_ref() != prompt;
        if changed {
            self.reading = prompt.cloned();
        }
        changed
    }

    fn active(&self, rows: &[TimelineEntry], prompts: &[Prompt]) -> Option<usize> {
        if let Some(entry) = rows.iter().rev().find(|entry| {
            entry.kind == TimelineKind::User && self.reading.as_ref() == Some(&entry.id)
        }) {
            let target = local_target(entry);
            return prompts.iter().position(|p| p.target == target);
        }
        // A bounded tail can begin inside a turn. Its prompt may be indexed
        // without being mounted. At the very top count the first row itself.
        let first = rows.first()?;
        if first.kind == TimelineKind::User {
            let target = local_target(first);
            return prompts.iter().position(|p| p.target == target);
        }
        let seq = first.position.as_ref()?.seq;
        prompts
            .iter()
            .rposition(|p| matches!(p.target, Target::Seq(n) if n <= seq))
    }
}

fn visible_prompts(
    enabled: bool,
    pane_width: f32,
    index: &[AgentTimelinePrompt],
    rows: &[TimelineEntry],
) -> Option<Vec<Prompt>> {
    (enabled && pane_width >= MIN_PANE)
        .then(|| prompts(index, rows))
        .filter(|prompts| prompts.len() >= 2)
}

/// The left gutter the rail takes and the matching right one, as padding inside the timeline's
/// scroll viewport so its scroll bar stays at the pane's edge; `None` while the rail is hidden.
pub(super) fn insets(state: &State, agent: &AgentSession) -> Option<[f32; 2]> {
    let page = state.timeline_pages.get(&agent.id)?;
    let [width, _] = page.outline.size;
    visible_prompts(
        state.settings.chat_outline_enabled,
        width,
        &page.prompts,
        &agent.timeline,
    )?;
    // Match the left gutter on the right while the capped column fits. Wide
    // and uncapped columns must leave the rail free of text and click targets.
    let left = RAIL_LEFT + RAIL;
    let right = metrics::content_max_width().map_or(0.0, |max| {
        (width - 2.0 * PANE_PADDING - left - max).clamp(0.0, left)
    });
    Some([left, right])
}

pub(super) fn attach(
    viewport: El,
    state: &State,
    agent: &AgentSession,
    t: &Theme,
    layer: &mut Vec<El>,
) -> El {
    let Some(page) = state.timeline_pages.get(&agent.id) else {
        return viewport;
    };
    let agent_id = agent.id.clone();
    let mut viewport = viewport.on_layout(move |state: &mut State, [_, _, width, height]| {
        if let Some(page) = state.timeline_pages.get_mut(&agent_id) {
            page.outline.size = [width, height];
        }
    });
    let outline = &page.outline;
    let [width, height] = outline.size;
    let Some(prompts) = visible_prompts(
        state.settings.chat_outline_enabled,
        width,
        &page.prompts,
        &agent.timeline,
    ) else {
        return viewport;
    };
    let active = outline.active(&agent.timeline, &prompts);
    let attention = outline.hovered.or(outline.focused);
    let count = prompts.len();
    let long = is_long(count);
    let active_tick = active_tick(active, count);
    let attention_tick = if long { attention } else { None };
    let inset = height * 0.1;
    let slot = if long {
        SLOT
    } else {
        SLOT.min((height - 2.0 * inset) / count as f32)
    };
    let rail_agent = agent.id.clone();
    let mut rail = col()
        .key("chat-outline-rail")
        .role("tablist")
        .label(crate::i18n::tr(
            state.settings.lang(),
            "チャットのアウトライン",
        ))
        .pin(Some(RAIL_LEFT), Some(inset), None, Some(inset))
        .w(RAIL)
        .justify_center()
        .hover_delays(Duration::ZERO, Duration::from_millis(LIST_CLOSE_GRACE_MS))
        .on_hover_change(move |state: &mut State, inside: bool, _| {
            if let Some(page) = state.timeline_pages.get_mut(&rail_agent) {
                page.outline.rail_hovered = inside;
                if !inside {
                    page.outline.maybe_close_long();
                }
            }
        });
    if long {
        for tick_index in 0..MAX_TICKS {
            let range = tick_range(tick_index, count);
            let selected = active_tick == Some(tick_index);
            let preview = prompts[range.start].preview.clone();
            let label = if range.end - range.start == 1 {
                format!("Prompt {} of {count}: {preview}", range.start + 1)
            } else {
                format!(
                    "Prompts {}–{} of {count}: {preview}",
                    range.start + 1,
                    range.end
                )
            };
            let representative = representative_prompt(tick_index, count)
                .and_then(|index| prompts.get(index))
                .map(|prompt| prompt.target.clone());
            let changed = |hover: bool| {
                let agent_id = agent.id.clone();
                move |state: &mut State, on: bool, tx: &mut Tx| {
                    let Some(page) = state.timeline_pages.get_mut(&agent_id) else {
                        return;
                    };
                    page.outline.tick_changed(tick_index, hover, on);
                    tx.animated();
                    tx.color_motion(Spring::new(DURATION, 0.0));
                }
            };
            let agent_id = agent.id.clone();
            let escape_agent = agent_id.clone();
            let tick = row()
                .key(format!("chat-outline-range-tick-{tick_index}"))
                .role("tab")
                .label(label)
                .checked(selected)
                .focusable(true)
                .size(RAIL, slot)
                .pl(4.0)
                .center_y()
                .on_hover_change(changed(true))
                .on_focus_change(changed(false))
                .on_escape(move |state: &mut State, _| {
                    if let Some(page) = state.timeline_pages.get_mut(&escape_agent) {
                        page.outline.dismiss();
                    }
                })
                .on_press_tx(move |state: &mut State, tx| {
                    if let Some(page) = state.timeline_pages.get_mut(&agent_id) {
                        page.outline.dismiss();
                    }
                    let Some(target) = representative.as_ref() else {
                        return;
                    };
                    match target {
                        Target::Seq(seq) => state.reveal_timeline_seq(*seq, tx),
                        Target::Local(id) => state.reveal_timeline_entry(id, tx),
                    }
                })
                .child(mark(tick_index, attention_tick, selected, t));
            rail.push_child(tick);
        }
    } else {
        for (index, prompt) in prompts.iter().enumerate() {
            let selected = active == Some(index);
            let focused = attention == Some(index);
            let key = target_key("chat-outline-tick", &prompt.target);
            let changed = |hover: bool| {
                let agent_id = agent.id.clone();
                move |state: &mut State, on: bool, tx: &mut Tx| {
                    let Some(page) = state.timeline_pages.get_mut(&agent_id) else {
                        return;
                    };
                    let current = if hover {
                        &mut page.outline.hovered
                    } else {
                        &mut page.outline.focused
                    };
                    if on {
                        *current = Some(index);
                    } else if *current == Some(index) {
                        *current = None;
                    }
                    tx.animated();
                    tx.color_motion(Spring::new(DURATION, 0.0));
                }
            };
            let target = prompt.target.clone();
            let mut tick = row()
                .key(key)
                .role("tab")
                .label(format!("{} of {count}: {}", index + 1, prompt.preview))
                .checked(selected)
                .focusable(true)
                .size(RAIL, slot)
                .pl(4.0)
                .center_y()
                .on_hover_change(changed(true))
                .on_focus_change(changed(false))
                .on_press_tx(move |state: &mut State, tx| {
                    if let Some(page) = state.timeline_pages.get_mut(&state.selected_agent) {
                        page.outline.focused = None;
                    }
                    match &target {
                        Target::Seq(seq) => state.reveal_timeline_seq(*seq, tx),
                        Target::Local(id) => state.reveal_timeline_entry(id, tx),
                    }
                })
                .child(mark(index, attention, selected, t));
            if focused {
                tick.push_child(
                    col()
                        .key("chat-outline-preview")
                        .a11y_hidden()
                        .absolute(RAIL + 4.0, slot / 2.0 - 24.0)
                        .size(260.0, 48.0)
                        .justify_center()
                        .px(12.0)
                        .radius(12.0)
                        .border(1.0, t.border)
                        .fill(t.surface2)
                        .shadow(2.0, 5.0, Color::BLACK.alpha(0.22))
                        .child(
                            text(prompt.preview.clone())
                                .font(type_scale::sm())
                                .color(t.foreground)
                                .wrap_anywhere()
                                .max_lines(2),
                        ),
                );
            }
            rail.push_child(tick);
        }
    }
    viewport.push_child(rail);
    if long && outline.long_list_open() {
        layer.push(long_list(&agent.id, &prompts, active, attention_tick, t));
    }
    viewport
}

/// Upstream `OutlineListPopover`: every prompt of a capped conversation in a scrollable list
/// anchored beside the rail. Hovering a range tick keeps the list following that range; moving
/// the pointer into the list stops following so the user can scroll freely.
fn long_list(
    agent_id: &str,
    prompts: &[Prompt],
    active: Option<usize>,
    attention_tick: Option<usize>,
    t: &Theme,
) -> El {
    let count = prompts.len();
    let mut rows: Vec<El> = Vec::with_capacity(count + 1);
    if let Some(tick) = attention_tick {
        let range = tick_range(tick, count);
        let center = if range.end <= range.start {
            range.start.min(count - 1)
        } else {
            ((range.start + range.end - 1) / 2).min(count - 1)
        };
        if let Some(prompt) = prompts.get(center) {
            let row_key = target_key("chat-outline-list-row", &prompt.target);
            rows.push(
                el().key(format!("chat-outline-list-follow-{tick}-{center}"))
                    .size(0.0, 0.0)
                    .on_mount(move |_: &mut State, tx: &mut Tx| {
                        tx.scroll_center_in_instant("chat-outline-list", row_key.clone());
                    }),
            );
        }
    }
    for (index, prompt) in prompts.iter().enumerate() {
        let is_active = active == Some(index);
        let in_hovered = attention_tick.is_some_and(|tick| {
            let range = tick_range(tick, count);
            index >= range.start && index < range.end
        });
        let key = target_key("chat-outline-list-row", &prompt.target);
        let target = prompt.target.clone();
        let agent_id = agent_id.to_owned();
        let preview = prompt.preview.clone();
        let label = format!("{} of {count}: {preview}", index + 1);
        rows.push(
            row()
                .key(key)
                .role("option")
                .label(label)
                .checked(is_active)
                .focusable(true)
                .w_full()
                .h(LIST_ROW_HEIGHT)
                .mx(4.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .border(1.0, Color::TRANSPARENT)
                .hover_group()
                .hover_fill(t.surface2)
                .on_press_tx(move |state: &mut State, tx| {
                    if let Some(page) = state.timeline_pages.get_mut(&agent_id) {
                        page.outline.dismiss();
                    }
                    match &target {
                        Target::Seq(seq) => state.reveal_timeline_seq(*seq, tx),
                        Target::Local(id) => state.reveal_timeline_entry(id, tx),
                    }
                })
                .child(el().w(10.0).center_y().children(
                    is_active.then(|| el().size(8.0, 2.0).radius(1.0).fill(t.foreground)),
                ))
                .child(
                    text(preview)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate()
                        .font(type_scale::sm())
                        .color(if is_active || in_hovered {
                            t.foreground
                        } else {
                            t.foreground_muted
                        })
                        .group_color(t.foreground),
                )
                .child(
                    text((index + 1).to_string())
                        .w(26.0)
                        .align(Align::End)
                        .font(type_scale::sm().features("'tnum' 1"))
                        .color(t.foreground_extra_muted),
                ),
        );
    }
    let agent = agent_id.to_owned();
    let hover_agent = agent.clone();
    let focus_agent = agent.clone();
    let press_agent = agent.clone();
    col()
        .key("chat-outline-list")
        .role("listbox")
        .label("Conversation prompts")
        .w(LIST_WIDTH)
        .max_h(LIST_HEIGHT)
        .py(LIST_PADDING_Y)
        .radius(12.0)
        .border(1.0, t.border_accent)
        .fill(if t.dark { t.surface2 } else { t.surface1 })
        .shadow(2.0, 5.0, Color::BLACK.alpha(0.22))
        .scroll(ScrollSpec::default())
        .children(rows)
        .with_scroll_bar(t)
        .hover_delays(Duration::ZERO, Duration::from_millis(LIST_CLOSE_GRACE_MS))
        .on_hover_change(move |state: &mut State, inside: bool, _| {
            if let Some(page) = state.timeline_pages.get_mut(&hover_agent) {
                page.outline.list_hovered = inside;
                if !inside {
                    page.outline.maybe_close_long();
                }
            }
        })
        .on_focus_within_change(move |state: &mut State, within: bool, _| {
            if let Some(page) = state.timeline_pages.get_mut(&focus_agent) {
                page.outline.list_focused = within;
                if !within {
                    page.outline.maybe_close_long();
                }
            }
        })
        .on_escape(move |state: &mut State, _| {
            if let Some(page) = state.timeline_pages.get_mut(&agent) {
                page.outline.dismiss();
            }
        })
        .on_any_press(move |state: &mut State, _, p: rune::PointerEvent, _| {
            if (p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h)
                && let Some(page) = state.timeline_pages.get_mut(&press_agent)
            {
                page.outline.dismiss();
            }
        })
        .anchored_fit("chat-outline-rail", Side::Right, Align::Center, POPOVER_GAP)
        .anchored_round()
}

fn mark(index: usize, attention: Option<usize>, selected: bool, t: &Theme) -> El {
    // Upstream's radius-three raised cosine on integer slot distances.
    let scale = match attention.map(|at| at.abs_diff(index)) {
        Some(0) => 1.0,
        Some(1) => 0.75,
        Some(2) => 0.25,
        _ => 0.0,
    };
    let width = if selected { 18.0 } else { 10.0 };
    let color = if attention == Some(index) {
        t.foreground
    } else if selected {
        t.foreground_extra_muted
    } else {
        // deriveTreeGuide: sidebar contrast 1.35 dark, 1.47 light.
        t.foreground
            .alpha(if t.dark { 28.0 / 255.0 } else { 48.0 / 255.0 })
    };
    el().size(width + scale * (26.0 - width), 2.0 + scale * 2.0)
        .radius(2.0)
        .fill(color)
        .frame_motion(Curve::tween(DURATION, Easing::EASE_OUT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TimelinePosition;
    use rune::{Env, Runtime};

    fn row_at(seq: u64, kind: TimelineKind) -> TimelineEntry {
        TimelineEntry {
            id: seq.to_string(),
            body: format!("prompt  {seq}"),
            kind,
            position: Some(Box::new(TimelinePosition {
                epoch: "epoch".into(),
                seq,
                seq_end: seq,
                covers: Vec::new(),
            })),
            ..Default::default()
        }
    }

    #[test]
    fn rail_requires_setting_panel_width_and_two_prompts() {
        let rows = [1, 2].map(|seq| row_at(seq, TimelineKind::User));
        assert!(visible_prompts(true, 918.0, &[], &rows).is_some());
        assert!(visible_prompts(false, 1200.0, &[], &rows).is_none());
        assert!(visible_prompts(true, 917.9, &[], &rows).is_none());
        assert!(visible_prompts(true, 918.0, &[], &rows[..1]).is_none());
    }

    #[test]
    fn capped_outline_partitions_and_maps_prompts_like_upstream() {
        assert!(!is_long(24));
        assert!(is_long(25));
        for count in [25, 40, 150, 500] {
            let mut next = 0;
            for tick in 0..MAX_TICKS {
                let range = tick_range(tick, count);
                assert_eq!(range.start, next);
                assert!(range.end > range.start);
                next = range.end;
            }
            assert_eq!(next, count);
            for prompt in 0..count {
                let tick = active_tick(Some(prompt), count).expect("active tick");
                let range = tick_range(tick, count);
                assert!(range.contains(&prompt), "prompt {prompt} in {range:?}");
            }
        }
        assert_eq!(tick_range(5, 150), 31..37);
        assert_eq!(active_tick(None, 150), None);
        assert_eq!(active_tick(Some(150), 150), None);
        assert_eq!(representative_prompt(0, 150), Some(0));
        assert_eq!(representative_prompt(23, 150), Some(149));
        assert_eq!(representative_prompt(5, 150), Some(33));
        assert_eq!(representative_prompt(0, 0), None);
    }

    #[test]
    fn long_outline_caps_ticks_and_opens_the_scrollable_list() {
        let mut state = State::default();
        let agent_id = state.selected_agent.clone();
        let workspace = state.selected_workspace.clone();
        let agent = state.agent_mut(&workspace, &agent_id).unwrap();
        agent.timeline = (1..=40)
            .map(|seq| row_at(seq, TimelineKind::User))
            .collect();
        state.timeline_pages.entry(agent_id.clone()).or_default();
        let mut rt = Runtime::new(state, crate::view, (1440., 600.), Env::new(true, 1.));
        for _ in 0..30 {
            rt.frame(0.1);
        }
        assert!(rt.find("chat-outline-range-tick-0").is_some());
        assert!(rt.find("chat-outline-range-tick-23").is_some());
        assert!(rt.find("chat-outline-range-tick-24").is_none());
        assert!(rt.find("chat-outline-tick-1").is_none());
        assert!(rt.find("chat-outline-list").is_none());

        let (x, y) = rt.find("chat-outline-range-tick-5").unwrap();
        rt.pointer_move(x, y);
        rt.frame(0.0);
        assert!(rt.find("chat-outline-list").is_some());
        assert!(rt.find("chat-outline-list-row-40").is_some());
        assert!(rt.find("chat-outline-preview").is_none());

        // Moving into the list keeps it open; moving away closes it after the grace period.
        let (lx, ly) = rt.find("chat-outline-list-row-40").unwrap();
        rt.pointer_move(lx, ly);
        rt.frame(0.0);
        assert!(rt.find("chat-outline-list").is_some());
        rt.pointer_move(0.0, 0.0);
        rt.frame(0.3);
        assert!(rt.find("chat-outline-list").is_none());

        // Selecting a prompt closes the list.
        rt.pointer_move(x, y);
        rt.frame(0.0);
        assert!(rt.find("chat-outline-list").is_some());
        rt.click("chat-outline-list-row-9");
        rt.frame(0.0);
        assert!(rt.find("chat-outline-list").is_none());
    }

    #[test]
    fn reading_position_uses_the_index_even_when_the_first_prompt_is_off_page() {
        let index = [2, 5].map(|seq| AgentTimelinePrompt {
            seq,
            preview: format!("indexed {seq}"),
            timestamp: String::new(),
            turn_id: None,
        });
        let rows = [
            row_at(3, TimelineKind::Assistant),
            row_at(5, TimelineKind::User),
            row_at(9, TimelineKind::User),
        ];
        let prompts = prompts(&index, &rows);
        assert_eq!(prompts.len(), 3);
        assert_eq!(prompts[1].preview, "indexed 5");
        assert_eq!(prompts[2].preview, "prompt 9");
        let mut outline = Outline::default();
        assert_eq!(outline.active(&rows, &prompts), Some(0));
        assert!(outline.read(Some(&"5".to_owned())));
        assert_eq!(outline.active(&rows, &prompts), Some(1));
        assert!(outline.read(Some(&"9".to_owned())));
        assert_eq!(outline.active(&rows, &prompts), Some(2));
        // An evicted prompt leaves the position to the oldest row until the rows are laid out.
        assert_eq!(outline.active(&rows[..2], &prompts), Some(0));
    }

    #[test]
    fn local_prompt_rail_shows_preview_on_hover_and_keyboard_focus() {
        let mut state = State::default();
        let agent_id = state.selected_agent.clone();
        let workspace = state.selected_workspace.clone();
        let agent = state.agent_mut(&workspace, &agent_id).unwrap();
        agent.timeline = vec![row_at(1, TimelineKind::User), row_at(2, TimelineKind::User)];
        agent.timeline[1].position = None;
        state.timeline_pages.entry(agent_id).or_default();
        let mut rt = Runtime::new(state, crate::view, (1440., 800.), Env::new(true, 1.));
        rt.frame(0.);
        rt.frame(0.);
        let (x, y) = rt.find("chat-outline-tick-local-2").expect("second prompt");
        rt.pointer_move(x, y);
        rt.frame(0.);
        assert!(rt.find("chat-outline-preview").is_some());
        rt.pointer_move(0., 0.);
        rt.frame(0.3);
        assert!(rt.find("chat-outline-preview").is_none());
        rt.update(|_, tx| tx.focus("chat-outline-tick-1", true));
        rt.frame(0.);
        assert!(rt.find("chat-outline-preview").is_some());
    }

    #[test]
    fn timeline_scroll_bar_runs_down_the_pane_edge_beside_the_rail() {
        let mut state = State::default();
        let agent_id = state.selected_agent.clone();
        let workspace = state.selected_workspace.clone();
        let agent = state.agent_mut(&workspace, &agent_id).unwrap();
        agent.timeline = (1..=40)
            .map(|seq| row_at(seq, TimelineKind::User))
            .collect();
        state.timeline_pages.entry(agent_id.clone()).or_default();
        let mut rt = Runtime::new(state, crate::view, (1440., 600.), Env::new(true, 1.));
        // Settle the layout springs: the rail shows once the pane width is measured.
        for _ in 0..30 {
            rt.frame(0.1);
        }
        assert!(rt.find("chat-outline-rail").is_some());
        let agent = rt.state.selected_agent().expect("selected agent");
        let [_, gutter] = insets(&rt.state, agent).expect("rail gutters");
        assert!(gutter > 0.0, "the right gutter is padded too");
        let rect = |rt: &Runtime<State>, suffix: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.path.ends_with(suffix))
                .unwrap_or_else(|| panic!("{suffix}"))
                .rect
        };
        let right = |r: [f32; 4]| r[0] + r[2];
        // The pane's outer edge, past its side padding, as upstream's scroll bar sits.
        let pane = rect(&rt, "/session-pane");
        let scroll = rect(&rt, "/timeline-scroll");
        let bar = rect(&rt, "/timeline-scroll-scroll-area/scroll-bar");
        assert_eq!(right(scroll), right(pane));
        assert_eq!(right(bar), right(pane));
    }
}
