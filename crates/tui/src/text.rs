//! Turning text from anywhere into lines that fit.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::{BOLD, Theme};

/// Removes what could move the cursor or change colors: output of tools and
/// models is not to be trusted with the terminal.
pub fn clean(text: &str) -> String {
    text.replace('\t', "    ")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

/// The start of a text on one line.
pub fn preview(text: &str, max: usize) -> String {
    let line = clean(text).split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

/// Breaks a line between words. The lines after the first start with
/// `indent` spaces.
pub fn wrap(line: Line<'static>, width: usize, indent: usize) -> Vec<Line<'static>> {
    let width = width.max(indent + 2);
    if line.width() <= width {
        return vec![line];
    }
    let mut lines = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for span in line.spans {
        for word in split_words(&span.content) {
            let mut word = word;
            if used + word.trim_end().width() > width && used > indent {
                lines.push(Line::from(std::mem::take(&mut row)));
                row.push(Span::raw(" ".repeat(indent)));
                used = indent;
                word = word.trim_start();
            }
            // Longer than a whole line: cut it anywhere.
            while used + word.trim_end().width() > width {
                let end = fitting(word, width - used);
                push(&mut row, &word[..end], span.style);
                lines.push(Line::from(std::mem::take(&mut row)));
                row.push(Span::raw(" ".repeat(indent)));
                used = indent;
                word = &word[end..];
            }
            used += word.width();
            push(&mut row, word, span.style);
        }
    }
    lines.push(Line::from(row));
    lines
}

fn push(row: &mut Vec<Span<'static>>, text: &str, style: Style) {
    match row.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(text),
        _ => row.push(Span::styled(text.to_owned(), style)),
    }
}

/// Words with the spaces after them.
fn split_words(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive(' ')
}

/// How many bytes fit in `width` columns, and at least one character.
fn fitting(text: &str, width: usize) -> usize {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += c.width().unwrap_or(0);
        if used > width && at > 0 {
            return at;
        }
    }
    text.len()
}

/// The part of Markdown that models use most. The rest is shown as it is.
pub fn markdown(text: &str, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut in_code = false;
    for line in clean(text.trim()).lines() {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
        } else if in_code {
            lines.push(Line::styled(format!("  {line}"), theme.group));
        } else if let Some(title) = heading(line) {
            lines.push(Line::styled(title.replace("**", ""), BOLD));
        } else {
            lines.push(Line::from(inline(line, theme)));
        }
    }
    lines
}

fn heading(line: &str) -> Option<&str> {
    let title = line.trim_start_matches('#');
    (title.len() < line.len()).then(|| title.strip_prefix(' '))?
}

fn inline(line: &str, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = line;
    while let Some((at, mark)) = ["**", "`"]
        .into_iter()
        .filter_map(|mark| Some((rest.find(mark)?, mark)))
        .min()
    {
        let inside = &rest[at + mark.len()..];
        let Some(end) = inside.find(mark).filter(|end| *end > 0) else {
            break;
        };
        spans.push(Span::raw(rest[..at].to_owned()));
        let style = if mark == "`" { theme.group } else { BOLD };
        spans.push(Span::styled(inside[..end].to_owned(), style));
        rest = &inside[end + mark.len()..];
    }
    spans.push(Span::raw(rest.to_owned()));
    spans.retain(|span| !span.content.is_empty());
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(lines: &[Line]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn long_lines_break_between_words() {
        let line = Line::from("one two three four");
        assert_eq!(shown(&wrap(line, 9, 2)), ["one two ", "  three ", "  four"]);
        let line = Line::from("- abcdefghij");
        assert_eq!(shown(&wrap(line, 6, 2)), ["- abcd", "  efgh", "  ij"]);
        let line = Line::from("日本語日本語");
        assert_eq!(shown(&wrap(line, 5, 0)), ["日本", "語日", "本語"]);
    }

    #[test]
    fn terminal_codes_are_removed() {
        assert_eq!(clean("a\x1b[31mb\r\n\tc"), "a[31mb\n    c");
    }

    #[test]
    fn markdown_keeps_what_it_does_not_know() {
        let theme = Theme::new(true);
        let text = "# Title\nUse **this** and `that`, not 2 ** 3\n```rust\n# code\n```";
        let lines = markdown(text, &theme);
        assert_eq!(
            shown(&lines),
            ["Title", "Use this and that, not 2 ** 3", "  # code"]
        );
        assert_eq!(lines[1].spans[1].style, BOLD);
    }
}
