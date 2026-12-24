//! Markdown -> ratatui lines for the chat pane.
//!
//! Hand-rolled, line-based renderer covering what agent replies actually use:
//! headings, bullets, numbered lists, blockquotes, tables, inline code,
//! bold/italic, and fenced code blocks (delegated to syntect highlighting via
//! the callback so this module stays independent of the highlighter).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// Render markdown `text`. `fence` renders a fenced code block body
/// (language hint, code), and `width` is the room for tables — the TUI passes its syntect-backed highlighter.
pub fn md_lines(text: &str, width: usize, fence: &dyn Fn(&str, &str) -> Vec<Line<'static>>) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        // Fenced code block: collect until the closing fence.
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            let lang = rest.trim().to_string();
            let mut body = String::new();
            for code_line in lines.by_ref() {
                if code_line.trim_start().starts_with("```") {
                    break;
                }
                body.push_str(code_line);
                body.push('\n');
            }
            let body = body.strip_suffix('\n').unwrap_or(&body);
            if !lang.is_empty() {
                out.push(Line::from(vec![Span::styled(
                    format!("  ╭ {lang}"),
                    Style::new().fg(Color::DarkGray),
                )]));
            }
            for l in fence(&lang, body) {
                out.push(l);
            }
            if !lang.is_empty() {
                out.push(Line::from(vec![Span::styled(
                    "  ╰",
                    Style::new().fg(Color::DarkGray),
                )]));
            }
            continue;
        }
        // Table: consecutive lines starting with '|'.
        if line.trim_start().starts_with('|') {
            let mut rows: Vec<&str> = vec![line];
            while lines.peek().is_some_and(|l| l.trim_start().starts_with('|')) {
                rows.push(lines.next().unwrap());
            }
            table_lines(&rows, width, &mut out);
            continue;
        }
        out.push(block_line(line));
    }
    out
}

/// One non-table, non-fence markdown line.
fn block_line(line: &str) -> Line<'static> {
    let trimmed = line.trim_start();
    // Headings.
    if let Some(h) = trimmed.strip_prefix("### ") {
        return Line::from(inline_spans(h, Style::new().add_modifier(Modifier::BOLD)));
    }
    if let Some(h) = trimmed.strip_prefix("## ") {
        return Line::from(inline_spans(
            h,
            Style::new()
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(h) = trimmed.strip_prefix("# ") {
        return Line::from(inline_spans(
            h,
            Style::new()
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        ));
    }
    // Blockquote.
    if let Some(q) = trimmed.strip_prefix("> ") {
        let mut spans = vec![Span::styled("  ▎", Style::new().fg(Color::DarkGray))];
        spans.extend(inline_spans(q, Style::new().fg(Color::Gray)));
        return Line::from(spans);
    }
    // Bullet list.
    if let Some(item) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        let indent = line.len() - trimmed.len();
        let mut spans = vec![Span::styled(
            format!("{}• ", " ".repeat(2 + indent)),
            Style::new().fg(Color::DarkGray),
        )];
        spans.extend(inline_spans(item, Style::new()));
        return Line::from(spans);
    }
    // Numbered list.
    if let Some(dot) = trimmed.find(". ") {
        if dot > 0 && dot <= 3 && trimmed[..dot].chars().all(|c| c.is_ascii_digit()) {
            let indent = line.len() - trimmed.len();
            let mut spans = vec![Span::styled(
                format!("{}{} ", " ".repeat(2 + indent), &trimmed[..=dot]),
                Style::new().fg(Color::DarkGray),
            )];
            spans.extend(inline_spans(&trimmed[dot + 2..], Style::new()));
            return Line::from(spans);
        }
    }
    Line::from(inline_spans(line, Style::new()))
}

/// One inline run of text with its markdown emphasis.
#[derive(Debug, PartialEq, Eq)]
pub enum Seg {
    Plain(String),
    Bold(String),
    Italic(String),
    Code(String),
}

/// Split inline markdown (`code`, **bold**, *italic*) into segments.
/// Shared by the TUI (ratatui spans) and the desktop app (egui LayoutJob).
pub fn inline_segments(text: &str) -> Vec<Seg> {
    let mut segs = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    let flush = |plain: &mut String, segs: &mut Vec<Seg>| {
        if !plain.is_empty() {
            segs.push(Seg::Plain(std::mem::take(plain)));
        }
    };
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('`') {
            if let Some(end) = r.find('`') {
                flush(&mut plain, &mut segs);
                segs.push(Seg::Code(r[..end].to_string()));
                rest = &r[end + 1..];
                continue;
            }
        }
        if let Some(r) = rest.strip_prefix("**") {
            if let Some(end) = r.find("**") {
                flush(&mut plain, &mut segs);
                segs.push(Seg::Bold(r[..end].to_string()));
                rest = &r[end + 2..];
                continue;
            }
        }
        if let Some(r) = rest.strip_prefix('*') {
            if let Some(end) = r.find('*') {
                if end > 0 {
                    flush(&mut plain, &mut segs);
                    segs.push(Seg::Italic(r[..end].to_string()));
                    rest = &r[end + 1..];
                    continue;
                }
            }
        }
        let mut chars = rest.chars();
        plain.push(chars.next().unwrap());
        rest = chars.as_str();
    }
    flush(&mut plain, &mut segs);
    segs
}

/// Inline segments rendered as ratatui spans with `base` block styling.
fn inline_spans(text: &str, base: Style) -> Vec<Span<'static>> {
    inline_segments(text)
        .into_iter()
        .map(|seg| match seg {
            Seg::Plain(t) => Span::styled(t, base),
            Seg::Bold(t) => Span::styled(t, base.add_modifier(Modifier::BOLD)),
            Seg::Italic(t) => Span::styled(t, base.add_modifier(Modifier::ITALIC)),
            Seg::Code(t) => Span::styled(t, base.fg(Color::Cyan)),
        })
        .collect()
}

/// Render a `|`-table block: aligned columns, bold header, rule under it.
/// Cells wrap inside their column when the table is wider than `width`.
fn table_lines(rows: &[&str], width: usize, out: &mut Vec<Line<'static>>) {
    let is_rule = |cells: &[&str]| {
        cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':')))
    };
    let mut parsed: Vec<Option<Vec<Line<'static>>>> = Vec::new();
    for row in rows {
        let row = row.trim();
        let row = row.strip_prefix('|').unwrap_or(row);
        let row = row.strip_suffix('|').unwrap_or(row);
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        if is_rule(&cells) {
            parsed.push(None);
            continue;
        }
        let style = if parsed.iter().any(Option::is_none) {
            Style::new()
        } else {
            Style::new().add_modifier(Modifier::BOLD)
        };
        let cells = cells.iter().map(|c| Line::from(inline_spans(c, style)));
        parsed.push(Some(cells.collect()));
    }
    let columns = parsed.iter().flatten().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0usize; columns];
    for cells in parsed.iter().flatten() {
        for (column, cell) in cells.iter().enumerate() {
            widths[column] = widths[column].max(cell.width());
        }
    }
    // Two of indent, and three for each separator.
    let room = width.saturating_sub(2 + 3 * columns.saturating_sub(1));
    while widths.iter().sum::<usize>() > room {
        match widths.iter_mut().max() {
            Some(widest) if *widest > 6 => *widest -= 1,
            _ => break,
        }
    }
    let line_style = Style::new().fg(Color::DarkGray);
    for cells in parsed {
        let Some(cells) = cells else {
            let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            out.push(Line::styled(format!("  {}", rule.join("─┼─")), line_style));
            continue;
        };
        let cells: Vec<Vec<Line>> = cells
            .into_iter()
            .zip(&widths)
            .map(|(cell, width)| wrap(cell, *width, 0))
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(1);
        for row in 0..height {
            let mut spans = vec![Span::raw("  ")];
            for (column, width) in widths.iter().enumerate() {
                let cell = cells.get(column).and_then(|cell| cell.get(row)).cloned();
                let cell = cell.unwrap_or_default();
                let pad = width.saturating_sub(cell.width());
                spans.extend(cell.spans);
                if column + 1 < columns {
                    spans.push(Span::raw(" ".repeat(pad)));
                    spans.push(Span::styled(" │ ", line_style));
                }
            }
            out.push(Line::from(spans));
        }
    }
}

/// Break a line at spaces to fit `width`, indenting the rows after the first.
pub fn wrap(line: Line<'static>, width: usize, indent: usize) -> Vec<Line<'static>> {
    if line.width() <= width {
        return vec![line];
    }
    let base = line.style;
    let cells: Vec<(char, Style)> = line
        .spans
        .iter()
        .flat_map(|span| span.content.chars().map(|c| (c, span.style)))
        .collect();
    let mut rows = Vec::new();
    let mut start = 0;
    while start < cells.len() {
        let indent = if rows.is_empty() { 0 } else { indent };
        let room = width.saturating_sub(indent).max(4);
        let mut end = start;
        let mut used = 0;
        let mut space = None;
        while end < cells.len() {
            used += cells[end].0.width().unwrap_or(0);
            if used > room {
                break;
            }
            if cells[end].0 == ' ' {
                space = Some(end);
            }
            end += 1;
        }
        let (cut, next) = if end == cells.len() {
            (end, end)
        } else if cells[end].0 == ' ' {
            (end, end + 1)
        } else {
            match space.filter(|space| cells[start..*space].iter().any(|(c, _)| *c != ' ')) {
                Some(space) => (space, space + 1),
                None => (end, end),
            }
        };
        let mut spans: Vec<Span<'static>> = vec![Span::raw(" ".repeat(indent))];
        for (c, style) in &cells[start..cut] {
            match spans.last_mut() {
                Some(last) if last.style == *style => last.content.to_mut().push(*c),
                _ => spans.push(Span::styled(c.to_string(), *style)),
            }
        }
        rows.push(Line::from(spans).style(base));
        start = next;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain_fence(_lang: &str, code: &str) -> Vec<Line<'static>> {
        code.split('\n').map(|l| Line::raw(l.to_string())).collect()
    }

    fn text_of(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn renders_headings_with_emphasis() {
        let out = md_lines("## Section", 80, &plain_fence);
        assert_eq!(text_of(&out[0]), "Section");
        assert!(out[0].spans[0].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn renders_bullets_and_numbers() {
        let out = md_lines("- one\n2. two", 80, &plain_fence);
        assert_eq!(text_of(&out[0]), "  • one");
        assert_eq!(text_of(&out[1]), "  2. two");
    }

    #[test]
    fn renders_inline_code_and_bold() {
        let out = md_lines("use `cargo` and **force**", 80, &plain_fence);
        let spans = &out[0].spans;
        assert_eq!(spans[1].content.as_ref(), "cargo");
        assert_eq!(spans[1].style.fg, Some(Color::Cyan));
        assert_eq!(spans[3].content.as_ref(), "force");
        assert!(spans[3].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn renders_aligned_table_with_header_rule() {
        let out = md_lines("| name | n |\n|---|---|\n| ab | 1 |", 80, &plain_fence);
        assert_eq!(text_of(&out[0]), "  name │ n");
        assert!(text_of(&out[1]).contains("─┼─"));
        assert_eq!(text_of(&out[2]), "  ab   │ 1");
        assert!(out[0].spans[1].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn a_wide_table_wraps_inside_its_columns() {
        let table = "| `a` | text |\n|---|---|\n| b | một hai ba bốn năm |";
        let rows: Vec<String> = md_lines(table, 16, &plain_fence).iter().map(text_of).collect();
        assert_eq!(rows[0], "  a │ text");
        assert_eq!(rows[2..], ["  b │ một hai ba", "    │ bốn năm"]);
    }

    #[test]
    fn renders_fence_through_callback_with_frame() {
        let out = md_lines("```rust\nfn x() {}\n```", 80, &plain_fence);
        assert_eq!(text_of(&out[0]), "  ╭ rust");
        assert_eq!(text_of(&out[1]), "fn x() {}");
        assert_eq!(text_of(&out[2]), "  ╰");
    }

    #[test]
    fn renders_blockquote_with_bar() {
        let out = md_lines("> note", 80, &plain_fence);
        assert_eq!(text_of(&out[0]), "  ▎note");
    }
}
