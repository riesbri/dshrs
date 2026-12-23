use crate::{
    highlight, theme,
    wrap::{RowCopy, WrappedRow, spans_width, wrap_rows},
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

/// Renders Markdown into wrapped terminal rows. The first emitted row starts
/// with `gutter_first`, every other row with `gutter_rest`.
#[cfg(test)]
pub fn render(
    source: &str,
    width: usize,
    gutter_first: &[Span<'static>],
    gutter_rest: &[Span<'static>],
) -> Vec<Line<'static>> {
    render_with_copy(source, width, gutter_first, gutter_rest).0
}

/// Renders Markdown and the copy metadata derived from the same wrapping.
pub fn render_with_copy(
    source: &str,
    width: usize,
    gutter_first: &[Span<'static>],
    gutter_rest: &[Span<'static>],
) -> (Vec<Line<'static>>, Vec<RowCopy>) {
    render_with_highlight(source, width, gutter_first, gutter_rest, None)
}

/// Renders Markdown with one literal source byte range highlighted (the
/// active transcript find match). The highlight changes span styles only, so
/// copy metadata and row layout match `render_with_copy`.
pub fn render_with_highlight(
    source: &str,
    width: usize,
    gutter_first: &[Span<'static>],
    gutter_rest: &[Span<'static>],
    highlight: Option<Range<usize>>,
) -> (Vec<Line<'static>>, Vec<RowCopy>) {
    let (mut lines, mut copy) = (Vec::new(), Vec::new());
    render_into(
        source,
        width,
        (gutter_first, gutter_rest),
        None,
        (&mut lines, &mut copy),
        None,
        highlight,
    );
    (lines, copy)
}

/// Renderer state that crosses a resume point.
///
/// A `Gap` continuation starts at a normal top-level block. A `Fence`
/// continuation is inside a top-level fenced code block whose completed lines
/// have already been rendered; `opener` is the exact opening line and `lang`
/// is the language passed to the line highlighter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum After {
    Gap { gap: bool },
    Fence(Fence),
}

/// Fences below this many source bytes are cheaper to render whole than to
/// maintain a checkpoint. Structured Markdown often contains many tiny fences.
const FENCE_CHECKPOINT_MIN: usize = 256;

/// State needed to continue a top-level fenced code block and, if it closes,
/// to rebuild only that block instead of the whole live reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fence {
    pub opener: String,
    pub lang: String,
}

/// A place where a streamed document can be continued exactly: a block
/// starts at `offset`, every earlier row is already emitted as `rows` rows,
/// and nothing later in the document can change those rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resume {
    pub offset: usize,
    pub rows: usize,
    pub after: After,
}

/// The result of rendering one streamed segment.
pub struct Continued {
    /// The last resume point in the segment, if any.
    pub resume: Option<Resume>,
    /// The segment defines link references, which can change how text
    /// anywhere in the document renders. Its rows are only exact when the
    /// segment is the whole document.
    pub definitions: bool,
    /// A fenced continuation reached its closing fence (or an unsupported
    /// form): discard the incremental rows and render the whole document once.
    pub restart: bool,
}

/// Renders `source` as the continuation of rows already emitted for the
/// same document, appending to `lines` and `copy`.
///
/// `after` is `None` for the start of a document, which renders exactly as
/// `render_with_copy`; otherwise it is the `after` of the resume point that
/// `source` starts at. Rows appended this way equal the rows a full render
/// of the whole document would produce from that point, provided no segment
/// defined link references.
pub fn render_continued(
    source: &str,
    width: usize,
    gutter_first: &[Span<'static>],
    gutter_rest: &[Span<'static>],
    after: Option<After>,
    lines: &mut Vec<Line<'static>>,
    copy: &mut Vec<RowCopy>,
) -> Continued {
    let Some(after) = after else {
        let mut resume = None;
        let definitions = render_into(
            source,
            width,
            (gutter_first, gutter_rest),
            None,
            (lines, copy),
            Some(&mut resume),
            None,
        );
        return Continued {
            resume,
            definitions,
            restart: false,
        };
    };
    match after {
        After::Gap { gap } => {
            let mut resume = None;
            let definitions = render_into(
                source,
                width,
                (gutter_first, gutter_rest),
                Some(gap),
                (lines, copy),
                Some(&mut resume),
                None,
            );
            Continued {
                resume,
                definitions,
                restart: false,
            }
        }
        After::Fence(fence) => render_fence_tail(source, width, gutter_rest, &fence, lines, copy),
    }
}

/// Renders into the given rows; returns whether `source` defines link
/// references. With `resume`, records the last resume point.
fn render_into(
    source: &str,
    width: usize,
    (gutter_first, gutter_rest): (&[Span<'static>], &[Span<'static>]),
    after_gap: Option<bool>,
    (lines, copy): (&mut Vec<Line<'static>>, &mut Vec<RowCopy>),
    mut resume: Option<&mut Option<Resume>>,
    highlight: Option<Range<usize>>,
) -> bool {
    let base = lines.len();
    let mut renderer = Renderer {
        width,
        gutter_first: gutter_first.to_vec(),
        gutter_rest: gutter_rest.to_vec(),
        lines: std::mem::take(lines),
        copy: std::mem::take(copy),
        base,
        continued: after_gap.is_some(),
        spans: Vec::new(),
        styles: vec![Style::default()],
        lists: Vec::new(),
        quotes: 0,
        bullet: None,
        gap: after_gap.unwrap_or(false),
        link: None,
        code: None,
        code_started: false,
        code_rows: 0,
        code_has_content: false,
        lang: String::new(),
        table: None,
        highlight,
        code_hl: Vec::new(),
        link_span: None,
        link_text: String::new(),
    };
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(source, options);
    let definitions = parser.reference_definitions().iter().next().is_some();
    let mut depth = 0usize;
    // Exact opening line and language of the top-level fence being scanned.
    // Opening line, language, code-buffer source offset and fence start.
    let mut fence: Option<(String, String, Option<usize>, usize)> = None;
    // Latest safe resume inside that fence: checkpoint and its exact opener.
    let mut fence_candidate: Option<Resume> = None;
    let mut code_ended = false;
    let mut closed_after_code = false;
    let mut saw_cr = false;
    for (event, range) in parser.into_offset_iter() {
        if code_ended {
            // Anything after a code block means it really closed. A synthetic
            // EOF close has no following event.
            closed_after_code = true;
        }
        let is_text = matches!(&event, Event::Text(_));
        let has_newline = matches!(&event, Event::Text(text) if text.contains('\n'));
        let is_code_end = matches!(&event, Event::End(TagEnd::CodeBlock));
        // Parser text can normalize CRLF, so inspect the original source slice.
        let text_cr = is_text && source.get(range.clone()).is_some_and(|s| s.contains('\r'));
        match &event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_)))
                if depth == 0
                    && renderer.quotes == 0
                    && renderer.lists.is_empty()
                    && renderer.table.is_none() =>
            {
                if let Some(opener) = opening_line(source, range.start) {
                    fence = Some((opener, String::new(), None, range.start));
                    fence_candidate = None;
                    code_ended = false;
                    closed_after_code = false;
                    saw_cr = false;
                }
            }
            Event::Start(_) => {
                if depth == 0
                    && let Some(resume) = resume.as_deref_mut()
                    && renderer.settled()
                    && resumable(source, range.start)
                {
                    *resume = Some(Resume {
                        offset: range.start,
                        rows: renderer.lines.len() - base,
                        after: After::Gap { gap: renderer.gap },
                    });
                    // A later normal resume wins over an earlier fence one.
                    fence_candidate = None;
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        renderer.event(event, range.clone(), source);
        if let Some((_, lang, _, _)) = &mut fence
            && lang.is_empty()
        {
            // `start` selects the same first comma-separated token that the
            // full renderer passes to the highlighter.
            *lang = renderer.lang.clone();
        }
        if let Some((opener, lang, code_offset, start)) = &mut fence {
            if !is_text && !is_code_end && code_offset.is_some() {
                // Fenced code content is Text events; anything else is not
                // worth trying to map back to source offsets.
                saw_cr = true;
                fence_candidate = None;
            }
            if text_cr {
                saw_cr = true;
                fence_candidate = None;
            }
            if is_text {
                if code_offset.is_none() {
                    *code_offset = Some(range.start);
                }
                // A no-newline chunk cannot complete a code line. Skip the
                // full-buffer scan; a single very long line otherwise pays it
                // on every delta.
                let (consumed, rows) = if has_newline {
                    renderer.flush_code(false)
                } else {
                    (0, 0)
                };
                if consumed > 0 {
                    let offset = code_offset.unwrap() + consumed;
                    *code_offset = Some(offset);
                    if rows > 0
                        && renderer.code_has_content
                        && !saw_cr
                        && offset.saturating_sub(*start) >= FENCE_CHECKPOINT_MIN
                    {
                        fence_candidate = Some(Resume {
                            offset,
                            rows: renderer.lines.len() - base,
                            after: After::Fence(Fence {
                                opener: opener.clone(),
                                lang: lang.clone(),
                            }),
                        });
                    }
                }
            }
        }
        if is_code_end {
            fence = None;
            code_ended = true;
            closed_after_code = false;
        }
    }
    if let Some(candidate) = fence_candidate {
        let After::Fence(fence) = &candidate.after else {
            unreachable!()
        };
        let closed = closed_after_code || closes_at_end(source, &fence.opener);
        // A closed block's checkpoint is stale. An open one is later than any
        // normal resume recorded before the fence.
        if !closed && let Some(slot) = resume {
            *slot = Some(candidate);
        }
    }
    renderer.flush();
    if !renderer.emitted() {
        let line = Line::from(renderer.gutter_first.clone());
        renderer.lines.push(line);
        renderer
            .copy
            .push(RowCopy::text("", spans_width(&renderer.gutter_first)));
    }
    *lines = renderer.lines;
    *copy = renderer.copy;
    definitions
}

/// Continues a top-level fenced code block without reparsing its stable lines.
///
/// `source` starts at a line boundary after the last committed code line. A
/// synthetic copy of the original opening line makes pulldown-cmark apply the
/// real closing-fence rules. A real or synthetic EOF close is distinguished by
/// the parser plus `closes_at_end`; any unsupported form returns `restart` so
/// the caller can rebuild the whole live reply.
fn render_fence_tail(
    source: &str,
    width: usize,
    gutter_rest: &[Span<'static>],
    fence: &Fence,
    lines: &mut Vec<Line<'static>>,
    copy: &mut Vec<RowCopy>,
) -> Continued {
    let restart = || Continued {
        resume: None,
        definitions: false,
        restart: true,
    };
    if source.is_empty() {
        return Continued {
            resume: None,
            definitions: false,
            restart: false,
        };
    }
    if source.contains('\r') {
        return restart();
    }
    let mut synthetic = String::with_capacity(fence.opener.len() + source.len() + 1);
    synthetic.push_str(&fence.opener);
    synthetic.push('\n');
    synthetic.push_str(source);
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let prefix = fence.opener.len() + 1;
    let parser = Parser::new_ext(&synthetic, options);
    if parser.reference_definitions().iter().next().is_some() {
        // Definitions between the close and the first visible block can change
        // rows anywhere. Detect them before slicing or advancing the checkpoint.
        return Continued {
            resume: None,
            definitions: true,
            restart: false,
        };
    }
    let mut code_text = String::new();
    let mut in_code = false;
    let mut ended = false;
    let mut close_end = None;
    let mut followed = false;
    for (event, range) in parser.into_offset_iter() {
        if ended {
            followed = true;
            break;
        }
        match event {
            Event::Start(Tag::CodeBlock(_)) if !in_code => in_code = true,
            Event::Text(text) if in_code => code_text.push_str(&text),
            Event::End(TagEnd::CodeBlock) if in_code => {
                in_code = false;
                ended = true;
                close_end = Some(range.end.saturating_sub(prefix));
            }
            _ if in_code => return restart(),
            _ => {}
        }
    }
    if !ended {
        return restart();
    }
    if !followed && closes_at_end(source, &fence.opener) {
        // A closing line at EOF is not permanent: appending text on the same
        // line can turn it back into code. Only advance past it when a newline
        // or a following block makes the close definitive.
        let close_end = close_end.unwrap_or(source.len());
        if close_end >= source.len() {
            return restart();
        }
    }
    if !followed && !closes_at_end(source, &fence.opener) {
        // The fence is still open at EOF: render only its stable prefix.
        if !source.starts_with(&code_text) {
            return restart();
        }
        let (render_end, stable_end) = code_tail_bounds(&code_text, &fence.opener);
        let mut stable_rows = 0;
        if stable_end > 0 {
            stable_rows = append_tail_lines(
                &code_text[..stable_end],
                width,
                gutter_rest,
                &fence.lang,
                lines,
                copy,
            );
        }
        if render_end > stable_end {
            append_tail_lines(
                &code_text[stable_end..render_end],
                width,
                gutter_rest,
                &fence.lang,
                lines,
                copy,
            );
        }
        let resume = (stable_end > 0).then(|| Resume {
            offset: stable_end,
            rows: stable_rows,
            after: After::Fence(Fence {
                opener: fence.opener.clone(),
                lang: fence.lang.clone(),
            }),
        });
        return Continued {
            resume,
            definitions: false,
            restart: false,
        };
    }
    // The fence closed. Emit its remaining complete code rows and continue
    // from the start of the line after the closing fence. Slicing at the next
    // visible parser event would discard indentation or an incomplete line
    // between the close and that event.
    let close_end = close_end.unwrap_or(source.len());
    if source.as_bytes().get(close_end) != Some(&b'\n') {
        return restart();
    }
    let after = close_end + 1;
    if !followed
        && source
            .get(after..)
            .is_some_and(|rest| !rest.trim().is_empty())
    {
        // Eventless text after a close can be a link reference definition,
        // which can change rows anywhere: use the whole-document fallback.
        return Continued {
            resume: None,
            definitions: true,
            restart: false,
        };
    }
    let final_code = code_text.trim_end_matches('\n');
    let code_rows = if final_code.is_empty() {
        0
    } else {
        append_tail_lines(final_code, width, gutter_rest, &fence.lang, lines, copy)
    };
    if after >= source.len() {
        return Continued {
            resume: Some(Resume {
                offset: source.len(),
                rows: code_rows,
                after: After::Gap { gap: true },
            }),
            definitions: false,
            restart: false,
        };
    }
    let tail = render_continued(
        &source[after..],
        width,
        gutter_rest,
        gutter_rest,
        Some(After::Gap { gap: true }),
        lines,
        copy,
    );
    if tail.definitions {
        return Continued {
            resume: None,
            definitions: true,
            restart: false,
        };
    }
    if tail.restart {
        return restart();
    }
    if let Some(resume) = tail.resume {
        let after_state = resume.after;
        return Continued {
            resume: Some(Resume {
                offset: after + resume.offset,
                rows: code_rows + resume.rows,
                after: after_state,
            }),
            definitions: false,
            restart: false,
        };
    }
    Continued {
        resume: Some(Resume {
            offset: after,
            rows: code_rows,
            after: After::Gap { gap: true },
        }),
        definitions: false,
        restart: false,
    }
}

/// Splits the new fenced tail into rows that are already stable and rows that
/// can still change. Complete lines after the last nonempty line are trailing
/// blank lines that the whole renderer trims until nonempty content follows.
fn code_tail_bounds(tail: &str, opener: &str) -> (usize, usize) {
    if tail.is_empty() {
        return (0, 0);
    }
    let Some(last_nl) = tail.rfind('\n') else {
        return (tail.len(), 0);
    };
    let partial = &tail[last_nl + 1..];
    if !partial.is_empty() && !partial_may_close(partial, opener) {
        // The partial line cannot become a closing fence, so complete lines
        // before it (including blank ones) are visible and stable.
        return (tail.len(), last_nl + 1);
    }
    let complete = &tail[..last_nl + 1];
    let mut end = complete.len();
    while end > 0 && complete[..end].ends_with("\n\n") {
        end -= 1;
    }
    let stable_end = if complete[..end].trim_end_matches('\n').is_empty() {
        0
    } else {
        end
    };
    if partial.is_empty() {
        // A trailing blank line with no following content is invisible.
        return (stable_end, stable_end);
    }
    // Keep trailing blanks visible for this frame, but do not commit them while
    // the following partial line could still turn into a closing fence.
    (tail.len(), stable_end)
}

/// True when appending more marker characters (possibly after up to three
/// spaces) could turn `partial` into a closing fence for `opener`.
fn partial_may_close(partial: &str, opener: &str) -> bool {
    let Some((marker, _)) = fence_marker(opener) else {
        return false;
    };
    let trimmed = partial.trim_start_matches(' ');
    if partial.len() - trimmed.len() > 3 {
        return false;
    }
    if trimmed.is_empty() {
        return true;
    }
    trimmed.chars().all(|c| c == marker)
}

/// Appends code rows for text ending at a line boundary or a partial line.
/// Highlights and wraps one code line with the shared code gutter.
fn code_line_rows(
    line: &str,
    width: usize,
    lang: &str,
    lead: &[Span<'static>],
    rest: &[Span<'static>],
    highlight: Option<Range<usize>>,
) -> Vec<WrappedRow> {
    let t = theme::get();
    let mut lead = lead.to_vec();
    lead.push(Span::styled("│ ", t.chrome()));
    let (expanded, range) = highlight::expand_tabs(line, highlight);
    let spans = crate::syntax::highlight(&expanded, lang);
    let spans = match range {
        Some(range) => highlight::spans(spans, range),
        None => spans,
    };
    wrap_rows(&spans, width, &lead, rest)
}

fn append_tail_lines(
    text: &str,
    width: usize,
    gutter_rest: &[Span<'static>],
    lang: &str,
    lines: &mut Vec<Line<'static>>,
    copy: &mut Vec<RowCopy>,
) -> usize {
    if text.is_empty() {
        return 0;
    }
    let text = text.strip_suffix('\n').unwrap_or(text);
    let mut rows = 0;
    // `text` was nonempty, so an empty result is one blank code line.
    for line in text.split('\n') {
        let wrapped = code_line_rows(line, width, lang, gutter_rest, gutter_rest, None);
        rows += wrapped.len();
        for row in wrapped {
            lines.push(row.line);
            copy.push(row.copy);
        }
    }
    rows
}

/// Returns the opening fence marker character and length, if `line` starts a
/// fenced code block. Used only to validate a possible close at EOF.
fn fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == marker).count();
    (count >= 3).then_some((marker, count))
}

/// True when the final nonempty source line is a valid closing fence for
/// `opener`. A fence ending at EOF otherwise looks identical to one synthesized
/// at EOF, and a resume inside a closed fence would be incorrect.
fn closes_at_end(source: &str, opener: &str) -> bool {
    let Some((marker, opening)) = fence_marker(opener) else {
        return false;
    };
    let Some(line) = source.lines().rev().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let count = trimmed.chars().take_while(|&c| c == marker).count();
    count >= opening && trimmed[count..].trim().is_empty()
}

/// The exact opening line at `start`, if it is a complete fenced opener.
fn opening_line(source: &str, start: usize) -> Option<String> {
    if start > 0 && !source[..start].ends_with('\n') {
        return None;
    }
    let line = source.get(start..)?.split_once('\n')?.0;
    if line.ends_with('\r') {
        return None;
    }
    // Only an unindented opener keeps parser code text byte-identical to the
    // source, which is what the resume offsets require. Indented/nested
    // fences use the whole-document fallback.
    if !line.starts_with('`') && !line.starts_with('~') {
        return None;
    }
    fence_marker(line)?;
    Some(line.to_owned())
}

/// A top-level block at `offset` follows a blank line and its first line is
/// complete, so no text still to arrive can reopen or extend what precedes it.
fn resumable(source: &str, offset: usize) -> bool {
    let Some(before) = source[..offset].strip_suffix('\n') else {
        return false;
    };
    let previous = &before[before.rfind('\n').map_or(0, |index| index + 1)..];
    previous.trim().is_empty() && source[offset..].contains('\n')
}

#[derive(Default)]
struct TableCell {
    text: String,
    /// Highlight byte ranges local to `text`, preserved through table
    /// alignment padding and trimming.
    highlights: Vec<Range<usize>>,
}

struct Table {
    alignments: Vec<Alignment>,
    rows: Vec<Vec<TableCell>>,
    cell: TableCell,
}

struct Renderer {
    width: usize,
    gutter_first: Vec<Span<'static>>,
    gutter_rest: Vec<Span<'static>>,
    lines: Vec<Line<'static>>,
    copy: Vec<RowCopy>,
    /// Rows in `lines` that belong to the caller, not to this source.
    base: usize,
    /// The source continues a document whose earlier rows were emitted.
    continued: bool,
    spans: Vec<Span<'static>>,
    styles: Vec<Style>,
    /// Next ordinal for ordered lists, `None` for bullets.
    lists: Vec<Option<u64>>,
    quotes: usize,
    bullet: Option<String>,
    gap: bool,
    link: Option<String>,
    code: Option<String>,
    /// The current code block's first row has been opened.
    code_started: bool,
    /// Rows emitted for the current code block, for the empty-block row.
    code_rows: usize,
    /// A nonempty code line has been emitted for this block.
    code_has_content: bool,
    /// Fence language of the open code block, for highlighting.
    lang: String,
    table: Option<Table>,
    /// Active find match in source byte coordinates.
    highlight: Option<Range<usize>>,
    /// Highlight ranges inside the buffered open code block.
    code_hl: Vec<Range<usize>>,
    /// Source span of the currently open link/image (for destination
    /// highlighting) and its rendered text (so highlighting never changes
    /// whether the destination is appended).
    link_span: Option<Range<usize>>,
    link_text: String,
}

impl Renderer {
    /// Rows of this document were emitted before the current position.
    fn emitted(&self) -> bool {
        self.continued || self.lines.len() > self.base
    }

    /// No block is open and nothing is waiting to be emitted: the renderer
    /// carries only `gap` into the next block.
    fn settled(&self) -> bool {
        self.emitted()
            && self.spans.is_empty()
            && self.styles.len() == 1
            && self.lists.is_empty()
            && self.quotes == 0
            && self.bullet.is_none()
            && self.link.is_none()
            && self.code.is_none()
            && self.table.is_none()
    }

    fn style(&self) -> Style {
        *self.styles.last().unwrap_or(&Style::default())
    }

    fn push_style(&mut self, patch: Style) {
        self.styles.push(self.style().patch(patch));
    }

    fn text(&mut self, text: &str, style: Style) {
        self.text_highlighted(text, style, None);
    }

    fn text_highlighted(&mut self, text: &str, style: Style, local: Option<Range<usize>>) {
        if self.link.is_some() {
            self.link_text.push_str(text);
        }
        if let Some(table) = &mut self.table {
            if let Some(range) = local.and_then(|range| highlight::clamp(text, range)) {
                let base = table.cell.text.len();
                table
                    .cell
                    .highlights
                    .push(base + range.start..base + range.end);
            }
            table.cell.text.push_str(text);
            return;
        }
        if self.code.is_some() {
            let base = self.code.as_ref().map_or(0, String::len);
            if let Some(range) = local.and_then(|range| highlight::clamp(text, range)) {
                self.code_hl.push(base + range.start..base + range.end);
            }
            if let Some(code) = &mut self.code {
                code.push_str(text);
            }
            return;
        }
        highlight::push(&mut self.spans, text, style, local);
    }

    /// Maps a source event's byte range onto `text`, returning the local
    /// subrange intersecting the active highlight.
    fn local_highlight(
        &self,
        text: &str,
        source: &str,
        range: &Range<usize>,
    ) -> Option<Range<usize>> {
        let highlight = self.highlight.as_ref()?;
        if range.end <= highlight.start || range.start >= highlight.end {
            return None;
        }
        let slice = source.get(range.clone())?;
        let offset = if slice == text { 0 } else { slice.find(text)? };
        let text_start = range.start + offset;
        let text_end = text_start + text.len();
        let start = highlight.start.max(text_start).min(text_end);
        let end = highlight.end.min(text_end).max(start);
        if start >= end {
            return None;
        }
        highlight::clamp(text, start - text_start..end - text_start)
    }

    /// Prefix for rows of the current block: gutter, quote bars, list indent.
    fn prefix(&self, first: bool) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
        let t = theme::get();
        let gutter = if !self.emitted() {
            &self.gutter_first
        } else {
            &self.gutter_rest
        };
        let mut lead = gutter.clone();
        let mut rest = self.gutter_rest.clone();
        for _ in 0..self.quotes {
            lead.push(Span::styled("▎ ", t.chrome()));
            rest.push(Span::styled("▎ ", t.chrome()));
        }
        let depth = self.lists.len().saturating_sub(1) * 2;
        if depth > 0 {
            lead.push(Span::raw(" ".repeat(depth)));
            rest.push(Span::raw(" ".repeat(depth)));
        }
        if !self.lists.is_empty() {
            let marker = if first { self.bullet.clone() } else { None };
            let pad = self.bullet_width();
            match marker {
                Some(marker) => lead.push(Span::styled(marker, t.accent())),
                None => lead.push(Span::raw(" ".repeat(pad))),
            }
            rest.push(Span::raw(" ".repeat(pad)));
        }
        (lead, rest)
    }

    fn bullet_width(&self) -> usize {
        match self.lists.last() {
            Some(Some(next)) => format!("{next}. ").len().max(3),
            _ => 2,
        }
    }

    fn push_wrapped(&mut self, rows: Vec<WrappedRow>) {
        for row in rows {
            self.lines.push(row.line);
            self.copy.push(row.copy);
        }
    }

    fn open_block(&mut self) {
        if self.gap && self.emitted() {
            self.lines.push(Line::default());
            self.copy.push(RowCopy::default());
        }
        self.gap = false;
    }

    fn flush(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        self.open_block();
        let first = self.bullet.is_some();
        let (lead, rest) = self.prefix(first);
        let spans = std::mem::take(&mut self.spans);
        self.push_wrapped(wrap_rows(&spans, self.width, &lead, &rest));
        self.bullet = None;
    }

    fn rows(&mut self, rows: Vec<Vec<Span<'static>>>) {
        self.open_block();
        for spans in rows {
            let (lead, rest) = self.prefix(false);
            self.push_wrapped(wrap_rows(&spans, self.width, &lead, &rest));
        }
        self.gap = true;
    }

    /// Renders one source line of the open code block.
    fn push_code_line(&mut self, line: &str, highlight: Option<Range<usize>>) {
        if !self.code_started {
            self.open_block();
            self.code_started = true;
        }
        let (lead, rest) = self.prefix(false);
        if !line.is_empty() {
            self.code_has_content = true;
        }
        let rows = code_line_rows(line, self.width, &self.lang, &lead, &rest, highlight);
        self.code_rows += rows.len();
        self.push_wrapped(rows);
    }

    fn code_line_highlight(&self, start: usize, end: usize) -> Option<Range<usize>> {
        self.code_hl.iter().find_map(|range| {
            let s = range.start.max(start);
            let e = range.end.min(end);
            (s < e).then_some(s - start..e - start)
        })
    }

    /// Emits complete lines that are already stable. `final_block` applies
    /// `trim_end_matches('\n')`, matching a whole render at a block end.
    /// Returns the bytes consumed from the buffer and rows appended.
    fn flush_code(&mut self, final_block: bool) -> (usize, usize) {
        let Some(code) = self.code.take() else {
            return (0, 0);
        };
        let (end, render_end) = if final_block {
            let trimmed = code.trim_end_matches('\n').len();
            if trimmed == 0 && self.code_rows == 0 {
                // The whole renderer always gives an empty fence one rail row.
                self.push_code_line("", None);
                return (code.len(), 1);
            }
            (code.len(), trimmed)
        } else {
            let Some(last_nl) = code.rfind('\n') else {
                self.code = Some(code);
                return (0, 0);
            };
            let after = &code[last_nl + 1..];
            if !after.is_empty() {
                // The partial line after this newline is visible; all complete
                // lines before it, including trailing blank ones, are stable.
                (last_nl + 1, last_nl + 1)
            } else {
                // Defer trailing blank lines: they only render if later
                // nonempty content arrives after them.
                let complete = &code[..last_nl + 1];
                let mut end = complete.len();
                while end > 0 && complete[..end].ends_with("\n\n") {
                    end -= 1;
                }
                if complete[..end].trim_end_matches('\n').is_empty() {
                    (0, 0)
                } else {
                    (end, end)
                }
            }
        };
        if end == 0 {
            self.code = Some(code);
            return (0, 0);
        }
        let mut rows = 0;
        if render_end > 0 {
            let text = &code[..render_end];
            let text = text.strip_suffix('\n').unwrap_or(text);
            let mut line_start = 0usize;
            for line in text.split('\n') {
                let line_end = line_start + line.len();
                let highlight = self.code_line_highlight(line_start, line_end);
                let before = self.lines.len();
                self.push_code_line(line, highlight);
                rows += self.lines.len() - before;
                line_start = line_end + 1;
            }
        }
        let consumed = end;
        let mut remaining = Vec::new();
        for range in self.code_hl.drain(..) {
            if range.end <= consumed {
                continue;
            }
            let start = range.start.saturating_sub(consumed);
            let range_end = range.end - consumed;
            if start < range_end {
                remaining.push(start..range_end);
            }
        }
        self.code_hl = remaining;
        self.code = Some(code[consumed..].to_owned());
        (consumed, rows)
    }

    fn event(&mut self, event: Event, range: Range<usize>, source: &str) {
        let t = theme::get();
        match event {
            Event::Start(tag) => self.start(tag, range),
            Event::End(tag) => self.end(tag, source),
            Event::Text(text) => {
                let style = self.style();
                let highlight = self.local_highlight(&text, source, &range);
                self.text_highlighted(&text, style, highlight);
            }
            Event::Code(text) => {
                let style = self.style().patch(t.accent());
                let highlight = self.local_highlight(&text, source, &range);
                self.text_highlighted(&text, style, highlight);
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                let style = self.style().patch(t.fg(t.text));
                let highlight = self.local_highlight(&text, source, &range);
                self.text_highlighted(&text, style, highlight);
            }
            Event::Html(text) | Event::InlineHtml(text) => {
                let style = self.style().patch(t.subdued());
                let text = text.trim_end_matches('\n');
                let highlight = self.local_highlight(text, source, &range);
                self.text_highlighted(text, style, highlight);
            }
            Event::SoftBreak => self.text(" ", self.style()),
            Event::HardBreak => {
                if self.table.is_none() && self.code.is_none() {
                    self.flush();
                }
            }
            Event::Rule => {
                self.flush();
                let (lead, rest) = self.prefix(false);
                let span = Span::styled(
                    "─".repeat(self.width.saturating_sub(spans_width(&lead)).min(48)),
                    t.muted(),
                );
                self.open_block();
                let mut wrapped = wrap_rows(&[span], self.width, &lead, &rest);
                for row in &mut wrapped {
                    row.copy.selectable = false;
                }
                self.push_wrapped(wrapped);
                self.gap = true;
            }
            Event::TaskListMarker(done) => {
                let (mark, style) = if done {
                    ("☑ ", t.fg(t.good))
                } else {
                    ("☐ ", t.subdued())
                };
                self.spans.push(Span::styled(mark, style));
            }
            Event::FootnoteReference(name) => {
                self.text(&format!("[{name}]"), t.subdued());
            }
        }
    }

    fn start(&mut self, tag: Tag, range: Range<usize>) {
        let t = theme::get();
        match tag {
            Tag::Paragraph => self.flush(),
            Tag::Heading { level, .. } => {
                self.flush();
                let style = match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => t.accent().add_modifier(Modifier::BOLD),
                    _ => t.bold(),
                };
                self.push_style(style);
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quotes += 1;
                self.push_style(t.subdued().add_modifier(Modifier::ITALIC));
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.lang.clear();
                if let CodeBlockKind::Fenced(lang) = kind
                    && !lang.is_empty()
                {
                    let label = lang.split(',').next().unwrap_or_default().to_owned();
                    self.lang = label.clone();
                    self.open_block();
                    let (lead, rest) = self.prefix(false);
                    let mut wrapped =
                        wrap_rows(&[Span::styled(label, t.muted())], self.width, &lead, &rest);
                    for row in &mut wrapped {
                        row.copy.selectable = false;
                    }
                    self.push_wrapped(wrapped);
                }
                self.code = Some(String::new());
                self.code_started = false;
                self.code_rows = 0;
                self.code_has_content = false;
            }
            Tag::List(start) => {
                self.flush();
                if self.lists.is_empty() {
                    self.open_block();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let depth = self.lists.len();
                self.bullet = Some(match self.lists.last_mut() {
                    Some(Some(next)) => {
                        let label = format!("{next}. ");
                        *next += 1;
                        format!("{label:<3}")
                    }
                    _ if depth > 1 => "◦ ".into(),
                    _ => "• ".into(),
                });
            }
            Tag::Emphasis => self.push_style(Style::default().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::default().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => {
                self.push_style(Style::default().add_modifier(Modifier::CROSSED_OUT))
            }
            Tag::Link { dest_url, .. } => {
                self.link = Some(dest_url.to_string());
                self.link_text.clear();
                self.link_span = Some(range);
                self.push_style(crate::links::style());
            }
            Tag::Image { dest_url, .. } => {
                self.text("[image] ", t.subdued());
                self.link = Some(dest_url.to_string());
                self.link_text.clear();
                self.link_span = Some(range);
                self.push_style(t.subdued());
            }
            Tag::Table(alignments) => {
                self.flush();
                self.table = Some(Table {
                    alignments,
                    rows: Vec::new(),
                    cell: TableCell::default(),
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(Vec::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd, source: &str) {
        let t = theme::get();
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                if self.lists.is_empty() {
                    self.gap = true;
                }
            }
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.flush();
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.styles.pop();
                self.quotes -= 1;
                self.gap = true;
            }
            TagEnd::CodeBlock => {
                self.flush_code(true);
                self.code = None;
                self.gap = true;
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.gap = true;
                }
            }
            TagEnd::Item => self.flush(),
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                let link_text = std::mem::take(&mut self.link_text);
                let link_span = self.link_span.take();
                if let Some(url) = self.link.take() {
                    let shown = if !link_text.is_empty() {
                        Some(link_text)
                    } else {
                        self.spans.last().map(|span| span.content.to_string())
                    };
                    if shown.as_deref() != Some(url.as_str()) && !url.starts_with('#') {
                        let url_highlight = link_span
                            .as_ref()
                            .and_then(|span| self.destination_highlight(source, span, &url));
                        let appended = format!(" ({url})");
                        let local = url_highlight.map(|range| range.start + 2..range.end + 2);
                        self.text_highlighted(&appended, t.muted(), local);
                    }
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    let cell = std::mem::take(&mut table.cell);
                    let trimmed = cell.text.trim();
                    let trim_start = cell.text.len() - cell.text.trim_start().len();
                    let trim_end = trim_start + trimmed.len();
                    let text = trimmed.to_owned();
                    let highlights = cell
                        .highlights
                        .into_iter()
                        .filter_map(|range| {
                            let start = range.start.max(trim_start);
                            let end = range.end.min(trim_end);
                            (start < end).then_some(start - trim_start..end - trim_start)
                        })
                        .collect();
                    if let Some(row) = table.rows.last_mut() {
                        row.push(TableCell { text, highlights });
                    }
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    let rows = self.table_rows(&table);
                    self.rows(rows);
                }
            }
            _ => {}
        }
    }

    /// Maps the active source highlight into the rendered destination text of
    /// an inline link/image, using the link's source span to find the
    /// destination (and not a coincidentally equal link label).
    fn destination_highlight(
        &self,
        source: &str,
        link_span: &Range<usize>,
        url: &str,
    ) -> Option<Range<usize>> {
        let highlight = self.highlight.as_ref()?;
        if url.is_empty() {
            return None;
        }
        let slice = source.get(link_span.clone())?;
        let open = slice.rfind("](")?;
        let after = open + 2;
        let rest = &slice[after..];
        let leading = rest.len() - rest.trim_start().len();
        let candidate = &rest[leading..];
        let (dest_start, dest_len) = if let Some(without_angle) = candidate.strip_prefix('<') {
            if without_angle.starts_with(url) {
                (after + leading + 1, url.len())
            } else {
                return None;
            }
        } else if candidate.starts_with(url) {
            (after + leading, url.len())
        } else {
            let index = rest.find(url)?;
            (after + index, url.len())
        };
        let occurrence = link_span.start + dest_start..link_span.start + dest_start + dest_len;
        let start = highlight.start.max(occurrence.start);
        let end = highlight.end.min(occurrence.end);
        if start >= end {
            return None;
        }
        highlight::clamp(url, start - occurrence.start..end - occurrence.start)
    }

    fn table_rows(&self, table: &Table) -> Vec<Vec<Span<'static>>> {
        let t = theme::get();
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        let mut widths = vec![0; columns];
        for row in &table.rows {
            for (index, cell) in row.iter().enumerate() {
                widths[index] = widths[index].max(cell.text.width());
            }
        }
        let (lead, _) = self.prefix(false);
        let total = widths.iter().sum::<usize>() + columns.saturating_sub(1) * 3;
        let fits = total + spans_width(&lead) <= self.width;
        let mut out = Vec::new();
        for (index, row) in table.rows.iter().enumerate() {
            let style = if index == 0 {
                t.bold()
            } else {
                Style::default()
            };
            let mut spans = Vec::new();
            for (column, cell) in row.iter().enumerate() {
                if column > 0 {
                    spans.push(Span::styled(" │ ", t.muted()));
                }
                let pad = if fits {
                    widths[column].saturating_sub(cell.text.width())
                } else {
                    0
                };
                let (left, right) = if fits {
                    match table.alignments.get(column) {
                        Some(Alignment::Right) => (pad, 0),
                        Some(Alignment::Center) => (pad / 2, pad - pad / 2),
                        _ if column + 1 < row.len() => (0, pad),
                        _ => (0, 0),
                    }
                } else {
                    (0, 0)
                };
                let mut text = String::with_capacity(left + cell.text.len() + right);
                text.push_str(&" ".repeat(left));
                text.push_str(&cell.text);
                text.push_str(&" ".repeat(right));
                let mut ranges: Vec<Range<usize>> = cell
                    .highlights
                    .iter()
                    .filter_map(|range| {
                        let start = range.start + left;
                        let end = range.end + left;
                        let clamped = highlight::clamp(&text, start..end)?;
                        Some(clamped)
                    })
                    .collect();
                ranges.sort_by_key(|range| range.start);
                if ranges.is_empty() {
                    spans.push(Span::styled(text, style));
                } else {
                    let mut at = 0usize;
                    for range in ranges {
                        if range.start > at {
                            spans.push(Span::styled(text[at..range.start].to_owned(), style));
                        }
                        let start = range.start.max(at);
                        if range.end > start {
                            spans.push(Span::styled(
                                text[start..range.end].to_owned(),
                                highlight::highlighted(style),
                            ));
                            at = range.end;
                        }
                    }
                    if at < text.len() {
                        spans.push(Span::styled(text[at..].to_owned(), style));
                    }
                }
            }
            out.push(spans);
            if index == 0 && fits {
                let rule = widths
                    .iter()
                    .map(|width| "─".repeat(*width))
                    .collect::<Vec<_>>()
                    .join("─┼─");
                out.push(vec![Span::styled(rule, t.muted())]);
            }
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests;
