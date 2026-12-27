//! Which text of a cell find can match, and where each match lies.

use super::{Cell, ToolFacts};
use crate::{find::Needle, shell::State};

/// Which committed field a find match points into. Reasoning, notices
/// (subagent starts and settlements included), summaries and status rows are
/// never searchable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindField {
    Prompt,
    Reply,
    ToolName,
    /// Also the text of a shell command.
    ToolTarget,
    /// Also the output of a shell command.
    ToolResult,
}

impl FindField {
    /// Order of fields within one cell (matches are emitted in this order).
    pub fn order(self) -> u8 {
        match self {
            Self::Prompt | Self::Reply => 0,
            Self::ToolName => 0,
            Self::ToolTarget => 1,
            Self::ToolResult => 2,
        }
    }
}

/// Searchable fields of one cell, in match order.
pub(crate) fn find_fields(cell: &Cell) -> &'static [FindField] {
    match cell {
        Cell::User(_) | Cell::Told { .. } => &[FindField::Prompt],
        Cell::Assistant(_) => &[FindField::Reply],
        Cell::Tool(_) => &[
            FindField::ToolName,
            FindField::ToolTarget,
            FindField::ToolResult,
        ],
        Cell::Shell(_) => &[FindField::ToolTarget, FindField::ToolResult],
        Cell::Header(_)
        | Cell::Thinking(_)
        | Cell::Todos(_)
        | Cell::Notice(_)
        | Cell::Subagent(_)
        | Cell::SubagentsStarted(_)
        | Cell::SubagentSettled { .. }
        | Cell::Error(_) => &[],
    }
}

/// Argument keys that name what a call explicitly targets, in display
/// priority order. Their full string values (not truncated summaries) are
/// searchable as the tool target field.
pub(super) const TARGET_KEYS: [&str; 11] = [
    "command",
    "file_path",
    "path",
    "filePath",
    "notebook_path",
    "pattern",
    "url",
    "query",
    "prompt",
    "plan",
    "description",
];

// Test-only per-thread counters guard the per-cell caches: tool arguments are
// parsed once when a call arrives and tool-name label mappings are built once,
// then reused by find scans, rendering and context lookups.
#[cfg(test)]
thread_local! {
    static TOOL_ARGUMENT_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static NAME_MAPPING_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_tool_argument_parse() {
    TOOL_ARGUMENT_PARSES.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
fn note_name_mapping_build() {
    NAME_MAPPING_BUILDS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
pub(crate) fn reset_tool_argument_parses() {
    TOOL_ARGUMENT_PARSES.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn tool_argument_parses() -> usize {
    TOOL_ARGUMENT_PARSES.with(|count| count.get())
}

#[cfg(test)]
pub(crate) fn reset_name_mapping_builds() {
    NAME_MAPPING_BUILDS.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn name_mapping_builds() -> usize {
    NAME_MAPPING_BUILDS.with(|count| count.get())
}

/// Parse a tool call's arguments. Instrumented in tests so find/render/context
/// paths can prove they reuse the per-cell cache instead of reparsing.
pub(super) fn parse_tool_arguments(
    arguments: &str,
) -> Result<serde_json::Value, serde_json::Error> {
    #[cfg(test)]
    note_tool_argument_parse();
    serde_json::from_str(arguments)
}

/// The full logical target text of a tool call from already-parsed arguments:
/// every explicit target value joined by newlines (or the compact JSON /
/// arguments fallback when there is no recognized argument).
pub(super) fn target_text_from_parsed(
    arguments: &str,
    parsed: Result<serde_json::Value, serde_json::Error>,
) -> String {
    match parsed {
        Ok(serde_json::Value::Object(object)) => {
            let mut parts: Vec<&str> = Vec::new();
            for key in TARGET_KEYS {
                if let Some(text) = object.get(key).and_then(serde_json::Value::as_str) {
                    parts.push(text);
                }
            }
            if !parts.is_empty() {
                parts.join("\n")
            } else if object.is_empty() {
                String::new()
            } else {
                serde_json::Value::Object(object).to_string()
            }
        }
        Ok(other) => other.to_string(),
        Err(_) => arguments.to_owned(),
    }
}

/// The full logical target text of a tool call; standalone callers parse here,
/// while transcript cells reuse the copy cached in [`ToolFacts`]. Its first
/// line is the one-line context shown in a tool header.
pub(super) fn tool_target_text(arguments: &str) -> String {
    target_text_from_parsed(arguments, parse_tool_arguments(arguments))
}

/// One character/segment mapping between a canonical tool name and the
/// human-readable label shown in the header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NameSegment {
    pub(super) canon: std::ops::Range<usize>,
    pub(super) alias: std::ops::Range<usize>,
}

/// Mirrors [`display_name`] while recording where each canonical character
/// (and collapsed separator run) ended up in the rendered label.
pub(super) fn display_name_mapped(name: &str) -> (String, Vec<NameSegment>) {
    #[cfg(test)]
    note_name_mapping_build();
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut part_start = None;
    for (index, ch) in name.char_indices() {
        if ch == '_' || ch == '-' {
            if let Some(start) = part_start.take() {
                parts.push((start, index));
            }
        } else if part_start.is_none() {
            part_start = Some(index);
        }
    }
    if let Some(start) = part_start {
        parts.push((start, name.len()));
    }
    let mut alias = String::new();
    let mut segments = Vec::new();
    let mut previous_end = 0usize;
    for (part_index, &(start, end)) in parts.iter().enumerate() {
        if part_index > 0 {
            let alias_start = alias.len();
            alias.push(' ');
            let alias_end = alias.len();
            segments.push(NameSegment {
                canon: previous_end..start,
                alias: alias_start..alias_end,
            });
        }
        let part = &name[start..end];
        let mut chars = part.char_indices();
        if let Some((_, first)) = chars.next() {
            let first_end = start + first.len_utf8();
            let alias_start = alias.len();
            alias.extend(first.to_uppercase());
            let alias_end = alias.len();
            segments.push(NameSegment {
                canon: start..first_end,
                alias: alias_start..alias_end,
            });
            let mut at = first_end;
            for (_, ch) in chars {
                let char_end = at + ch.len_utf8();
                let alias_start = alias.len();
                alias.push(ch);
                let alias_end = alias.len();
                segments.push(NameSegment {
                    canon: at..char_end,
                    alias: alias_start..alias_end,
                });
                at = char_end;
            }
        }
        previous_end = end;
    }
    (alias, segments)
}

fn map_alias_to_canon(
    segments: &[NameSegment],
    start: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let mut mapped: Option<(usize, usize)> = None;
    for segment in segments {
        if segment.alias.end <= start || segment.alias.start >= end {
            continue;
        }
        mapped = Some(match mapped {
            Some((s, e)) => (s.min(segment.canon.start), e.max(segment.canon.end)),
            None => (segment.canon.start, segment.canon.end),
        });
    }
    mapped
}

/// Maps a canonical-name byte range to the rendered label range for the
/// find highlight, if the corresponding characters are rendered.
pub(super) fn name_highlight(
    segments: &[NameSegment],
    start: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let mut mapped: Option<(usize, usize)> = None;
    for segment in segments {
        if segment.canon.end <= start || segment.canon.start >= end {
            continue;
        }
        mapped = Some(match mapped {
            Some((s, e)) => (s.min(segment.alias.start), e.max(segment.alias.end)),
            None => (segment.alias.start, segment.alias.end),
        });
    }
    mapped
}

/// Calls `f` for canonical-name matches using the cached label/segments. The
/// canonical raw name is searched in one pass; only when it has no match is
/// the human-readable label alias tried (mapped back to canonical byte
/// offsets). This supports both `read_file` and `Read File` without ever
/// double-counting or double-scanning the raw name.
fn for_each_name_match(
    name: &str,
    label: &str,
    segments: &[NameSegment],
    needle: &Needle,
    f: &mut impl FnMut(usize, usize) -> bool,
) {
    let f = &mut *f;
    let mut canonical_matched = false;
    needle.for_each(name, |start, end| {
        canonical_matched = true;
        f(start, end)
    });
    if canonical_matched || label.is_empty() || label == name {
        return;
    }
    let mut last_end: Option<usize> = None;
    needle.for_each(label, |start, end| {
        let Some((canon_start, canon_end)) = map_alias_to_canon(segments, start, end) else {
            return true;
        };
        if last_end.is_some_and(|previous| canon_start < previous) {
            return true;
        }
        last_end = Some(canon_end);
        f(canon_start, canon_end)
    });
}

/// Calls `f` for matches in a tool result's logical text (retained lines
/// joined by newlines, independent of trimming/wrapping). Scans line by line
/// without allocating a joined copy or a match vector.
fn for_each_result_match(output: &str, needle: &Needle, f: &mut impl FnMut(usize, usize) -> bool) {
    let mut base = 0usize;
    for line in output.trim_end().lines() {
        let mut stopped = false;
        needle.for_each(line, |start, end| {
            if !f(base + start, base + end) {
                stopped = true;
                return false;
            }
            true
        });
        if stopped {
            return;
        }
        base += line.len() + 1;
    }
}

/// A committed cell together with its cached tool search text, so find scans
/// reuse the target/name data computed when the call arrived.
#[derive(Clone, Copy)]
pub(crate) struct SearchCell<'a> {
    cell: &'a Cell,
    tool: Option<&'a ToolFacts>,
}

impl<'a> SearchCell<'a> {
    pub(super) fn new(cell: &'a Cell, tool: Option<&'a ToolFacts>) -> Self {
        Self { cell, tool }
    }

    pub(crate) fn fields(&self) -> &'static [FindField] {
        find_fields(self.cell)
    }
}

/// Calls `f` for every occurrence in one field of one cell.
pub(crate) fn for_each_field_match(
    search: SearchCell<'_>,
    field: FindField,
    needle: &Needle,
    f: &mut impl FnMut(usize, usize) -> bool,
) {
    match (search.cell, field) {
        (Cell::User(text) | Cell::Told { text, .. }, FindField::Prompt)
        | (Cell::Assistant(text), FindField::Reply) => needle.for_each(text, f),
        (Cell::Tool(tool), FindField::ToolName) => match search.tool {
            Some(facts) => {
                for_each_name_match(&tool.name, &facts.label, &facts.name_segments, needle, f)
            }
            None => {
                let (label, segments) = display_name_mapped(&tool.name);
                for_each_name_match(&tool.name, &label, &segments, needle, f)
            }
        },
        (Cell::Tool(tool), FindField::ToolTarget) => match search.tool {
            Some(facts) => needle.for_each(&facts.full_target, f),
            None => {
                let target = tool_target_text(&tool.arguments);
                needle.for_each(&target, f);
            }
        },
        (Cell::Tool(tool), FindField::ToolResult) => {
            if let Some(output) = &tool.output {
                for_each_result_match(output, needle, f);
            }
        }
        (Cell::Shell(shell), FindField::ToolTarget) => needle.for_each(&shell.command, f),
        (Cell::Shell(shell), FindField::ToolResult) => {
            // What a running command shows changes too often to point into.
            if let State::Done(done) = &shell.state {
                for_each_result_match(&done.output, needle, f);
            }
        }
        _ => {}
    }
}

pub(crate) fn count_field(search: SearchCell<'_>, field: FindField, needle: &Needle) -> usize {
    match (search.cell, field) {
        (Cell::User(text) | Cell::Told { text, .. }, FindField::Prompt)
        | (Cell::Assistant(text), FindField::Reply) => needle.count(text),
        (Cell::Tool(tool), FindField::ToolTarget) => match search.tool {
            Some(facts) => needle.count(&facts.full_target),
            None => needle.count(&tool_target_text(&tool.arguments)),
        },
        _ => {
            let mut count = 0usize;
            for_each_field_match(search, field, needle, &mut |_, _| {
                count += 1;
                true
            });
            count
        }
    }
}

pub(crate) fn nth_field(
    search: SearchCell<'_>,
    field: FindField,
    needle: &Needle,
    ordinal: usize,
) -> Option<(usize, usize)> {
    match (search.cell, field) {
        (Cell::User(text) | Cell::Told { text, .. }, FindField::Prompt)
        | (Cell::Assistant(text), FindField::Reply) => needle.nth(text, ordinal),
        (Cell::Tool(tool), FindField::ToolTarget) => match search.tool {
            Some(facts) => needle.nth(&facts.full_target, ordinal),
            None => needle.nth(&tool_target_text(&tool.arguments), ordinal),
        },
        _ => {
            let mut index = 0usize;
            let mut found = None;
            for_each_field_match(search, field, needle, &mut |start, end| {
                if index == ordinal {
                    found = Some((start, end));
                    return false;
                }
                index += 1;
                true
            });
            found
        }
    }
}

/// A literal find occurrence in one committed cell. `start..end` are byte
/// offsets into that field's logical text (for a tool result, its rendered
/// source lines joined by `\n`, independent of wrapping and folding).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FindMatch {
    pub cell: u64,
    pub field: FindField,
    pub start: usize,
    pub end: usize,
}

/// `str_replace_editor` → `Str Replace Editor`, `bash` → `Bash`.
pub(crate) fn display_name(name: &str) -> String {
    name.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}
