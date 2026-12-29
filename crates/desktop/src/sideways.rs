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
    /// By path, how far the source is moved. The lines follow it without being drawn anew.
    moved: BTreeMap<String, Live<[f32; 2]>>,
}

/// The scroll of one file.
#[derive(Clone, Debug)]
pub(crate) struct FileScroll {
    pub(crate) moved: Live<[f32; 2]>,
    /// How wide its lines and the headers of its hunks are.
    pub(crate) lines: f32,
    pub(crate) hunks: f32,
    pub(crate) viewport: f32,
}

impl Sideways {
    /// The scroll of each of the files. Those that are gone lose theirs.
    pub(crate) fn of(&mut self, files: &Arc<Vec<ParsedDiffFile>>) -> Vec<FileScroll> {
        let cell = crate::view::terminal::cell_size();
        if !Arc::ptr_eq(&self.files, files) || self.cell != cell {
            let widths = files.iter().map(|file| {
                let hunks: Vec<_> = file.hunks.iter().map(hunk_header).collect();
                let lines = file.hunks.iter().flat_map(|hunk| &hunk.lines);
                let lines = lines.filter(|line| line.r#type != DiffLineType::Header);
                let lines = lines.map(|line| line.content.as_str());
                [width(lines), width(hunks.iter().map(String::as_str))]
            });
            self.widths = widths.collect();
            self.cell = cell;
            let mut kept = std::mem::take(&mut self.moved);
            let moved = files.iter().map(|file| {
                let moved = kept.remove(&file.path);
                let moved = moved.unwrap_or_else(|| Live::new([0.; 2]));
                (file.path.clone(), moved)
            });
            self.moved = moved.collect();
            self.files = files.clone();
        }
        let files = files.iter().zip(&*self.widths);
        let scrolls = files.map(|(file, [lines, hunks])| FileScroll {
            moved: self.moved[&file.path].clone(),
            lines: *lines,
            hunks: *hunks,
            viewport: self.viewport,
        });
        scrolls.collect()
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
