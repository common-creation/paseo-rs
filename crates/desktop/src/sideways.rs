//! How far the long lines of a diff are scrolled, file by file (upstream
//! `git/diff-document/horizontal-offsets`).

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use paseo_protocol::checkout::ParsedDiffFile;
use rune::Live;

use crate::review::hunk_header;
use crate::state::file_tab::{columns, columns_width};

/// The scroll of the files of one diff.
#[derive(Debug, Default)]
pub(crate) struct Sideways {
    /// The files that were measured, and the columns of the longest line of each.
    files: Arc<Vec<ParsedDiffFile>>,
    longest: Rc<[usize]>,
    /// By path, how far the source is moved. The lines follow it without being drawn anew.
    moved: BTreeMap<String, Live<[f32; 2]>>,
}

/// The scroll of one file.
#[derive(Clone, Debug)]
pub(crate) struct FileScroll {
    pub(crate) moved: Live<[f32; 2]>,
    /// How wide its source is, or a little more.
    pub(crate) width: f32,
}

impl Sideways {
    /// The scroll of each of the files. Those that are gone lose theirs.
    pub(crate) fn of(&mut self, files: &Arc<Vec<ParsedDiffFile>>) -> Vec<FileScroll> {
        if !Arc::ptr_eq(&self.files, files) || self.longest.len() != files.len() {
            let longest = files.iter().map(|file| {
                let hunks = file.hunks.iter().map(|hunk| columns(&hunk_header(hunk)));
                let lines = file.hunks.iter().flat_map(|hunk| &hunk.lines);
                let lines = lines.map(|line| columns(&line.content));
                hunks.chain(lines).max().unwrap_or_default()
            });
            self.longest = longest.collect();
            let mut kept = std::mem::take(&mut self.moved);
            let moved = files.iter().map(|file| {
                let moved = kept.remove(&file.path);
                let moved = moved.unwrap_or_else(|| Live::new([0.; 2]));
                (file.path.clone(), moved)
            });
            self.moved = moved.collect();
            self.files = files.clone();
        }
        let files = files.iter().zip(&*self.longest);
        let scrolls = files.map(|(file, longest)| FileScroll {
            moved: self.moved[&file.path].clone(),
            width: columns_width(*longest),
        });
        scrolls.collect()
    }
}
