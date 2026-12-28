//! Commenting lines out in the source of a file (upstream `file-panels/source/editor/language`,
//! whose tokens the `toggleComment` of CodeMirror uses).

use std::ops::Range;

use oxc_allocator::Allocator;
use oxc_ast::ast::{JSXChild, JSXElement, JSXFragment};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use rune::{Caret, TextEdit};

/// How far around a selection the markers of a block comment are looked for, as CodeMirror's
/// `SearchMargin`.
const MARGIN: usize = 50;

type Block = (&'static str, &'static str);

#[derive(Clone, Copy, Default)]
struct Tokens {
    line: Option<&'static str>,
    block: Option<Block>,
}

/// Where a language has other comments than elsewhere in the file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Nested {
    None,
    Jsx(SourceType),
    /// The elements whose text is not markup.
    Markup(&'static [&'static str]),
}

const fn tokens(line: &'static str) -> Tokens {
    Tokens {
        line: Some(line),
        block: None,
    }
}

const fn both(line: &'static str, open: &'static str, close: &'static str) -> Tokens {
    Tokens {
        line: Some(line),
        block: Some((open, close)),
    }
}

const fn block(open: &'static str, close: &'static str) -> Tokens {
    Tokens {
        line: None,
        block: Some((open, close)),
    }
}

const C: Tokens = both("//", "/*", "*/");
const HASH: Tokens = tokens("#");
const MARKUP: Tokens = block("<!--", "-->");
const JSX: Tokens = block("{/*", "*/}");

/// The comments of the file's language, by the names upstream's editor knows files by.
fn language(path: &str) -> Option<(Tokens, Nested)> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let plain = |tokens| Some((tokens, Nested::None));
    if name.eq_ignore_ascii_case("dockerfile") {
        return plain(HASH);
    }
    if matches!(
        name,
        "Gemfile"
            | "Rakefile"
            | "Guardfile"
            | "Capfile"
            | "Podfile"
            | "Vagrantfile"
            | "Brewfile"
            | "Berksfile"
            | "Thorfile"
            | "Fastfile"
            | "Appfile"
            | "Dangerfile"
    ) {
        return plain(HASH);
    }
    let (_, extension) = name.rsplit_once('.')?;
    match extension.to_ascii_lowercase().as_str() {
        "jsx" => Some((C, Nested::Jsx(SourceType::jsx()))),
        "tsx" => Some((C, Nested::Jsx(SourceType::tsx()))),
        "js" | "ts" | "mjs" | "cjs" | "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "hxx" | "m"
        | "mm" | "scss" | "java" | "go" | "php" | "rs" | "cs" | "swift" | "dart" | "kt" | "kts"
        | "scala" | "sc" | "groovy" | "gradle" => plain(C),
        "py" | "yaml" | "yml" | "ex" | "exs" | "sh" | "bash" | "zsh" | "dockerfile" | "rb"
        | "rbw" | "rake" | "gemspec" | "ru" | "jbuilder" | "podspec" | "thor" | "toml" | "r"
        | "pl" | "pm" => plain(HASH),
        "css" => plain(block("/*", "*/")),
        "html" | "htm" => Some((MARKUP, Nested::Markup(&["script", "style", "textarea"]))),
        "svelte" => Some((MARKUP, Nested::Markup(&["script", "style"]))),
        "xml" | "md" => plain(MARKUP),
        "mdx" => plain(JSX),
        "nix" | "tf" | "tfvars" | "hcl" => plain(both("#", "/*", "*/")),
        "sql" => plain(both("--", "/*", "*/")),
        "lua" => plain(both("--", "--[[", "]]--")),
        "ps1" | "psm1" | "psd1" => plain(both("#", "<#", "#>")),
        "tex" | "sty" | "cls" => plain(tokens("%")),
        _ => None,
    }
}

fn overlaps(span: Span, at: usize) -> bool {
    (span.start as usize..span.end as usize).contains(&at)
}

/// Finds what is among the children of a JSX element at a place.
struct JsxPlace<'s> {
    source: &'s str,
    at: usize,
    /// The caret, whose line may start with an element.
    caret: usize,
    found: Option<Tokens>,
}

impl JsxPlace<'_> {
    /// Half of an element cannot be commented out: the other half would be left alone.
    fn element(&self, span: Span) -> Tokens {
        let text = &self.source[span.start as usize..span.end as usize];
        if text.contains('\n') {
            Tokens::default()
        } else {
            JSX
        }
    }

    fn children(&mut self, whole: Span, children: &[JSXChild<'_>], closing: Option<Span>) {
        // The `</` of the closing tag.
        if closing
            .is_some_and(|span| (span.start as usize..span.start as usize + 2).contains(&self.at))
        {
            self.found = Some(self.element(whole));
            return;
        }
        for (index, child) in children.iter().enumerate() {
            let span = child.span();
            if !overlaps(span, self.at) {
                continue;
            }
            let starts = span.start as usize == self.at;
            self.found = match child {
                JSXChild::Text(_) => {
                    let next = children.get(index + 1).filter(|child| {
                        matches!(child, JSXChild::Element(_) | JSXChild::Fragment(_))
                    });
                    Some(
                        next.map(GetSpan::span)
                            .filter(|span| self.starts_the_line(span.start as usize))
                            .map_or(JSX, |span| self.element(span)),
                    )
                }
                JSXChild::Element(_) | JSXChild::Fragment(_) if starts => Some(self.element(span)),
                JSXChild::ExpressionContainer(_) | JSXChild::Spread(_) if starts => Some(JSX),
                _ => self.found,
            };
        }
    }

    /// Only spaces are before `at` on the line of the caret.
    fn starts_the_line(&self, at: usize) -> bool {
        let line = line_of(self.source, self.caret);
        line.start <= at && at <= line.end && self.source[line.start..at].trim().is_empty()
    }
}

impl<'a> Visit<'a> for JsxPlace<'_> {
    fn visit_jsx_element(&mut self, it: &JSXElement<'a>) {
        let closing = it.closing_element.as_ref().map(|closing| closing.span);
        self.children(it.span, &it.children, closing);
        walk::walk_jsx_element(self, it);
    }

    fn visit_jsx_fragment(&mut self, it: &JSXFragment<'a>) {
        self.children(it.span, &it.children, Some(it.closing_fragment.span));
        walk::walk_jsx_fragment(self, it);
    }
}

/// Whether `at` is in the text of one of the `elements` of an HTML document.
fn in_raw_text(source: &str, elements: &[&str], at: usize) -> bool {
    let bytes = source.as_bytes();
    let named = |from: usize, name: &str| {
        let after = bytes.get(from + name.len());
        bytes
            .get(from..from + name.len())
            .is_some_and(|found| found.eq_ignore_ascii_case(name.as_bytes()))
            && after.is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/'))
    };
    let mut from = 0;
    while let Some(found) = source[from..].find('<') {
        let tag = from + found;
        if tag >= at {
            return false;
        }
        if source[tag..].starts_with("<!--") {
            let Some(end) = source[tag..].find("-->") else {
                return false;
            };
            from = tag + end + 3;
            continue;
        }
        let Some(name) = elements.iter().find(|name| named(tag + 1, name)) else {
            from = tag + 1;
            continue;
        };
        let mut quote = None;
        let end = bytes[tag..].iter().position(|&b| {
            match quote {
                Some(open) if open == b => quote = None,
                None if matches!(b, b'"' | b'\'') => quote = Some(b),
                _ => {}
            }
            quote.is_none() && b == b'>'
        });
        let Some(start) = end.map(|end| tag + end + 1) else {
            return false;
        };
        let mut close = start;
        let end = loop {
            match source[close..].find("</") {
                Some(found) if named(close + found + 2, name) => break close + found,
                Some(found) => close += found + 2,
                None => break source.len(),
            }
        };
        if (start..end).contains(&at) {
            return true;
        }
        from = end;
    }
    false
}

/// The line `at` is on, without its line break.
fn line_of(text: &str, at: usize) -> Range<usize> {
    let start = text[..at].rfind('\n').map_or(0, |found| found + 1);
    let end = text[at..].find('\n').map_or(text.len(), |found| at + found);
    let end = end - usize::from(text[start..end].ends_with('\r'));
    start..end
}

fn spaces(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

/// The comments of each place of a text.
struct Places<'s> {
    text: &'s str,
    language: Tokens,
    nested: Nested,
    caret: usize,
}

impl Places<'_> {
    fn at(&self, at: usize) -> Tokens {
        match self.nested {
            Nested::None => self.language,
            Nested::Markup(elements) if in_raw_text(self.text, elements, at) => Tokens::default(),
            Nested::Markup(_) => self.language,
            Nested::Jsx(kind) => {
                let allocator = Allocator::default();
                let parsed = Parser::new(&allocator, self.text, kind).parse();
                if parsed.fatal_error {
                    // Such as after commenting out where an expression of several lines starts.
                    let line = line_of(self.text, at);
                    let commented = self.text[line]
                        .trim_start()
                        .starts_with(JSX.block.unwrap().0);
                    return if commented { JSX } else { self.language };
                }
                let mut place = JsxPlace {
                    source: self.text,
                    at,
                    caret: self.caret,
                    found: None,
                };
                place.visit_program(&parsed.program);
                place.found.unwrap_or(self.language)
            }
        }
    }
}

/// Text to put in the place of a range.
type Change = (Range<usize>, String);

/// Comments the lines of `ranges` out, or back in when all of them are.
fn line_comments(places: &Places<'_>, ranges: &[Range<usize>]) -> Vec<Change> {
    struct Line {
        start: usize,
        indent: usize,
        /// How many characters the token goes after: the least indentation of the lines commented
        /// out together.
        column: usize,
        token: &'static str,
        commented: bool,
        empty: bool,
        single: bool,
    }
    let text = places.text;
    let mut lines: Vec<Line> = Vec::new();
    let mut last = None;
    for range in ranges {
        let first = lines.len();
        let Some(token) = places.at(line_of(text, range.start).start).line else {
            continue;
        };
        let mut at = range.start;
        while at <= range.end {
            let line = line_of(text, at);
            let taken = range.is_empty() || range.end > line.start;
            if taken && last.is_none_or(|last| line.start > last) {
                last = Some(line.start);
                let source = &text[line.clone()];
                let indent = spaces(source);
                lines.push(Line {
                    start: line.start,
                    indent,
                    column: source[..indent].chars().count(),
                    token,
                    commented: source[indent..].starts_with(token),
                    empty: indent == source.len(),
                    single: false,
                });
            }
            let Some(end) = text[line.end..].find('\n') else {
                break;
            };
            at = line.end + end + 1;
        }
        let added = &mut lines[first..];
        let filled = added.iter().filter(|line| !line.empty);
        let least = filled.map(|line| line.column).min().unwrap_or(0);
        for line in added.iter_mut().filter(|line| !line.empty) {
            line.column = least;
        }
        if let [line] = added {
            line.single = true;
        }
    }
    let out = lines
        .iter()
        .any(|line| !line.commented && (!line.empty || line.single));
    if !out {
        let commented = lines.iter().filter(|line| line.commented);
        return commented
            .map(|line| {
                let start = line.start + line.indent;
                let end = start + line.token.len();
                let space = usize::from(text[end..].starts_with(' '));
                (start..end + space, String::new())
            })
            .collect();
    }
    lines
        .iter()
        .filter(|line| line.single || !line.empty)
        .map(|line| {
            let mut before = text[line.start..].char_indices();
            let at = before
                .nth(line.column)
                .map_or(text.len(), |(at, _)| line.start + at);
            (at..at, format!("{} ", line.token))
        })
        .collect()
}

/// What the markers of the block comment around or in `range` take, with a space beside each.
fn block_comment(
    text: &str,
    (open, close): Block,
    range: &Range<usize>,
) -> Option<[Range<usize>; 2]> {
    let before = &text[text.floor_char_boundary(range.start.saturating_sub(MARGIN))..range.start];
    let after = &text[range.end..text.ceil_char_boundary(text.len().min(range.end + MARGIN))];
    let trimmed = before.trim_end();
    let space = spaces(after);
    if trimmed.ends_with(open) && after[space..].starts_with(close) {
        let open_end = range.start - (before.len() - trimmed.len());
        let close_start = range.end + space;
        let leading = before[trimmed.len()..].chars().next();
        let trailing = after[..space].chars().next_back();
        return Some([
            open_end - open.len()..open_end + leading.map_or(0, char::len_utf8),
            close_start - trailing.map_or(0, char::len_utf8)..close_start + close.len(),
        ]);
    }
    let inside = &text[range.clone()];
    let start = range.start + spaces(inside);
    let end = range.start + inside.trim_end().len();
    let rest = text.get(start..end)?.strip_prefix(open)?;
    let body = rest.strip_suffix(close)?;
    let space = |at: Option<char>| at.is_some_and(char::is_whitespace);
    // One space between the markers is that of the opening one.
    let leading = body.chars().next().filter(|c| space(Some(*c)));
    let leading = leading.map_or(0, char::len_utf8);
    let trailing = body[leading..]
        .chars()
        .next_back()
        .filter(|c| space(Some(*c)));
    let trailing = trailing.map_or(0, char::len_utf8);
    Some([
        start..start + open.len() + leading,
        end - close.len() - trailing..end,
    ])
}

/// Puts the lines of `ranges` in block comments, or takes them out when all of them are in one.
fn block_comments(places: &Places<'_>, ranges: &[Range<usize>]) -> Vec<Change> {
    let text = places.text;
    let mut lines: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        let first = line_of(text, range.start);
        let mut last = line_of(text, range.end);
        if last.start > first.start && last.start == range.end {
            last = line_of(text, range.end - 1);
        }
        match lines.last_mut() {
            Some(before) if before.end > first.start => before.end = last.end,
            _ => {
                let start = first.start + spaces(&text[first.clone()]);
                lines.push(start..last.end);
            }
        }
    }
    let mut found = Vec::new();
    for range in &lines {
        let Some(block) = places.at(range.start).block else {
            return Vec::new();
        };
        found.push((range, block, block_comment(text, block, range)));
    }
    if found.iter().all(|(.., comment)| comment.is_some()) {
        let markers = found.into_iter().filter_map(|(.., comment)| comment);
        return markers.flatten().map(|at| (at, String::new())).collect();
    }
    found
        .into_iter()
        .filter(|(.., comment)| comment.is_none())
        .flat_map(|(range, (open, close), _)| {
            [
                (range.start..range.start, format!("{open} ")),
                (range.end..range.end, format!(" {close}")),
            ]
        })
        .collect()
}

/// Where `at` goes with the changes: after what is put there, or before it.
fn moved(changes: &[Change], at: usize, after: bool) -> usize {
    let mut to = at;
    for (range, with) in changes {
        if range.start > at || (range.is_empty() && range.start == at && !after) {
            break;
        }
        to = to + with.len() - (range.end.min(at) - range.start);
    }
    to
}

/// Comments the lines of the selection out, or back in. Returns whether the text changed.
pub(crate) fn toggle(edit: &mut TextEdit, path: &str) -> bool {
    let Some((tokens, nested)) = language(path) else {
        return false;
    };
    if edit.is_composing() {
        return false;
    }
    let carets = edit.carets();
    let range = |caret: &Caret| caret.anchor.min(caret.focus)..caret.anchor.max(caret.focus);
    let mut ranges: Vec<_> = carets.iter().map(range).collect();
    let main = ranges[0].start;
    ranges.sort_by_key(|range| range.start);
    let places = Places {
        text: &edit.text,
        language: tokens,
        nested,
        caret: carets[0].focus,
    };
    let kind = places.at(line_of(&edit.text, main).start);
    let changes = if kind.line.is_some() {
        line_comments(&places, &ranges)
    } else if kind.block.is_some() {
        block_comments(&places, &ranges)
    } else {
        Vec::new()
    };
    let (Some(first), Some(last)) = (changes.first(), changes.last()) else {
        return false;
    };
    let whole = first.0.start..last.0.end;
    let mut with = String::new();
    let mut from = whole.start;
    for (range, text) in &changes {
        with.push_str(&edit.text[from..range.start]);
        with.push_str(text);
        from = range.end;
    }
    let line = kind.line.is_some();
    let carets = carets.iter().map(|caret| {
        let end = |at: usize, other: usize| {
            // What is selected stays selected, and a caret stays with what follows a line's token.
            let after = if at == other { line } else { at < other };
            moved(&changes, at, after)
        };
        Caret::selection(
            end(caret.anchor, caret.focus),
            end(caret.focus, caret.anchor),
        )
    });
    let carets: Vec<_> = carets.collect();
    edit.undo_group(|edit| {
        edit.clear_extra_carets();
        edit.set_selection(whole.start, whole.end);
        edit.insert(&with);
        edit.set_carets(carets[0], carets[1..].iter().copied());
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Toggles at the first `line`, and returns the text.
    fn toggled(edit: &mut TextEdit, path: &str) -> Option<String> {
        toggle(edit, path).then(|| edit.text.clone())
    }

    #[test]
    fn a_line_is_commented_out_and_back_in_as_its_language_does() {
        for (path, source, commented) in [
            ("source.ts", "const value = 1;", "// const value = 1;"),
            ("source.py", "value = 1", "# value = 1"),
            ("source.css", "body {}", "/* body {} */"),
            ("source.html", "<p>text</p>", "<!-- <p>text</p> -->"),
            ("source.md", "text", "<!-- text -->"),
            ("source.mdx", "text", "{/* text */}"),
            ("source.ex", "value = 1", "# value = 1"),
            ("source.cs", "var value = 1;", "// var value = 1;"),
            ("source.nix", "1", "# 1"),
            ("a/Dockerfile", "FROM a", "# FROM a"),
            ("Main.RS", "  fn 猫() {}", "  // fn 猫() {}"),
            ("a.sql", "", "-- "),
        ] {
            let mut edit = TextEdit::new(source);
            edit.set_caret(0);
            assert_eq!(toggled(&mut edit, path).as_deref(), Some(commented));
            assert_eq!(toggled(&mut edit, path).as_deref(), Some(source), "{path}");
        }
        for path in ["data.json", "a.txt", "Makefile", "CMakeLists.txt", "a.vue"] {
            assert!(!toggle(&mut TextEdit::new("{}"), path), "{path}");
        }
    }

    #[test]
    fn the_lines_of_a_selection_share_an_indentation() {
        let source = "a {\n    b\n\n  c\n}\n";
        let mut edit = TextEdit::new(source);
        // Not the line the selection ends at the start of.
        let end = source.find('}').unwrap();
        edit.set_selection(end, 6);
        let commented = "a {\n  //   b\n\n  // c\n}\n";
        assert_eq!(toggled(&mut edit, "a.rs").as_deref(), Some(commented));
        assert_eq!((edit.anchor, edit.focus), (end + 6, 9));
        assert_eq!(toggled(&mut edit, "a.rs").as_deref(), Some(source));
        assert_eq!((edit.anchor, edit.focus), (end, 6));
        edit.undo();
        assert_eq!(edit.text, commented);
        edit.undo();
        assert_eq!(edit.text, source);
        // One line of them that is not commented out makes all of them.
        let mut edit = TextEdit::new("// a\nb");
        edit.set_selection(0, 6);
        let more = "// // a\n// b";
        assert_eq!(toggled(&mut edit, "a.rs").as_deref(), Some(more));
        // Spaces of several bytes count as one.
        let mut edit = TextEdit::new(" a\n\u{3000}\u{3000}b");
        edit.set_selection(0, edit.text.len());
        let wide = " // a\n\u{3000}// \u{3000}b";
        assert_eq!(toggled(&mut edit, "a.rs").as_deref(), Some(wide));
        let mut edit = TextEdit::new("/*\u{3000}\nbody {}\n\u{3000}*/");
        edit.set_caret(8);
        let bare = "\nbody {}\n";
        assert_eq!(toggled(&mut edit, "a.css").as_deref(), Some(bare));
        // A block takes them together, and each caret its own line.
        let mut edit = TextEdit::new("  a\n  b\n");
        edit.set_selection(0, 8);
        let block = "  /* a\n  b */\n";
        assert_eq!(toggled(&mut edit, "a.css").as_deref(), Some(block));
        assert_eq!(toggled(&mut edit, "a.css").as_deref(), Some("  a\n  b\n"));
        edit.set_caret(7);
        edit.add_caret(2);
        let each = "  // a\n  // b\n";
        assert_eq!(toggled(&mut edit, "a.rs").as_deref(), Some(each));
        assert_eq!(edit.carets(), [Caret::caret(13), Caret::caret(5)]);
    }

    const VIEW: &str = "const view = (
  <div
    className=\"x\"
    onClick={() => go()}
  >
    text
    {value}
    <span />
{flag}
<br />
    note
    <Foo
      a=\"1\"
    />
    <span>
      label
    </span>
    {items.map(() => {
      const item = 1;
    })}
  </div>
);";

    #[test]
    fn jsx_children_take_the_comments_of_an_expression() {
        for (line, commented) in [
            ("text", "{/* text */}"),
            ("{value}", "{/* {value} */}"),
            ("<span />", "{/* <span /> */}"),
            ("{flag}", "{/* {flag} */}"),
            ("<br />", "{/* <br /> */}"),
            ("className=\"x\"", "// className=\"x\""),
            ("onClick={() => go()}", "// onClick={() => go()}"),
            ("a=\"1\"", "// a=\"1\""),
            ("const item = 1;", "// const item = 1;"),
            ("note", "{/* note */}"),
            ("{items.map(() => {", "{/* {items.map(() => { */}"),
        ] {
            for path in ["view.tsx", "view.jsx"] {
                let mut edit = TextEdit::new(VIEW);
                edit.set_caret(VIEW.find(line).unwrap());
                let changed = VIEW.replacen(line, commented, 1);
                assert_eq!(toggled(&mut edit, path), Some(changed));
                assert_eq!(toggled(&mut edit, path).as_deref(), Some(VIEW), "{line}");
            }
        }
        // Half of an element that takes several lines.
        for line in ["<Foo", "    <Foo", "<span>", "</span>", "</div>"] {
            let mut edit = TextEdit::new(VIEW);
            edit.set_caret(VIEW.find(line).unwrap());
            assert!(!toggle(&mut edit, "view.tsx"), "{line}");
            assert_eq!(edit.text, VIEW);
        }
    }

    #[test]
    fn markup_has_no_comments_in_its_scripts() {
        let source = "<!-- <script> -->\n<p>\n<Script a='>'>\nconst a = \"</b>\";\n</script>\n<style>\na {}\n</style>\n<br>";
        for path in ["page.html", "page.svelte"] {
            for line in ["const a", "a {}"] {
                let mut edit = TextEdit::new(source);
                edit.set_caret(source.find(line).unwrap());
                assert!(!toggle(&mut edit, path), "{line}");
            }
            for line in ["<p>", "<style>", "<br>"] {
                let mut edit = TextEdit::new(source);
                edit.set_caret(source.find(line).unwrap());
                assert!(toggle(&mut edit, path), "{line}");
            }
        }
    }
}
