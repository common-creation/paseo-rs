//! What's new: the changelog of the app, read from its repository each time it is opened
//! (upstream `changelog/internal`).

use std::collections::HashSet;
use std::sync::LazyLock;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use paseo_core::http_client::HttpRequest;
use regex::Regex;
use rune::Tx;

use crate::diagnostics::Dialog;
use crate::i18n::Lang;
use crate::state::State;

const SOURCE_URL: &str = "https://raw.githubusercontent.com/getpaseo/paseo/main/CHANGELOG.md";
const TIMEOUT: Duration = Duration::from_secs(30);
const FIRST_PAGE: usize = 5;
const PAGE_SIZE: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Section {
    pub title: String,
    /// The Markdown below the heading, as written.
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Release {
    pub version: String,
    /// What the heading says after the version. Empty if nothing.
    pub date: String,
    /// The Markdown before the first section, as written.
    pub highlights: String,
    pub sections: Vec<Section>,
}

impl Release {
    pub(crate) fn id(&self) -> String {
        format!("{}:{}", self.version, self.date)
    }
}

/// The changelog and its releases, or `None` if it could not be read.
type Fetched = Option<(String, Vec<Release>)>;

#[derive(Default)]
pub(crate) struct Changelog {
    /// What was read last. It stays on screen while it is read again, and if that fails.
    known: Option<(String, Vec<Release>)>,
    pub failed: bool,
    shown: usize,
    /// The releases whose sections are shown below their highlights.
    expanded: HashSet<String>,
    request: Option<Receiver<Fetched>>,
}

impl Changelog {
    /// The releases on screen and whether there are more. `None` before there are any.
    pub(crate) fn page(&self) -> Option<(&[Release], bool)> {
        let (_, releases) = self.known.as_ref()?;
        let shown = self.shown.min(releases.len());
        Some((&releases[..shown], shown < releases.len()))
    }

    pub(crate) fn shows_all_changes(&self, release: &Release) -> bool {
        self.expanded.contains(&release.id())
    }

    /// The dialog closed, so what is still being read is of no use.
    pub(crate) fn closed(&mut self) {
        self.request = None;
    }

    fn fetched(&mut self, fetched: Fetched) {
        match fetched {
            Some(read) => {
                self.failed = false;
                if self.known.as_ref().is_none_or(|known| known.0 != read.0) {
                    self.known = Some(read);
                }
            }
            None => self.failed = self.known.is_none(),
        }
    }
}

pub(crate) fn open(state: &mut State) {
    state.open_menu = None;
    state.support.dialog = Some(Dialog::Changelog);
    let changelog = &mut state.support.changelog;
    changelog.shown = FIRST_PAGE;
    changelog.expanded.clear();
    request(state);
}

pub(crate) fn retry(state: &mut State) {
    state.support.changelog.known = None;
    request(state);
}

pub(crate) fn show_more(state: &mut State) {
    state.support.changelog.shown += PAGE_SIZE;
}

pub(crate) fn toggle_all_changes(state: &mut State, release: &str) {
    let expanded = &mut state.support.changelog.expanded;
    if !expanded.remove(release) {
        expanded.insert(release.to_owned());
    }
}

fn request(state: &mut State) {
    state.support.changelog.failed = false;
    if !state.live_mode {
        return;
    }
    let (send, receive) = channel();
    std::thread::spawn(move || {
        let _ = send.send(fetch());
    });
    state.support.changelog.request = Some(receive);
}

fn fetch() -> Fetched {
    let request = HttpRequest {
        method: "GET",
        url: SOURCE_URL,
        bearer: None,
        body: None,
        timeout: TIMEOUT,
    };
    let response = request.send().ok().filter(|response| response.ok())?;
    read(response.body)
}

fn read(markdown: String) -> Fetched {
    let releases = parse(&markdown);
    (!releases.is_empty()).then_some((markdown, releases))
}

pub(crate) fn poll(state: &mut State, tx: &mut Tx) -> bool {
    let changelog = &mut state.support.changelog;
    let fetched = match changelog.request.as_ref().map(Receiver::try_recv) {
        None => return false,
        Some(Err(TryRecvError::Empty)) => {
            tx.wake_after(Duration::from_millis(100));
            return false;
        }
        Some(result) => result.ok().flatten(),
    };
    changelog.request = None;
    changelog.fetched(fetched);
    true
}

/// Stands in for the answer in a scene or a test.
pub(crate) fn load(state: &mut State, markdown: Option<&str>) {
    let fetched = markdown.and_then(|markdown| read(markdown.to_owned()));
    state.support.changelog.fetched(fetched);
}

/// Splits a changelog into its releases (`##`) and their sections (`###`). All else is left
/// for the Markdown renderer.
fn parse(markdown: &str) -> Vec<Release> {
    struct Draft<'a> {
        heading: &'a str,
        highlights: Vec<&'a str>,
        sections: Vec<(&'a str, Vec<&'a str>)>,
    }
    let mut drafts: Vec<Draft> = Vec::new();
    let mut fence: Option<&str> = None;
    for line in markdown.lines() {
        if let Some(edge) = fence_edge(line) {
            match fence {
                None => fence = Some(edge),
                Some(open) if edge.starts_with(open) => fence = None,
                Some(_) => {}
            }
        }
        if fence.is_none() {
            if let Some(heading) = heading(line, "##") {
                drafts.push(Draft {
                    heading,
                    highlights: Vec::new(),
                    sections: Vec::new(),
                });
                continue;
            }
            if let (Some(title), Some(draft)) = (heading(line, "###"), drafts.last_mut()) {
                draft.sections.push((title, Vec::new()));
                continue;
            }
        }
        if let Some(draft) = drafts.last_mut() {
            match draft.sections.last_mut() {
                Some((_, lines)) => lines.push(line),
                None => draft.highlights.push(line),
            }
        }
    }
    let release = |draft: Draft| {
        let (version, date) = version_and_date(draft.heading);
        let section = |(title, lines): (&str, Vec<&str>)| Section {
            title: without_closing_marks(title).to_owned(),
            body: without_blank_edges(&lines),
        };
        Release {
            version,
            date,
            highlights: without_blank_edges(&draft.highlights),
            sections: draft.sections.into_iter().map(section).collect(),
        }
    };
    drafts.into_iter().map(release).collect()
}

/// The marks that open or close a code block at the start of `line`.
fn fence_edge(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let mark = line.chars().next().filter(|mark| "`~".contains(*mark))?;
    let end = line.find(|next| next != mark).unwrap_or(line.len());
    (end >= 3).then(|| &line[..end])
}

/// The text of `line` if it is a heading with exactly these `marks`.
fn heading<'a>(line: &'a str, marks: &str) -> Option<&'a str> {
    let text = line.trim_start_matches(' ');
    if line.len() - text.len() > 3 {
        return None;
    }
    let text = text.strip_prefix(marks)?;
    (text.is_empty() || text.starts_with([' ', '\t'])).then(|| text.trim_matches([' ', '\t']))
}

/// `heading` without the `##` that may close it.
fn without_closing_marks(heading: &str) -> &str {
    let heading = heading.trim();
    let text = heading.trim_end_matches('#');
    if text.len() < heading.len() && text.ends_with([' ', '\t']) {
        text.trim_end()
    } else {
        heading
    }
}

fn without_blank_edges(lines: &[&str]) -> String {
    let written = |line: &&str| !line.trim().is_empty();
    let start = lines.iter().position(written).unwrap_or(lines.len());
    let end = lines.iter().rposition(written).map_or(start, |end| end + 1);
    lines[start..end].join("\n")
}

fn version_and_date(heading: &str) -> (String, String) {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").expect("a valid pattern"));
    static DASHED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.*?)\s+[-–—]\s+(.+)$").expect("a valid pattern"));
    static PARENTHESIZED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.*?)\s*\((.+)\)$").expect("a valid pattern"));
    let plain = LINK.replace_all(without_closing_marks(heading), "$1");
    let plain = plain.trim();
    let parts = DASHED
        .captures(plain)
        .or_else(|| PARENTHESIZED.captures(plain));
    let (version, date) = match &parts {
        Some(parts) => (parts[1].trim(), parts[2].trim()),
        None => (plain, ""),
    };
    let version = version
        .strip_prefix('[')
        .and_then(|version| version.strip_suffix(']'))
        .map_or(version, str::trim);
    let number = version.strip_prefix(['v', 'V']);
    let number = number.filter(|number| number.starts_with(|next: char| next.is_ascii_digit()));
    (number.unwrap_or(version).to_owned(), date.to_owned())
}

/// An ISO date in words. Anything else is shown as written.
pub(crate) fn format_date(date: &str, lang: Lang) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let parts = || {
        let bytes = date.as_bytes();
        let shape = bytes.len() == 10
            && bytes.iter().enumerate().all(|(at, byte)| match at {
                4 | 7 => *byte == b'-',
                _ => byte.is_ascii_digit(),
            });
        let number = |range: std::ops::Range<usize>| date.get(range)?.parse::<usize>().ok();
        let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
        (shape && (1..=31).contains(&day)).then_some(())?;
        Some((year, month, MONTHS.get(month.checked_sub(1)?)?, day))
    };
    match (parts(), lang) {
        (None, _) => date.to_owned(),
        (Some((year, month, _, day)), Lang::Ja) => format!("{year}年{month}月{day}日"),
        (Some((year, _, month, day)), Lang::En) => format!("{month} {day}, {year}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream's shared cases (`scripts/test-support/changelog-structure.json`).
    const STRUCTURE: &str = "# Changelog\n\nText above the first release belongs to no release.\n\n\
## 4.0.0 - 2026-04-04\n\n- **First highlight:** One sentence. A second one.\n\n\
  ```markdown\n  ## 9.9.9 - 2026-09-09\n  ### Not a section\n  ```\n\n\
```\n## 9.9.8 - 2026-09-08\n### Not a section either\n```\n\n\
#### A deeper heading is not a section\n\n###Unspaced hashes are text\n\n\
### Added  \n\n- Added a thing\n\n#### A sub-heading stays in its section\n\n\
~~~~\n### Still code\n~~~\n## 9.9.7 - 2026-09-07\n~~~~\n\n\
###\tChanged\n\n- Changed a thing\n\n### 修复 ###\n\n- 修复了一个问题\n\n\
## 3.0.0 - 2026-03-03\n\n### Fixed\n\n- Fixed one thing\n\n\
## 3.0.0-beta.1 - 2026-03-01\n\n> **Notice**\n>\n> Quoted.\n\nA summary.\n\n### Added\n\n\
## 1.0.0 - 2026-01-01\n\nText before a heading with no title.\n\n###\n\n- Untitled\n";

    #[test]
    fn a_changelog_splits_into_releases_and_sections() {
        for source in [STRUCTURE.to_owned(), STRUCTURE.replace('\n', "\r\n")] {
            let releases = parse(&source);
            let shape: Vec<_> = releases
                .iter()
                .map(|release| {
                    let titles = release.sections.iter().map(|s| s.title.as_str());
                    (
                        release.version.as_str(),
                        release.date.as_str(),
                        titles.collect::<Vec<_>>(),
                    )
                })
                .collect();
            assert_eq!(
                shape,
                [
                    ("4.0.0", "2026-04-04", vec!["Added", "Changed", "修复"]),
                    ("3.0.0", "2026-03-03", vec!["Fixed"]),
                    ("3.0.0-beta.1", "2026-03-01", vec!["Added"]),
                    ("1.0.0", "2026-01-01", vec![""]),
                ]
            );
            let first = &releases[0];
            assert!(first.highlights.starts_with("- **First highlight:**"));
            assert!(first.highlights.ends_with("###Unspaced hashes are text"));
            assert!(first.sections[0].body.ends_with("2026-09-07\n~~~~"));
            assert_eq!(first.sections[1].body, "- Changed a thing");
            assert_eq!(releases[1].highlights, "");
            assert_eq!(
                releases[2].highlights,
                "> **Notice**\n>\n> Quoted.\n\nA summary."
            );
            assert_eq!(releases[2].sections[0].body, "");
        }
        assert!(parse("# Changelog\n\nNothing yet.\n").is_empty());
    }

    #[test]
    fn a_release_heading_names_its_version_and_date() {
        for (heading, version, date) in [
            ("## 1.2.3 - 2026-01-01", "1.2.3", "2026-01-01"),
            ("## 1.2.3", "1.2.3", ""),
            ("## [1.2.3] - 2026-01-01", "1.2.3", "2026-01-01"),
            ("## v1.2.3 - 2026-01-01", "1.2.3", "2026-01-01"),
            ("## 1.2.3 — 2026-01-01", "1.2.3", "2026-01-01"),
            ("## 1.2.3 (2026-01-01)", "1.2.3", "2026-01-01"),
            ("## 1.2.3 - January 1, 2026", "1.2.3", "January 1, 2026"),
            (
                "## [1.2.3](https://example.com/v1.2.3) - 2026-01-01",
                "1.2.3",
                "2026-01-01",
            ),
            ("## [Unreleased]", "Unreleased", ""),
            ("   ##   1.2.3   -   2026-01-01 ##  ", "1.2.3", "2026-01-01"),
            ("## 0.8.0-beta.1 - 2026-09-08", "0.8.0-beta.1", "2026-09-08"),
        ] {
            let releases = parse(&format!("{heading}\n\n- Entry\n"));
            assert_eq!(releases.len(), 1, "{heading}");
            let found = (&*releases[0].version, &*releases[0].date);
            assert_eq!(found, (version, date), "{heading}");
        }
        assert!(parse("    ## 1.0.0\n##notaheading\n").is_empty());
    }

    #[test]
    fn only_iso_dates_are_put_in_words() {
        for (date, en, ja) in [
            ("2026-09-08", "September 8, 2026", "2026年9月8日"),
            (
                "September 8, 2026",
                "September 8, 2026",
                "September 8, 2026",
            ),
            ("2026-13-08", "2026-13-08", "2026-13-08"),
            ("", "", ""),
        ] {
            assert_eq!(format_date(date, Lang::En), en);
            assert_eq!(format_date(date, Lang::Ja), ja);
        }
    }

    #[test]
    fn a_failed_refresh_keeps_what_was_read() {
        let mut changelog = Changelog::default();
        changelog.fetched(None);
        assert!(changelog.failed);
        changelog.fetched(read("## 1.0.0\n\n- One\n".to_owned()));
        assert!(!changelog.failed);
        changelog.fetched(None);
        assert!(!changelog.failed);
        assert!(changelog.page().is_some());
        assert!(read("Nothing".to_owned()).is_none());
    }

    #[test]
    fn the_dialog_leads_with_highlights_and_reveals_the_rest() {
        use crate::state::MockOutgoingAction;
        let mut state = State::default();
        open(&mut state);
        let mut rt = rune::Runtime::new(state, crate::view, (1200., 800.), rune::Env::default());
        rt.frame(1.);
        assert!(rt.find("changelog-loading").is_some());
        rt.update(|state: &mut State, _| load(state, None));
        rt.frame(1.);
        rt.click("changelog-retry");
        rt.frame(1.);
        assert!(rt.find("changelog-loading").is_some());

        let mut markdown =
            "## 9.0.0 - 2026-12-02\n\n- Leads\n\n### Fixed\n\n- Detail\n\n".to_owned();
        for version in 1..=6 {
            markdown += &format!("## 8.0.{version}\n\n### Added\n\n- Plain\n\n");
        }
        rt.update(move |state: &mut State, _| load(state, Some(&markdown)));
        rt.frame(1.);
        let shows = |rt: &rune::Runtime<State>, text: &str| {
            let elements = rt.elements();
            elements.iter().any(|el| el.text.as_deref() == Some(text))
        };
        assert!(shows(&rt, "Leads"));
        assert!(shows(&rt, "Plain"));
        assert!(!shows(&rt, "Detail"));
        rt.click("changelog-all-changes-0");
        rt.frame(1.);
        assert!(shows(&rt, "Detail"));
        assert!(shows(&rt, "すべての変更を非表示"));

        assert!(rt.find("changelog-release-4").is_some());
        assert!(rt.find("changelog-release-5").is_none());
        rt.update(|state: &mut State, _| show_more(state));
        rt.frame(1.);
        assert!(rt.find("changelog-release-6").is_some());
        assert!(rt.find("changelog-show-more").is_none());

        rt.click("changelog-open-website");
        let url = crate::sidebar_actions::CHANGELOG_URL.to_owned();
        let opened = MockOutgoingAction::ExternalUrlRequested { url };
        assert_eq!(rt.state.outgoing_actions.last(), Some(&opened));
        rt.update(|state: &mut State, _| {
            crate::diagnostics::close(state);
            open(state);
        });
        rt.frame(1.);
        assert!(!shows(&rt, "Detail"));
        assert!(rt.find("changelog-release-5").is_none());
    }

    #[test]
    fn a_settings_section_links_to_its_documentation() {
        use crate::state::{MockOutgoingAction, Page, SettingsSection};
        for (section, link, page) in [
            (
                SettingsSection::Daemon,
                "settings-host-docs",
                "configuration",
            ),
            (
                SettingsSection::Devices,
                "devices-ways-docs",
                "connectivity",
            ),
            (
                SettingsSection::Workspaces,
                "metadata-docs",
                "metadata-generation",
            ),
        ] {
            let mut state = State::default();
            state.page = Page::Settings;
            state.settings_section = section;
            state.remote_settings.daemon_config = Some(serde_json::json!({}));
            let size = (1200., 1600.);
            let mut rt = rune::Runtime::new(state, crate::view, size, rune::Env::default());
            rt.frame(1.);
            rt.click(link);
            let url = format!("https://paseo.sh/docs/{page}");
            let opened = MockOutgoingAction::ExternalUrlRequested { url };
            assert_eq!(rt.state.outgoing_actions.last(), Some(&opened), "{link}");
        }
    }

    #[test]
    fn a_dialog_fades_in_and_out() {
        let mut rt = rune::Runtime::new(
            State::default(),
            crate::view,
            (1200., 800.),
            rune::Env::default(),
        );
        rt.frame(1.);
        rt.click("sidebar-help");
        rt.frame(1.);
        rt.click("sidebar-help-shortcuts");
        let opacity = |rt: &rune::Runtime<State>, key: &str| rt.presented(key).unwrap().1;
        rt.frame(0.08);
        for key in [
            "keyboard-shortcuts-dialog-scrim",
            "keyboard-shortcuts-dialog-layer",
        ] {
            let shown = opacity(&rt, key);
            assert!((0.3..0.95).contains(&shown), "{key}: {shown}");
        }
        rt.frame(0.09);
        assert_eq!(opacity(&rt, "keyboard-shortcuts-dialog-layer"), 1.);
        rt.click("support-close");
        rt.frame(0.08);
        let shown = opacity(&rt, "keyboard-shortcuts-dialog-layer");
        assert!((0.05..0.7).contains(&shown), "{shown}");
        rt.frame(0.09);
        rt.frame(0.01);
        assert!(rt.presented("keyboard-shortcuts-dialog-layer").is_none());
    }
}
