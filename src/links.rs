//! Web links in transcript rows: where they are drawn and what they open.
//! Found in the rows about to be drawn, so every kind of cell gets them and
//! no layout or cache changes.
use crate::{
    mouse::{self, Target},
    select, theme,
    wrap::RowCopy,
};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Rows read past each end of the page, for a link that wraps across it.
pub const MARGIN: usize = 16;

/// One grapheme of a logical line and where it is drawn, if it is.
struct Glyph<'a> {
    text: &'a str,
    /// Row, column and width.
    at: Option<(usize, usize, usize)>,
}

/// A link's cells, as row and column runs, and its address.
#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub runs: Vec<(usize, std::ops::Range<usize>)>,
    pub url: String,
}

/// Finds the links in `rows`. `label` says whether a cell is drawn as the
/// text of a Markdown link, which stands before its ` (address)`.
pub fn find(rows: &[RowCopy], label: impl Fn(usize, usize) -> bool) -> Vec<Link> {
    let mut links = Vec::new();
    let mut line = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if row.selectable {
            let mut col = row.start;
            for text in row.text.graphemes(true) {
                let width = text.width();
                line.push(Glyph {
                    text,
                    at: Some((index, col, width)),
                });
                col += width;
            }
            if row.soft && index + 1 < rows.len() {
                line.extend(
                    row.join
                        .graphemes(true)
                        .map(|text| Glyph { text, at: None }),
                );
                continue;
            }
        }
        scan(&line, &label, &mut links);
        line.clear();
    }
    links
}

fn scan(line: &[Glyph], label: &impl Fn(usize, usize) -> bool, links: &mut Vec<Link>) {
    let starts = |at: usize, prefix: &str| {
        line.len() - at > prefix.len()
            && prefix
                .chars()
                .zip(&line[at..])
                .all(|(want, glyph)| glyph.text.chars().eq(want.to_lowercase()))
    };
    let mut at = 0;
    while at < line.len() {
        let scheme = ["https://", "http://"]
            .into_iter()
            .find(|scheme| line[at].text == "h" && starts(at, scheme));
        let inside_word = at > 0 && line[at - 1].text.starts_with(char::is_alphanumeric);
        let Some(scheme) = scheme.filter(|_| !inside_word) else {
            at += 1;
            continue;
        };
        let mut end = at;
        while end < line.len() && in_url(line[end].text) {
            end += 1;
        }
        end = trim(line, at, end);
        let host = at + scheme.len();
        if end <= host
            || !line[host]
                .text
                .starts_with(|ch: char| ch.is_alphanumeric() || ch == '[')
        {
            at = host;
            continue;
        }
        let url = line[at..end].iter().map(|glyph| glyph.text).collect();
        let first = label_start(line, at, label);
        links.push(Link {
            // The label is a run of its own; ` (` between them is not.
            runs: runs(&line[first.clone()])
                .into_iter()
                .chain(runs(&line[at..end]))
                .collect(),
            url,
        });
        at = end;
    }
}

fn in_url(text: &str) -> bool {
    !text.chars().any(|ch| {
        ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '<' | '>' | '"' | '`' | '{' | '}' | '|' | '\\' | '^')
    })
}

/// Drops the sentence's punctuation, and a closing bracket the link itself
/// does not open.
fn trim(line: &[Glyph], start: usize, mut end: usize) -> usize {
    while end > start {
        let last = line[end - 1].text;
        let count = |want: &str| {
            line[start..end]
                .iter()
                .filter(|glyph| glyph.text == want)
                .count()
        };
        let drop = match last {
            "." | "," | ";" | ":" | "!" | "?" | "'" | "*" | "_" | "…" => true,
            ")" => count(")") > count("("),
            "]" => count("]") > count("["),
            _ => false,
        };
        if !drop {
            break;
        }
        end -= 1;
    }
    end
}

/// The glyphs of the label written before ` (address`, or none.
fn label_start(
    line: &[Glyph],
    url: usize,
    label: &impl Fn(usize, usize) -> bool,
) -> std::ops::Range<usize> {
    let Some(end) = url
        .checked_sub(2)
        .filter(|end| line[*end].text == " " && line[url - 1].text == "(")
    else {
        return url..url;
    };
    let mut start = end;
    while start > 0
        && line[start - 1]
            .at
            .is_none_or(|(row, col, _)| label(row, col))
    {
        start -= 1;
    }
    start..end
}

fn runs(glyphs: &[Glyph]) -> Vec<(usize, std::ops::Range<usize>)> {
    let mut runs: Vec<(usize, std::ops::Range<usize>)> = Vec::new();
    for (row, col, width) in glyphs.iter().filter_map(|glyph| glyph.at) {
        match runs.last_mut() {
            Some((last, cols)) if *last == row && cols.end == col => cols.end += width,
            _ => runs.push((row, col..col + width)),
        }
    }
    runs
}

pub fn style() -> Style {
    let t = theme::get();
    t.fg(t.link).add_modifier(Modifier::UNDERLINED)
}

/// Colors the links on the page and makes them clickable. `rows` holds the
/// page's copy rows with `before` more above it (and any below).
pub fn mark(page: &mut [Line<'static>], rows: &[RowCopy], before: usize, area: Rect) {
    // Most pages have no link; a wrap may split the separator itself.
    let separator = |row: &RowCopy| {
        row.text.contains("://")
            || (row.soft && (row.text.ends_with(':') || row.text.ends_with(":/")))
    };
    if !rows.iter().any(separator) {
        return;
    }
    let link = style();
    let links = find(rows, |row, col| {
        row.checked_sub(before)
            .and_then(|row| page.get(row))
            .is_some_and(|line| {
                let mut column = 0;
                line.spans
                    .iter()
                    .find(|span| {
                        column += span.width();
                        col < column
                    })
                    .is_some_and(|span| {
                        span.style.fg == link.fg
                            && span.style.add_modifier.contains(Modifier::UNDERLINED)
                    })
            })
    });
    for found in links {
        for (row, cols) in found.runs {
            let Some(row) = row.checked_sub(before).filter(|row| *row < page.len()) else {
                continue;
            };
            select::highlight(
                &mut page[row],
                &rows[before + row],
                cols.start,
                cols.end,
                link,
            );
            let area = Rect::new(
                area.x + cols.start as u16,
                area.y + row as u16,
                (cols.end - cols.start) as u16,
                1,
            )
            .intersection(area);
            mouse::target(area, Target::Link(found.url.clone()));
        }
    }
}

#[cfg(test)]
mod tests;
