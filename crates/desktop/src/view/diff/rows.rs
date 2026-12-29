//! The rows of the diff, and the source that is selected in them (upstream
//! `git/diff-document/{model,hit-testing}`).
use super::{NEW_SOURCE, OLD_SOURCE, SOURCE, split_rows};
use crate::explorer::DiffDocument;
use crate::preferences::DiffLayout;
use paseo_protocol::ReviewCommentSide;
use paseo_protocol::checkout::{DiffFileStatus, DiffLine, DiffLineType, ParsedDiffFile};
use rune::VirtualDocumentEndpoint;
use std::{borrow::Cow, collections::BTreeSet, sync::Arc};

pub(super) struct Rows {
    document: DiffDocument,
    files: Arc<Vec<ParsedDiffFile>>,
    layout: DiffLayout,
    rows: Vec<Row>,
}

struct Row {
    file: usize,
    kind: Kind,
}

enum Kind {
    File,
    Notice(&'static str),
    Hunk(usize),
    Line(LineRow),
}

/// A line of a unified diff, or two of a split one, with the numbers they have on each side.
struct LineRow {
    hunk: usize,
    lines: [Option<usize>; 2],
    numbers: [u64; 2],
}

/// What a row shows.
pub(super) enum Shown<'a> {
    File,
    Notice(&'static str),
    Hunk(String),
    Unified(&'a DiffLine, [u64; 2]),
    Split([Option<&'a DiffLine>; 2], [u64; 2]),
}

impl Rows {
    pub(super) fn new(
        document: DiffDocument,
        files: &Arc<Vec<ParsedDiffFile>>,
        layout: DiffLayout,
        collapsed: &BTreeSet<String>,
    ) -> Self {
        let mut rows = Vec::new();
        for (index, file) in files.iter().enumerate() {
            let mut push = |kind| rows.push(Row { file: index, kind });
            push(Kind::File);
            if collapsed.contains(&file.path) {
                continue;
            }
            match file.status {
                Some(DiffFileStatus::Binary) => push(Kind::Notice("バイナリファイル")),
                Some(DiffFileStatus::TooLarge) => {
                    push(Kind::Notice("差分が大きすぎて表示できません"));
                }
                Some(DiffFileStatus::Ok) | None => {
                    for (hunk, content) in file.hunks.iter().enumerate() {
                        push(Kind::Hunk(hunk));
                        let mut numbers = [content.old_start as u64, content.new_start as u64];
                        let lines = match layout {
                            DiffLayout::Split => split_rows(&content.lines),
                            DiffLayout::Unified => unified_rows(&content.lines),
                        };
                        for lines in lines {
                            push(Kind::Line(LineRow {
                                hunk,
                                lines,
                                numbers,
                            }));
                            let counts = match (layout, lines[0]) {
                                (DiffLayout::Unified, Some(line)) => {
                                    let kind = content.lines[line].r#type;
                                    [kind != DiffLineType::Add, kind != DiffLineType::Remove]
                                }
                                _ => lines.map(|line| line.is_some()),
                            };
                            for (number, counts) in numbers.iter_mut().zip(counts) {
                                *number += u64::from(counts);
                            }
                        }
                    }
                }
            }
        }
        Self {
            document,
            files: files.clone(),
            layout,
            rows,
        }
    }

    pub(super) fn document(&self) -> &DiffDocument {
        &self.document
    }

    pub(super) fn layout(&self) -> DiffLayout {
        self.layout
    }

    /// The rows with the headers of the files.
    pub(super) fn headers(&self) -> impl Iterator<Item = usize> {
        let rows = self.rows.iter().enumerate();
        let headers = rows.filter(|(_, row)| matches!(row.kind, Kind::File));
        headers.map(|(index, _)| index)
    }

    /// Which of the files a row is of.
    pub(super) fn file_index(&self, index: usize) -> usize {
        self.rows[index].file
    }

    /// Whether a row is the last of its file.
    pub(super) fn ends_file(&self, index: usize) -> bool {
        let next = self.rows.get(index + 1);
        next.is_none_or(|next| next.file != self.rows[index].file)
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn key(&self, index: usize) -> String {
        let row = &self.rows[index];
        let path = &self.files[row.file].path;
        // The headers of the working diff are scrolled to by their keys.
        let diff = match self.document {
            DiffDocument::Working(_) => WORKING,
            DiffDocument::Commit(..) => COMMIT,
        };
        match &row.kind {
            Kind::File => format!("{diff}header-{path}"),
            Kind::Notice(_) => format!("{diff}notice-{path}"),
            Kind::Hunk(hunk) => format!("{diff}{HUNK}{hunk}-{path}"),
            Kind::Line(line) => {
                let [left, right] = line.lines.map(|line| line.map_or(-1, |line| line as i64));
                format!("{diff}line-{}-{left}-{right}-{path}", line.hunk)
            }
        }
    }

    pub(super) fn row(&self, index: usize) -> (&ParsedDiffFile, Shown<'_>) {
        let row = &self.rows[index];
        let file = &self.files[row.file];
        let shown = match &row.kind {
            Kind::File => Shown::File,
            Kind::Notice(notice) => Shown::Notice(notice),
            Kind::Hunk(hunk) => Shown::Hunk(crate::review::hunk_header(&file.hunks[*hunk])),
            Kind::Line(row) => {
                let lines = &file.hunks[row.hunk].lines;
                match (self.layout, row.lines) {
                    (DiffLayout::Unified, [Some(line), _]) => {
                        Shown::Unified(&lines[line], row.numbers)
                    }
                    (_, shown) => {
                        Shown::Split(shown.map(|line| line.map(|line| &lines[line])), row.numbers)
                    }
                }
            }
        };
        (file, shown)
    }

    /// The source of a row by its column.
    fn cells(&self, index: usize) -> [Option<Cow<'_, str>>; 2] {
        match self.row(index).1 {
            Shown::File | Shown::Notice(_) => [None, None],
            Shown::Hunk(title) => [Some(title.into()), None],
            Shown::Unified(line, _) => [Some((&line.content).into()), None],
            Shown::Split(lines, _) => lines.map(|line| line.map(|line| (&line.content).into())),
        }
    }

    /// The source from `start` to `end`, of the given side in a split diff.
    pub(super) fn selected(
        &self,
        start: &VirtualDocumentEndpoint,
        end: &VirtualDocumentEndpoint,
        side: Option<ReviewCommentSide>,
    ) -> Option<String> {
        self.between(position(start)?, position(end)?, side)
    }

    fn between(
        &self,
        (start, from): (Cell, usize),
        (end, to): (Cell, usize),
        side: Option<ReviewCommentSide>,
    ) -> Option<String> {
        let column = side.map(|side| match side {
            ReviewCommentSide::Old => 0,
            ReviewCommentSide::New => 1,
        });
        let mut selected = Vec::new();
        for row in start.0..=end.0.min(self.len().checked_sub(1)?) {
            for (index, source) in self.cells(row).into_iter().enumerate() {
                let cell = (row, index);
                let Some(source) = source else { continue };
                if column.is_some_and(|column| column != index) || cell < start || cell > end {
                    continue;
                }
                // An empty line shows a space.
                let from = if cell == start { from } else { 0 }.min(source.len());
                let to = if cell == end { to } else { source.len() }.min(source.len());
                selected.push(source.get(from..to)?.to_owned());
            }
        }
        (!selected.is_empty()).then(|| selected.join("\n"))
    }
}

const WORKING: &str = "working-diff-";
const COMMIT: &str = "commit-diff-";
const HUNK: &str = "hunk-";

/// The side of a split diff that a selection ends on. The header of a hunk is of neither.
pub(super) fn side_at(end: &VirtualDocumentEndpoint) -> Option<ReviewCommentSide> {
    let row = end.row_key();
    let row = row.strip_prefix(WORKING).or(row.strip_prefix(COMMIT))?;
    let ((_, column), _) = position(end).filter(|_| !row.starts_with(HUNK))?;
    Some([ReviewCommentSide::Old, ReviewCommentSide::New][column])
}

/// A row and the column in it.
type Cell = (usize, usize);

fn position(end: &VirtualDocumentEndpoint) -> Option<(Cell, usize)> {
    let column = match end.child_path().rsplit('/').next()? {
        SOURCE | OLD_SOURCE => 0,
        NEW_SOURCE => 1,
        _ => return None,
    };
    Some(((end.row_index(), column), end.byte_offset()))
}

fn unified_rows(lines: &[DiffLine]) -> Vec<[Option<usize>; 2]> {
    let shown = lines.iter().enumerate();
    let shown = shown.filter(|(_, line)| line.r#type != DiffLineType::Header);
    shown.map(|(index, _)| [Some(index), None]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use DiffLineType::{Add, Context, Remove};

    fn rows(layout: DiffLayout) -> Rows {
        let lines = [
            (Context, "a"),
            (Remove, "old"),
            (Remove, ""),
            (Add, "new"),
            (Context, "z"),
        ];
        let line = |(kind, content): (_, &str)| DiffLine {
            r#type: kind,
            content: content.into(),
            tokens: None,
        };
        let files = vec![ParsedDiffFile {
            path: "a.rs".into(),
            old_path: None,
            is_new: false,
            is_deleted: false,
            additions: 1.,
            deletions: 2.,
            hunks: vec![paseo_protocol::checkout::DiffHunk {
                old_start: 5.,
                old_count: 4.,
                new_start: 7.,
                new_count: 3.,
                lines: lines.map(line).into(),
            }],
            status: None,
        }];
        Rows::new(
            DiffDocument::Working(0),
            &Arc::new(files),
            layout,
            &BTreeSet::new(),
        )
    }

    #[test]
    fn the_break_between_two_lines_is_source() {
        let rows = rows(DiffLayout::Unified);
        let source = |from, to| rows.between(from, to, None);
        assert_eq!(source(((2, 0), 1), ((3, 0), 0)).as_deref(), Some("\n"));
        assert_eq!(source(((2, 0), 0), ((3, 0), 0)).as_deref(), Some("a\n"));
        // Around an empty line, which shows a space.
        let empty = source(((3, 0), 1), ((5, 0), 1));
        assert_eq!(empty.as_deref(), Some("ld\n\nn"));
        assert_eq!(source(((4, 0), 0), ((4, 0), 1)).as_deref(), Some(""));
        // A file header has none.
        assert_eq!(source(((0, 0), 0), ((0, 0), 1)), None);
    }

    #[test]
    fn a_split_diff_has_the_source_of_one_side_or_both() {
        let rows = rows(DiffLayout::Split);
        let all = |side| rows.between(((1, 0), 0), ((5, 1), 1), side).unwrap();
        assert_eq!(
            all(Some(ReviewCommentSide::Old)),
            "@@ -5,4 +7,3 @@\na\nold\n\nz"
        );
        assert_eq!(all(Some(ReviewCommentSide::New)), "a\nnew\nz");
        let both = rows.between(((3, 0), 1), ((5, 0), 1), None);
        assert_eq!(both.as_deref(), Some("ld\nnew\n\nz"));
    }

    #[test]
    fn lines_have_the_numbers_of_their_sides() {
        let numbers = |layout| {
            let rows = rows(layout);
            let row = |row| match rows.row(row).1 {
                Shown::Unified(_, numbers) | Shown::Split(_, numbers) => Some(numbers),
                _ => None,
            };
            (0..rows.len()).filter_map(row).collect::<Vec<_>>()
        };
        assert_eq!(
            numbers(DiffLayout::Unified),
            [[5, 7], [6, 8], [7, 8], [8, 8], [8, 9]]
        );
        assert_eq!(numbers(DiffLayout::Split), [[5, 7], [6, 8], [7, 9], [8, 9]]);
    }
}
