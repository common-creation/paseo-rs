//! How far the long lines of a diff are scrolled, file by file (upstream
//! `git/diff-document/horizontal-offsets`).

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use paseo_protocol::checkout::{DiffLineType, ParsedDiffFile};
use rune::Live;

use crate::review::hunk_header;
use crate::state::file_tab::columns;
use crate::theme::type_scale;

/// The scroll of the files of one diff.
#[derive(Debug, Default)]
pub(crate) struct Sideways {
    /// The files that were measured, with the size of a cell of the code font, and how wide the
    /// lines and the headers of the hunks of each are.
    files: Arc<Vec<ParsedDiffFile>>,
    cell: (f32, f32),
    widths: Rc<[[f32; 2]]>,
    /// How wide the diff is shown.
    pub(crate) viewport: f32,
    /// What is compared, and by that how far the files are scrolled.
    scope: String,
    scopes: BTreeMap<String, Moved>,
}

/// By path, how far the source is moved. The lines follow it without being drawn anew. So does the
/// thumb of the scroll bar.
type Moved = BTreeMap<String, [Live<[f32; 2]>; 2]>;

/// The scroll of one file.
#[derive(Clone, Debug)]
pub(crate) struct FileScroll {
    /// The key of what scrolls it.
    pub(crate) key: String,
    pub(crate) moved: Live<[f32; 2]>,
    pub(crate) thumb: Live<[f32; 2]>,
    /// How wide its lines and the headers of its hunks are.
    pub(crate) lines: f32,
    pub(crate) hunks: f32,
    pub(crate) viewport: f32,
}

impl Sideways {
    /// The scroll of each of the files. Those that are gone lose theirs. Another `scope` has its
    /// own.
    pub(crate) fn of(
        &mut self,
        scope: String,
        files: &Arc<Vec<ParsedDiffFile>>,
    ) -> Vec<FileScroll> {
        let cell = crate::view::terminal::cell_size();
        let same = Arc::ptr_eq(&self.files, files);
        if !same || self.cell != cell {
            let widths = files.iter().map(|file| {
                let hunks: Vec<_> = file.hunks.iter().map(hunk_header).collect();
                let lines = file.hunks.iter().flat_map(|hunk| &hunk.lines);
                let lines = lines.filter(|line| line.r#type != DiffLineType::Header);
                let lines = lines.map(|line| line.content.as_str());
                [width(lines), width(hunks.iter().map(String::as_str))]
            });
            self.widths = widths.collect();
            self.cell = cell;
            self.files = files.clone();
        }
        let kept = self.scopes.entry(scope.clone()).or_default();
        if !same || self.scope != scope {
            let mut previous = std::mem::take(kept);
            let moved = files.iter().map(|file| {
                let moved = previous.remove(&file.path);
                let moved = moved.unwrap_or_else(|| [(); 2].map(|()| Live::new([0.; 2])));
                (file.path.clone(), moved)
            });
            *kept = moved.collect();
        }
        let files = files.iter().zip(&*self.widths).enumerate();
        let scrolls = files.map(|(index, (file, [lines, hunks]))| {
            let [moved, thumb] = kept[&file.path].clone();
            FileScroll {
                key: format!("diff-sideways-{scope}-{index}"),
                moved,
                thumb,
                lines: *lines,
                hunks: *hunks,
                viewport: self.viewport,
            }
        });
        let scrolls = scrolls.collect();
        self.scope = scope;
        scrolls
    }
}

/// How wide the widest of the lines is. Only the longest are measured: that of the code font, and
/// that with characters which another font may draw.
fn width<'a>(lines: impl Iterator<Item = &'a str>) -> f32 {
    let mut longest = [("", 0); 2];
    for line in lines {
        let longest = &mut longest[usize::from(!line.is_ascii())];
        let columns = columns(line);
        if columns > longest.1 {
            *longest = (line, columns);
        }
    }
    let widths = longest.map(|(line, _)| {
        let (width, _) = rune::text::measure(line, &[], type_scale::code(), None);
        width
    });
    widths[0].max(widths[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_comes_back_starts_at_the_left() {
        let file = |path: &str| ParsedDiffFile {
            path: path.into(),
            old_path: None,
            is_new: false,
            is_deleted: false,
            additions: 0.,
            deletions: 0.,
            hunks: Vec::new(),
            status: None,
        };
        let both = Arc::new(vec![file("a"), file("b")]);
        let mut sideways = Sideways::default();
        let all = || "all".to_owned();
        for scroll in sideways.of(all(), &both) {
            scroll.moved.set([-40., 0.]);
        }
        let left = |sideways: &mut Sideways, files: &Arc<Vec<_>>| {
            let scrolls = sideways.of(all(), files).into_iter();
            scrolls
                .map(|scroll| scroll.moved.get()[0])
                .collect::<Vec<_>>()
        };
        assert_eq!(left(&mut sideways, &Arc::new(vec![file("b")])), [-40.]);
        assert_eq!(left(&mut sideways, &both), [0., -40.]);
        // Another comparison has its own.
        let scrolls = sideways.of("base".into(), &both);
        assert_eq!(scrolls[1].moved.get()[0], 0.);
        assert_ne!(scrolls[1].key, sideways.of(all(), &both)[1].key);
        assert_eq!(left(&mut sideways, &both), [0., -40.]);
    }

    #[test]
    fn the_widest_line_is_found_among_tabs_and_wide_characters() {
        let measure = |line: &str| rune::text::measure(line, &[], type_scale::code(), None).0;
        let tabs = format!("{}{}", "abc\t".repeat(10), "x".repeat(100));
        let plain = "x".repeat(160);
        let wide = "\u{6f22}".repeat(120);
        assert_eq!(
            [&tabs, &plain, &wide].map(|line| columns(line)),
            [140, 160, 240]
        );
        assert_eq!(columns("\ta\t\tb"), 13);
        assert_eq!(width([&*tabs, &plain].into_iter()), measure(&plain));
        let all = [&*tabs, &plain, &wide];
        let widest = all.map(measure).into_iter().fold(0., f32::max);
        assert_eq!(width(all.into_iter()), widest);
    }
}
