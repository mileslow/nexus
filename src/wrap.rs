//! Soft wrap for the file viewer's source: where each row of text breaks
//! so that it fits the width of the view. Only the drawing wraps; the file
//! keeps its long lines. The font is monospaced, so a row's width is a
//! count of columns, and every row on screen stays one line high.

use std::collections::HashMap;
use std::ops::Range;

/// How many columns `c` takes in a monospaced font: two for the wide
/// characters of East Asian scripts and for emoji, one for the rest.
pub fn char_columns(c: char) -> usize {
    let code = c as u32;
    if code < 0x1100 {
        return 1;
    }
    let wide = matches!(
        code,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    );
    if wide {
        2
    } else {
        1
    }
}

/// How many columns `text` takes.
pub fn columns(text: &str) -> usize {
    text.chars().map(char_columns).sum()
}

/// The byte of `text` that `column` columns along falls before.
pub fn offset_at_column(text: &str, column: usize) -> usize {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        let width = char_columns(c);
        if used + width > column {
            return at;
        }
        used += width;
    }
    text.len()
}

/// The spans of `spans` that fall in bytes `within` of a text, counted
/// from the start of `within`: the styles of one part of a wrapped row.
pub fn clip<T>(
    spans: impl IntoIterator<Item = (Range<usize>, T)>,
    within: &Range<usize>,
) -> Vec<(Range<usize>, T)> {
    spans
        .into_iter()
        .filter_map(|(range, style)| {
            let start = range.start.max(within.start);
            let end = range.end.min(within.end);
            (start < end).then(|| (start - within.start..end - within.start, style))
        })
        .collect()
}

/// A row of text that takes more than one row on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wrapped {
    /// The bytes its later parts begin at, in order.
    pub breaks: Vec<usize>,
    /// The columns its later parts are moved in by, to line up under the
    /// indentation of its first.
    pub indent: usize,
}

/// Where `text` breaks to fit `columns` columns, or `None` if it fits as
/// it is. A row breaks after a space where it can, and otherwise wherever
/// it fills; spaces at the end of a row may hang past the edge. The text is
/// as drawn: tabs are already spaces.
pub fn wrap_line(text: &str, columns: usize) -> Option<Wrapped> {
    let columns = columns.max(1);
    // No character is wider in columns than in bytes.
    if text.len() <= columns {
        return None;
    }
    let leading = text.chars().take_while(|c| *c == ' ').count();
    // Lining up under a deep indent would leave too little room.
    let indent = if leading * 2 <= columns { leading } else { 0 };
    let mut breaks = Vec::new();
    // The byte the row being filled begins at, the columns it has used,
    // and the most it can take.
    let mut start = 0;
    let mut used = 0;
    let mut limit = columns;
    // Just past the last space it could break after, and the columns used
    // up to there.
    let mut after_space: Option<(usize, usize)> = None;
    for (at, c) in text.char_indices() {
        let width = char_columns(c);
        if used + width > limit && at > start {
            if c == ' ' {
                // A space hangs at the end of the row rather than begin one.
                used += width;
                after_space = Some((at + 1, used));
                continue;
            }
            let (cut, before) = match after_space {
                Some((end, before)) if end > start => (end, before),
                _ => (at, used),
            };
            breaks.push(cut);
            start = cut;
            used -= before;
            limit = columns - indent;
            after_space = None;
        }
        used += width;
        // Spaces of the indentation are no place to break.
        if c == ' ' && at >= leading {
            after_space = Some((at + 1, used));
        }
    }
    (!breaks.is_empty()).then_some(Wrapped { breaks, indent })
}

/// How the rows of the source are drawn when long lines wrap: each takes
/// one or more rows on screen. A row of the source is a line of the file,
/// or among inline changes, a line that was removed from it.
#[derive(Debug, Default)]
pub struct Wraps {
    /// The columns the rows were broken to fit.
    pub columns: usize,
    /// The row on screen that each row of the source begins on, and after
    /// the last, how many rows there are on screen.
    starts: Vec<usize>,
    /// The rows of the source that take more than one row on screen.
    wrapped: HashMap<usize, Wrapped>,
}

impl Wraps {
    /// Breaks `rows` to fit `columns` columns.
    pub fn new<'a>(columns: usize, rows: impl Iterator<Item = &'a str>) -> Self {
        let mut starts = vec![0];
        let mut wrapped = HashMap::new();
        let mut screen = 0;
        for (row, text) in rows.enumerate() {
            let parts = match wrap_line(text, columns) {
                Some(wraps) => {
                    let parts = wraps.breaks.len() + 1;
                    wrapped.insert(row, wraps);
                    parts
                }
                None => 1,
            };
            screen += parts;
            starts.push(screen);
        }
        Self {
            columns,
            starts,
            wrapped,
        }
    }

    /// How many rows of the source there are.
    pub fn rows(&self) -> usize {
        self.starts.len() - 1
    }

    /// How many rows there are on screen.
    pub fn screen_rows(&self) -> usize {
        self.starts.last().copied().unwrap_or(0)
    }

    /// How many rows on screen `row` of the source takes.
    pub fn parts(&self, row: usize) -> usize {
        self.wrapped
            .get(&row)
            .map_or(1, |wrapped| wrapped.breaks.len() + 1)
    }

    /// The row on screen that part `part` of `row` is on. Past the last
    /// row of the source is the last row on screen.
    pub fn screen_row(&self, row: usize, part: usize) -> usize {
        match self.starts.get(row).filter(|_| row < self.rows()) {
            Some(first) => first + part.min(self.parts(row) - 1),
            None => self.screen_rows().saturating_sub(1),
        }
    }

    /// The row of the source on row `screen` of the screen, and which of
    /// its parts that is.
    pub fn locate(&self, screen: usize) -> (usize, usize) {
        if self.rows() == 0 {
            return (0, 0);
        }
        let row = self
            .starts
            .partition_point(|start| *start <= screen)
            .saturating_sub(1)
            .min(self.rows() - 1);
        let part = (screen - self.starts[row]).min(self.parts(row) - 1);
        (row, part)
    }

    /// The byte part `part` of `row` begins at. Past its last part is
    /// where the last begins.
    pub fn start(&self, row: usize, part: usize) -> usize {
        match (part, self.wrapped.get(&row)) {
            (0, _) | (_, None) => 0,
            (part, Some(wrapped)) => wrapped.breaks[(part - 1).min(wrapped.breaks.len() - 1)],
        }
    }

    /// The bytes of `row`'s text, `len` long, that part `part` shows.
    pub fn range(&self, row: usize, part: usize, len: usize) -> Range<usize> {
        let start = self.start(row, part).min(len);
        let end = self
            .wrapped
            .get(&row)
            .and_then(|wrapped| wrapped.breaks.get(part))
            .map_or(len, |end| (*end).min(len));
        start..end.max(start)
    }

    /// The part of `row` that byte `offset` is drawn in. A byte a part
    /// begins at is in that part, not at the end of the one before.
    pub fn part_at(&self, row: usize, offset: usize) -> usize {
        self.wrapped.get(&row).map_or(0, |wrapped| {
            wrapped.breaks.partition_point(|start| *start <= offset)
        })
    }

    /// The columns part `part` of `row` is moved in by.
    pub fn indent(&self, row: usize, part: usize) -> usize {
        match (part, self.wrapped.get(&row)) {
            (0, _) | (_, None) => 0,
            (_, Some(wrapped)) => wrapped.indent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows `text` is drawn as at `columns` columns.
    fn rows(text: &str, columns: usize) -> Vec<&str> {
        let Some(wrapped) = wrap_line(text, columns) else {
            return vec![text];
        };
        let mut starts = vec![0];
        starts.extend(&wrapped.breaks);
        starts.push(text.len());
        starts.windows(2).map(|pair| &text[pair[0]..pair[1]]).collect()
    }

    #[test]
    fn a_line_that_fits_does_not_wrap() {
        assert_eq!(wrap_line("short line", 10), None);
        assert_eq!(wrap_line("", 3), None);
    }

    #[test]
    fn rows_break_after_spaces() {
        assert_eq!(
            rows("the quick brown fox jumps", 10),
            ["the quick ", "brown fox ", "jumps"]
        );
    }

    #[test]
    fn a_word_too_long_for_a_row_breaks_where_the_row_fills() {
        assert_eq!(rows("abcdefghijkl", 5), ["abcde", "fghij", "kl"]);
        assert_eq!(rows("ab abcdefghijkl", 5), ["ab ", "abcde", "fghij", "kl"]);
    }

    #[test]
    fn spaces_hang_at_the_end_of_a_row() {
        assert_eq!(rows("abcde   fgh", 5), ["abcde   ", "fgh"]);
    }

    #[test]
    fn later_rows_line_up_under_the_indentation() {
        let wrapped = wrap_line("    one two three four", 12).unwrap();
        assert_eq!(wrapped.indent, 4);
        // Eight columns are left beside the indent.
        assert_eq!(
            rows("    one two three four", 12),
            ["    one two ", "three ", "four"]
        );
        // An indent of more than half the width is not kept.
        assert_eq!(wrap_line("        abcdefgh", 12).unwrap().indent, 0);
    }

    #[test]
    fn the_indentation_itself_is_no_place_to_break() {
        assert_eq!(rows("      abcdefgh", 8), ["      ab", "cdefgh"]);
    }

    #[test]
    fn wide_characters_take_two_columns() {
        assert_eq!(char_columns('a'), 1);
        assert_eq!(char_columns('漢'), 2);
        assert_eq!(rows("漢字漢字漢字", 4), ["漢字", "漢字", "漢字"]);
    }

    #[test]
    fn rows_on_screen_map_to_rows_of_the_source_and_back() {
        let lines = ["short", "the quick brown fox jumps", "", "abcdefghijkl"];
        let wraps = Wraps::new(10, lines.iter().copied());
        assert_eq!(wraps.rows(), 4);
        // 1 + 3 + 1 + 2
        assert_eq!(wraps.screen_rows(), 7);
        assert_eq!(wraps.screen_row(1, 0), 1);
        assert_eq!(wraps.screen_row(1, 2), 3);
        assert_eq!(wraps.screen_row(3, 1), 6);
        // A part past the last is the last; a row past the end, the end.
        assert_eq!(wraps.screen_row(1, 9), 3);
        assert_eq!(wraps.screen_row(9, 0), 6);
        let located: Vec<_> = (0..8).map(|screen| wraps.locate(screen)).collect();
        assert_eq!(
            located,
            [(0, 0), (1, 0), (1, 1), (1, 2), (2, 0), (3, 0), (3, 1), (3, 1)]
        );
        let line = lines[1];
        assert_eq!(&line[wraps.range(1, 1, line.len())], "brown fox ");
        assert_eq!(wraps.range(0, 0, 5), 0..5);
        // The byte a part begins at belongs to it.
        assert_eq!(wraps.part_at(1, 9), 0);
        assert_eq!(wraps.part_at(1, 10), 1);
        assert_eq!(wraps.part_at(1, 25), 2);
        assert_eq!(wraps.part_at(0, 3), 0);
    }

    #[test]
    fn styles_are_cut_to_the_part_they_fall_in() {
        let spans = [(0..4, 'a'), (4..12, 'b'), (14..20, 'c')];
        assert_eq!(clip(spans.clone(), &(0..10)), [(0..4, 'a'), (4..10, 'b')]);
        assert_eq!(clip(spans.clone(), &(10..16)), [(0..2, 'b'), (4..6, 'c')]);
        assert_eq!(clip(spans, &(12..14)), []);
    }

    #[test]
    fn columns_count_wide_characters_twice() {
        assert_eq!(columns("ab漢"), 4);
        assert_eq!(offset_at_column("ab漢c", 0), 0);
        assert_eq!(offset_at_column("ab漢c", 2), 2);
        // Partway into a wide character is before it.
        assert_eq!(offset_at_column("ab漢c", 3), 2);
        assert_eq!(offset_at_column("ab漢c", 4), 5);
        assert_eq!(offset_at_column("ab漢c", 40), 6);
    }

    #[test]
    fn a_part_past_the_last_is_the_last() {
        let wraps = Wraps::new(5, ["abcdefghijkl"].into_iter());
        assert_eq!(wraps.start(0, 0), 0);
        assert_eq!(wraps.start(0, 2), 10);
        assert_eq!(wraps.start(0, 7), 10);
        assert_eq!(wraps.range(0, 7, 12), 10..12);
        assert_eq!(wraps.indent(0, 1), 0);
    }

    #[test]
    fn no_rows_locate_to_the_start() {
        let wraps = Wraps::new(10, std::iter::empty());
        assert_eq!(wraps.screen_rows(), 0);
        assert_eq!(wraps.locate(0), (0, 0));
        assert_eq!(wraps.screen_row(0, 0), 0);
    }
}
