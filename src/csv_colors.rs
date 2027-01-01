//! Colors for CSV files: each column has its own color.

use std::{ops::Range, rc::Rc, time::Duration};

use gpui_kit::{
    HighlightStyle, SharedString, Window,
    base::input::{
        EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
        InputHighlighterFactory, Rope, RopeExt as _,
    },
    component::highlighter::SyntaxHighlighter,
};

/// Styles that exist in the light and in the dark theme.
const STYLES: [&str; 5] = ["variable", "string", "keyword", "constant", "type"];
const SEPARATORS: [char; 4] = [',', ';', '\t', '|'];

pub fn factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        if language == "csv" {
            return Some(Box::new(CsvColors::default()));
        }
        // The tab was a CSV, and now it is something else.
        (language != "text")
            .then(|| Box::new(OtherColors::new(language)) as Box<dyn InputHighlighter>)
    })
}

/// Colors for the other languages. The normal highlighter of the editor is
/// private. This one reads the text in the UI thread and cannot fold.
struct OtherColors {
    highlighter: SyntaxHighlighter,
    /// The text needs too much time, so show it with no colors.
    too_slow: bool,
}

/// The window does not answer while the colors are being prepared.
const MAX_WAIT: Duration = Duration::from_millis(300);

impl OtherColors {
    fn new(language: &str) -> Self {
        Self {
            highlighter: SyntaxHighlighter::new(language),
            too_slow: false,
        }
    }
}

impl InputHighlighter for OtherColors {
    fn language(&self) -> SharedString {
        self.highlighter.language().clone()
    }

    fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut gpui_kit::Context<EditorState>,
    ) {
        if !self.too_slow {
            let edit = edit.map(|edit| {
                let point = |point: gpui_kit::base::input::Point| {
                    tree_sitter::Point::new(point.row, point.column)
                };
                tree_sitter::InputEdit {
                    start_byte: edit.start_byte,
                    old_end_byte: edit.old_end_byte,
                    new_end_byte: edit.new_end_byte,
                    start_position: point(edit.start_position),
                    old_end_position: point(edit.old_end_position),
                    new_end_position: point(edit.new_end_position),
                }
            });
            self.too_slow = !self.highlighter.update(edit, text, Some(MAX_WAIT));
        }
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        if self.too_slow {
            return vec![(range.clone(), HighlightStyle::default())];
        }
        self.highlighter.styles(range, resolver)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

#[derive(Default)]
struct CsvColors {
    text: Rope,
    separator: char,
}

impl InputHighlighter for CsvColors {
    fn language(&self) -> SharedString {
        "csv".into()
    }

    fn update(
        &mut self,
        _: Option<InputEdit>,
        text: &Rope,
        _: bool,
        _: &mut Window,
        _: &mut gpui_kit::Context<EditorState>,
    ) {
        self.text = text.clone();
        let first_line: String = text
            .chars()
            .take(10_000)
            .take_while(|c| *c != '\n')
            .collect();
        self.separator = find_separator(&first_line);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let range = range.start.min(self.text.len())..range.end.min(self.text.len());
        // Start at the beginning of the line, to count the columns.
        let row = self.text.offset_to_point(range.start).row;
        let line_start = self.text.line_start_offset(row);
        let text = self.text.slice(line_start..range.end).to_string();
        columns(&text, self.separator)
            .into_iter()
            .filter_map(|(part, column)| {
                let start = (part.start + line_start).max(range.start);
                let end = (part.end + line_start).min(range.end);
                let style = resolver.style(STYLES[column % STYLES.len()]);
                (start < end).then(|| (start..end, style.unwrap_or_default()))
            })
            .collect()
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

fn find_separator(line: &str) -> char {
    let count = |separator: &char| line.matches(*separator).count();
    // With the same count, the first one of the list wins.
    let best = SEPARATORS.into_iter().rev().max_by_key(count);
    best.unwrap_or(',')
}

/// Cut the text in parts, each with its column number. The parts cover all the
/// text.
fn columns(text: &str, separator: char) -> Vec<(Range<usize>, usize)> {
    let mut parts = Vec::new();
    let (mut start, mut column, mut quoted) = (0, 0, false);
    for (ix, c) in text.char_indices() {
        if c == '"' {
            quoted = !quoted;
        } else if !quoted && (c == separator || c == '\n') {
            let end = ix + c.len_utf8();
            parts.push((start..end, column));
            start = end;
            column = if c == '\n' { 0 } else { column + 1 };
        }
    }
    if start < text.len() {
        parts.push((start..text.len(), column));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_columns() {
        assert_eq!(find_separator("a;b;c,d"), ';');
        assert_eq!(find_separator("a\tb"), '\t');
        assert_eq!(find_separator("a"), ',');
        let text = "a,\"b,\n c\",ñ\nd,e";
        let parts = columns(text, ',');
        let parts: Vec<_> = (parts.into_iter())
            .map(|(range, column)| (&text[range], column))
            .collect();
        let expected = [
            ("a,", 0),
            ("\"b,\n c\",", 1),
            ("ñ\n", 2),
            ("d,", 0),
            ("e", 1),
        ];
        assert_eq!(parts, expected);
    }
}
