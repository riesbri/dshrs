use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

use super::cells::{USER_PREVIEW_BYTES, USER_PREVIEW_LINES, header};
use super::tools::{ARGUMENT_ROWS, DIFF_ROWS, TOOL_FULL, matched_excerpt};
use super::*;

#[test]
fn header_fits_narrow_and_wide_terminals() {
    let info = Info {
        model: "fixture/fixture".into(),
        cwd: "~/a/very/long/path/that/does/not/fit/anywhere/in/a/narrow/box".into(),
        session: "rust-1".into(),
    };
    for width in [30, 80, 200] {
        for line in header(&info, width) {
            assert!(line.width() <= width, "{width}: {line}");
        }
    }
}

/// A reply shaped like `tests/bench-startup-llm.mjs`'s long Markdown:
/// headings, wrapping paragraphs, a list and a highlighted fence per section.
fn long_reply(tag: usize, kilobytes: usize) -> String {
    let mut text = format!("LONG_MARKDOWN {tag}\n\n");
    let mut section = 0;
    while text.len() < kilobytes * 1024 {
        text += &format!(
            "## Section {section}\n\nParagraph {section} explains the module layout \
                 with enough words to wrap across more than one terminal row at common \
                 widths, like a real reply does.\n\n- item one for {section}\n- item two \
                 with `inline code`\n\n```rust\nfn handler_{section}(input: &str) -> usize \
                 {{\n    input.len() + {section}\n}}\n```\n\n"
        );
        section += 1;
    }
    text + &format!("LONG_REPLY_END {tag}")
}

fn assert_layout_matches_serial(transcript: &Transcript, width: usize) {
    for entry in &transcript.cells {
        let (key, content) = entry.cache.as_ref().expect("laid out");
        assert_eq!(key.0, width);
        let expected = entry
            .cell
            .render(width, &entry.presentation, entry.facts.as_ref());
        assert_eq!(content.lines, expected.lines);
        assert_eq!(content.copy, expected.copy);
        assert_eq!(content.targets, expected.targets);
        assert_eq!(content.find_row, expected.find_row);
        assert_eq!(content.pulses, expected.pulses);
    }
}

#[test]
fn large_layout_spread_across_threads_matches_serial_rendering() {
    // Workers read the process-global palette: hold it still, as the
    // rows are compared with a serial render afterwards.
    theme::with_test_palette("tide", || {
        let mut transcript = Transcript::new(64);
        for index in 0..12 {
            transcript.push(Cell::User(format!("question {index}")));
            transcript.push(Cell::Assistant(long_reply(index, 32)));
        }
        let bytes: usize = transcript.cells.iter().map(|e| e.cell.source_bytes()).sum();
        assert!(bytes >= PARALLEL_RENDER_MIN_BYTES, "{bytes}");
        let view = View::default();
        let rows = transcript.height(116, view);
        assert_eq!(transcript.renders(), 24);
        assert_layout_matches_serial(&transcript, 116);
        assert_eq!(rows, transcript.lines(116).len());
        // A resize relays out every cell again, still in order.
        let narrow = transcript.height(57, view);
        assert_eq!(transcript.renders(), 48);
        assert_layout_matches_serial(&transcript, 57);
        assert!(narrow > rows);
        // Nothing stale: no render at all.
        assert_eq!(transcript.height(57, view), narrow);
        assert_eq!(transcript.renders(), 48);
    });
}

/// `cargo test --release layout_probe -- --ignored --nocapture`: first
/// layout of a transcript shaped like the `bench-bytes` reopen.
#[test]
#[ignore = "timing probe"]
fn layout_probe() {
    for _ in 0..5 {
        let mut transcript = Transcript::new(1024);
        for index in 0..63 {
            transcript.push(Cell::User(format!("question {index}")));
            transcript.push(Cell::Assistant(long_reply(index, 32)));
        }
        let start = std::time::Instant::now();
        let rows = transcript.height(116, View::default());
        eprintln!("first layout {:?} rows={rows}", start.elapsed());
    }
}

#[test]
fn windows_match_the_full_listing() {
    let mut transcript = Transcript::new(64);
    for index in 0..20 {
        transcript.push(Cell::Assistant(format!(
            "reply {index}\n\nsecond paragraph"
        )));
    }
    let all = transcript.lines(30);
    assert_eq!(transcript.height(30, View::default()), all.len());
    for (start, count) in [(0, 5), (3, 7), (all.len() - 4, 10), (all.len(), 3)] {
        let window: Vec<_> = transcript
            .rows(start, count)
            .iter()
            .map(Line::to_string)
            .collect();
        let expected: Vec<_> = all
            .iter()
            .skip(start)
            .take(count)
            .map(Line::to_string)
            .collect();
        assert_eq!(window, expected, "{start}+{count}");
    }
}

fn text(transcript: &mut Transcript) -> Vec<String> {
    transcript
        .lines(24)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect()
}

#[test]
fn eviction_reports_exactly_the_rows_it_removed() {
    // Cells of different heights, including a multi-row one.
    let cell = |n: usize| match n % 3 {
        0 => Cell::Notice(format!("notice {n}")),
        1 => Cell::Assistant(format!("reply {n} with words that wrap across rows here")),
        _ => Cell::User(format!("prompt {n}")),
    };
    let mut transcript = Transcript::new(4);
    for n in 0..4 {
        transcript.push(cell(n));
    }
    for n in 4..12 {
        let before = text(&mut transcript);
        transcript.push(cell(n));
        let evicted = transcript.take_evicted_rows();
        assert!(evicted > 0, "cell {n}");
        let after = text(&mut transcript);
        // What was at row r is now at row r - evicted.
        assert_eq!(
            before[evicted..],
            after[..before.len() - evicted],
            "cell {n}"
        );
        assert_eq!(transcript.take_evicted_rows(), 0, "taken once");
    }
}

#[test]
fn cells_never_laid_out_count_nothing_when_evicted() {
    let mut transcript = Transcript::new(3);
    for n in 0..3 {
        transcript.push(Cell::Notice(format!("old {n}")));
    }
    let before = text(&mut transcript);
    // More pushes than the bound between two layouts: every old row is
    // gone, and the new cells evicted unseen add nothing.
    for n in 0..6 {
        transcript.push(Cell::Notice(format!("new {n}")));
    }
    assert_eq!(transcript.take_evicted_rows(), before.len());
    // Not laid out yet, so pushing more before a layout counts nothing.
    transcript.push(Cell::Notice("newer".into()));
    assert_eq!(transcript.take_evicted_rows(), 0);
    transcript.clear();
    assert_eq!(transcript.take_evicted_rows(), 0);
}

#[test]
fn transcript_is_bounded_and_spaced() {
    let mut transcript = Transcript::new(2);
    transcript.push(Cell::User("a".into()));
    transcript.push(Cell::Assistant("b".into()));
    transcript.push(Cell::Notice("c".into()));
    let text: Vec<_> = transcript
        .lines(20)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    assert_eq!(text, ["● b", "", "· c"]);
}

#[test]
fn a_huge_user_prompt_lays_out_a_bounded_preview() {
    let mut transcript = Transcript::new(2);
    let mut prompt = String::new();
    for n in 0..USER_PREVIEW_LINES + 4 {
        prompt.push_str(&format!("line {n}\n"));
    }
    prompt.push_str(&"x".repeat(USER_PREVIEW_BYTES));
    transcript.push(Cell::User(prompt));
    let rows: Vec<_> = transcript
        .lines(40)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    assert!(rows.len() <= USER_PREVIEW_LINES + 3, "{rows:?}");
    assert!(rows[0].contains("› line 0"), "{rows:?}");
    assert!(
        rows.iter()
            .any(|row| row.contains("sent to Harness in full")),
        "{rows:?}"
    );
    assert!(!rows.iter().any(|row| row.contains("line 11")), "{rows:?}");
}

#[test]
fn a_huge_single_line_user_prompt_is_truncated() {
    let mut transcript = Transcript::new(2);
    transcript.push(Cell::User("y".repeat(USER_PREVIEW_BYTES + 1)));
    let rows: Vec<_> = transcript
        .lines(40)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[0].chars().count() <= 40, "{rows:?}");
    assert!(rows[0].contains('…'), "{rows:?}");
    assert!(rows[1].contains("sent to Harness in full"), "{rows:?}");
}

#[test]
fn truncation_respects_zero_and_wide_terminal_cells() {
    use unicode_width::UnicodeWidthStr;
    assert_eq!(truncate("模型", 0), "");
    assert_eq!(truncate("模型", 1), "…");
    assert_eq!(truncate("模型abc", 4), "模…");
    for width in 0..=8 {
        for text in ["模型/深度求索", "🧠 reasoner", "openai-codex/gpt-6.1-sol"] {
            assert!(
                UnicodeWidthStr::width(truncate(text, width).as_str()) <= width,
                "{text:?} at {width}"
            );
        }
    }
}

fn tool(id: &str, name: &str, output: Option<&str>, error: bool) -> Cell {
    Cell::Tool(Tool {
        id: id.into(),
        name: name.into(),
        arguments: format!(r#"{{"path":"{id}.txt"}}"#),
        output: output.map(str::to_owned),
        error,
        diff: None,
    })
}

fn view(display: Display) -> View {
    View {
        display,
        thinking: Thinking::Collapsed,
        find: None,
        diffs: true,
    }
}

fn shown(transcript: &mut Transcript, width: usize, view: View) -> Vec<String> {
    transcript
        .lines_in(width, view)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect()
}

fn summary_dot_style(lines: &[Line<'static>]) -> Option<ratatui::style::Style> {
    lines.iter().find_map(|line| {
        let dot = line.spans.first()?;
        ["● ", "◆ ", "◇ ", "⌕ ", "❯ "]
            .contains(&dot.content.as_ref())
            .then_some(dot.style)
    })
}

fn failure_suffix_style(lines: &[Line<'static>]) -> Option<ratatui::style::Style> {
    lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .find(|span| span.content.ends_with(" failed"))
        .map(|span| span.style)
}

fn failure_suffix_fg(lines: &[Line<'static>]) -> Option<ratatui::style::Color> {
    failure_suffix_style(lines).and_then(|style| style.fg)
}

/// A prompt, then one turn with a successful run of three reads with
/// reasoning between two of them, then a reply.
fn session() -> Transcript {
    let mut transcript = Transcript::new(64);
    transcript.begin_turn();
    transcript.push(Cell::User("prompt".into()));
    transcript.push(Cell::Thinking("plan the reads\nin detail".into()));
    transcript.push(tool(
        "a",
        "read_file",
        Some("a1\na2\na3\na4\na5\na6"),
        false,
    ));
    transcript.push(Cell::Thinking("between calls\nmore".into()));
    transcript.push(tool("b", "read_file", Some("b1"), false));
    transcript.push(tool("c", "grep", Some(""), false));
    transcript.push(Cell::Assistant("answer".into()));
    transcript
}

#[test]
fn reasoning_follows_its_own_setting_in_every_display_mode() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Thinking("first line\nsecond line".into()));
    for display in [Display::Focus, Display::Normal, Display::Detailed] {
        let rows = |thinking| {
            let mut transcript = Transcript::new(8);
            transcript.push(Cell::Thinking("first line\nsecond line".into()));
            shown(
                &mut transcript,
                40,
                View {
                    display,
                    thinking,
                    ..View::default()
                },
            )
        };
        assert_eq!(rows(Thinking::Collapsed), ["✻ first line …"], "{display:?}");
        assert_eq!(rows(Thinking::Full), ["✻ first line", "  second line"]);
        assert!(rows(Thinking::Hidden).is_empty());
    }
    // A collapsed thought expands on its own, then collapses again.
    let id = transcript.cells.front().unwrap().id;
    transcript.toggle(id, Toggle::Expand);
    let rows = shown(&mut transcript, 40, View::default());
    assert_eq!(rows, ["✻ first line", "  second line"]);
    transcript.toggle(id, Toggle::Expand);
    assert_eq!(
        shown(&mut transcript, 40, View::default()),
        ["✻ first line …"]
    );
}

#[test]
fn every_mode_fits_narrow_terminals() {
    for width in [12, 16, 20, 33, 80] {
        for display in [Display::Focus, Display::Normal, Display::Detailed] {
            for thinking in [Thinking::Collapsed, Thinking::Full, Thinking::Hidden] {
                let mut transcript = session();
                transcript.push(tool("d", "very_long_tool_name_here", Some("x"), true));
                transcript.push(tool("e", "bash", None, false));
                transcript.toggle_tool("a".into());
                for line in transcript.lines_in(
                    width,
                    View {
                        display,
                        thinking,
                        ..View::default()
                    },
                ) {
                    assert!(
                        line.width() <= width,
                        "{width} {display:?} {thinking:?}: {line}"
                    );
                }
            }
        }
    }
}

/// Pushes `cell` into a full transcript and checks that every row of the
/// old layout that survived relocates onto the same text in the new one.
fn assert_relocates(transcript: &mut Transcript, view: View, cell: Cell, context: &str) {
    let before = shown(transcript, 40, view);
    transcript.push(cell);
    transcript.take_evicted_rows();
    let after = shown(transcript, 40, view);
    let relocation = transcript
        .take_relocation()
        .unwrap_or_else(|| panic!("{context}: no relocation"));
    for (row, text) in before.iter().enumerate() {
        // Blank separators and run headings (whose counts change) are
        // not identities; every call, thought and notice row is.
        if text.is_empty() || text.starts_with(['▸', '▾']) {
            continue;
        }
        if after.iter().filter(|other| *other == text).count() == 1 {
            let now = relocation.relocate(transcript, relocation.shifted_row(row), after.len());
            assert_eq!(
                &after[now], text,
                "{context} row {row}: {before:#?} {after:#?}"
            );
        }
    }
}

#[test]
fn eviction_relocates_rows_through_runs() {
    // A prompt, then a run of four calls, evicted one cell at a time.
    for display in [Display::Focus, Display::Normal, Display::Detailed] {
        let mut transcript = Transcript::new(5);
        transcript.push(Cell::User("prompt".into()));
        for id in 0..4 {
            let output = format!("{id}-out1\n{id}-out2");
            transcript.push(tool(&id.to_string(), "bash", Some(&output), false));
        }
        for n in 0..3 {
            let notice = Cell::Notice(format!("notice {n}"));
            assert_relocates(
                &mut transcript,
                view(display),
                notice,
                &format!("{display:?} {n}"),
            );
        }
    }
}

#[test]
fn eviction_relocates_rows_when_reasoning_follows_the_evicted_call() {
    // The entry after the evicted lead is a thought, not a call.
    for display in [Display::Focus, Display::Normal, Display::Detailed] {
        for thinking in [Thinking::Collapsed, Thinking::Full, Thinking::Hidden] {
            let mut transcript = Transcript::new(8);
            for id in 0..4 {
                let output = format!("{id}-out1\n{id}-out2");
                transcript.push(tool(&id.to_string(), "bash", Some(&output), false));
                transcript.push(Cell::Thinking(format!("thought {id}\nmore {id}").into()));
            }
            let view = View {
                display,
                thinking,
                ..View::default()
            };
            for n in 0..4 {
                let notice = Cell::Notice(format!("notice {n}"));
                let context = format!("{display:?} {thinking:?} {n}");
                assert_relocates(&mut transcript, view, notice, &context);
            }
        }
    }
}

#[test]
fn expanded_output_is_bounded_in_rendered_rows() {
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Tool(Tool {
        id: "big".into(),
        name: "bash".into(),
        arguments: format!(r#"{{"command":"{}"}}"#, "a".repeat(40_000)),
        output: Some(format!("{}\nsecond line", "x".repeat(40_000))),
        error: false,
        diff: None,
    }));
    transcript.toggle_tool("big".into());
    let rows = shown(&mut transcript, 60, View::default());
    // Header, argument rows and their cut notice, output rows, collapse.
    assert!(
        rows.len() <= 2 + ARGUMENT_ROWS + 1 + TOOL_FULL + 1,
        "{}",
        rows.len()
    );
    let arguments = rows.iter().filter(|row| row.contains('┆')).count();
    assert_eq!(arguments, ARGUMENT_ROWS + 1);
    assert!(
        rows.iter()
            .any(|row| row.contains("arguments truncated at 24 rows"))
    );
    let last = rows.last().unwrap();
    assert!(
        last.contains("▴ collapse · truncated at 400 rows of 2 lines"),
        "{last}"
    );
    // The collapse control still works.
    let (id, toggle) = transcript.hit(rows.len() - 1, 10).unwrap();
    transcript.toggle(id, toggle);
    assert!(shown(&mut transcript, 60, View::default()).len() < 10);
    // Previews never measure the whole line either.
    for line in transcript.lines_in(40, View::default()) {
        assert!(line.width() <= 40);
    }
}

/// A successful edit whose result applied `hunks` (path, old, new).
fn edit(id: &str, hunks: &[(&str, Option<&str>, &str)]) -> Cell {
    let diffs = crate::transport::AppliedDiffs {
        hunks: hunks
            .iter()
            .map(|(path, old, new)| crate::transport::FileDiff {
                path: (*path).into(),
                old: old.map(str::to_owned),
                new: (*new).into(),
            })
            .collect(),
        omitted: 0,
    };
    Cell::Tool(Tool {
        id: id.into(),
        name: "edit".into(),
        arguments: format!(r#"{{"file_path":"{}"}}"#, hunks[0].0),
        output: Some(format!("Edited {}", hunks[0].0)),
        error: false,
        diff: Applied::new(&diffs, str::to_owned),
    })
}

fn diffs(display: Display, diffs: bool) -> View {
    View {
        display,
        thinking: Thinking::Collapsed,
        find: None,
        diffs,
    }
}

/// A turn with a read and a multi-hunk, multi-file edit (an
/// `apply_patch`-like result that also creates a file).
fn edited() -> Transcript {
    let mut transcript = Transcript::new(16);
    transcript.begin_turn();
    transcript.push(tool("r", "read_file", Some("r1\nr2"), false));
    transcript.push(edit(
        "e",
        &[
            ("a.rs", Some("x\nold\ny"), "x\nnew\ny"),
            ("a.rs", Some("p\nq"), "p\nq2\nq"),
            ("b.rs", None, "made\n\tindented"),
        ],
    ));
    transcript
}

const EDIT_ROWS: [&str; 16] = [
    "  ◆ Edit a.rs",
    "    ⎿ Added 4 lines, removed 1 line",
    "      a.rs",
    "        x",
    "      - old",
    "      + new",
    "        y",
    "      ⋮",
    "        p",
    "      + q2",
    "        q",
    "      b.rs",
    "      + made",
    "      +     indented",
    "",
    "",
];

#[test]
fn applied_diffs_list_edits_under_folded_runs() {
    let summary = "● Edited 1 file +4 −1, read 1 file";
    // Normal: the run folds its read but lists the edit with its diff.
    let rows = shown(&mut edited(), 40, diffs(Display::Normal, true));
    assert_eq!(rows[0], summary);
    assert_eq!(rows[1..], EDIT_ROWS[..14], "{rows:#?}");
    // Off, the run is its summary exactly as before (no arguments to
    // estimate from here); Focus keeps it folded with applied counts.
    assert_eq!(
        shown(&mut edited(), 40, diffs(Display::Normal, false)),
        ["● Edited 1 file, read 1 file"]
    );
    assert_eq!(
        shown(&mut edited(), 40, diffs(Display::Focus, true)),
        [summary]
    );
    // Detailed opens the run: the diff replaces the edit's output preview.
    let rows = shown(&mut edited(), 40, diffs(Display::Detailed, true));
    assert_eq!(rows[1..4], ["  ◇ Read File r.txt", "    ⎿ r1", "      r2"]);
    assert_eq!(rows[4..], EDIT_ROWS[..14]);
    let rows = shown(&mut edited(), 40, diffs(Display::Detailed, false));
    assert_eq!(rows[4..], ["  ◆ Edit a.rs", "    ⎿ Edited a.rs"]);
    // Focus shows the diff once the run is opened.
    let mut transcript = edited();
    shown(&mut transcript, 40, diffs(Display::Focus, true));
    let (id, toggle) = transcript.hit(0, 0).unwrap();
    assert!(transcript.toggle(id, toggle));
    let rows = shown(&mut transcript, 40, diffs(Display::Focus, true));
    assert_eq!(rows[rows.len() - 14..], EDIT_ROWS[..14]);
}

#[test]
fn a_failed_edit_shows_no_applied_diff() {
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    let Cell::Tool(mut call) = edit("e", &[("a.rs", Some("a"), "b")]) else {
        unreachable!()
    };
    let diff = call.diff.take();
    call.output = None;
    transcript.push(Cell::Tool(call));
    transcript.update_tool("e", "no match", true, diff).unwrap();
    let rows = shown(&mut transcript, 40, diffs(Display::Normal, true));
    assert_eq!(rows[1..], ["  ◆ Edit a.rs", "    ⎿ no match"]);
    // A result whose call left the cache keeps its diff for the caller.
    assert!(matches!(
        transcript.update_tool("gone", "ok", false, Some(Applied::default())),
        Err(Some(_))
    ));
}

#[test]
fn a_created_file_is_bounded_and_expands_in_place() {
    let content: String = (1..=100).map(|n| format!("line {n}\n")).collect();
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(edit("w", &[("new.rs", None, content.trim_end())]));
    let view = diffs(Display::Normal, true);
    let rows = shown(&mut transcript, 40, view);
    assert_eq!(rows[2], "    ⎿ Added 100 lines");
    assert_eq!(rows[3], "      + line 1");
    // Twenty rows in all: result, 18 lines, the affordance.
    assert_eq!(rows.len(), 2 + DIFF_ROWS, "{rows:#?}");
    assert_eq!(rows.last().unwrap(), "      … +82 lines · click to expand");
    // Lines copy without their marker; derived rows are hidden from copy.
    let copy = transcript.copy_rows(0, rows.len());
    assert!(!copy[2].selectable);
    assert_eq!((copy[3].text.as_str(), copy[3].start), ("line 1", 8));
    assert!(!copy[rows.len() - 1].selectable);
    // The gutter, marker and its space toggle; the text does not.
    assert!(transcript.hit(3, 8).is_none());
    for col in [2, 6, 7] {
        assert!(transcript.hit(3, col).is_some(), "{col}");
    }
    let (id, toggle) = transcript.hit(rows.len() - 1, 20).unwrap();
    transcript.toggle(id, toggle);
    let rows = shown(&mut transcript, 40, view);
    assert!(
        rows.iter().any(|row| row == "      + line 100"),
        "{rows:#?}"
    );
    assert!(rows.last().unwrap().contains("▴ collapse"));
}

#[test]
fn diffs_fit_narrow_terminals_in_every_mode() {
    let long = format!("x\n{}\ny", "wide 模型 text ".repeat(20));
    for width in [12, 16, 20, 33, 80] {
        for display in [Display::Focus, Display::Normal, Display::Detailed] {
            for expanded in [false, true] {
                let mut transcript = edited();
                transcript.push(edit("long", &[("c.rs", Some("x\ny"), &long)]));
                if expanded {
                    transcript.toggle_tool("e".into());
                }
                for line in transcript.lines_in(width, diffs(display, true)) {
                    assert!(line.width() <= width, "{width} {display:?}: {line}");
                }
            }
        }
    }
}

#[test]
fn diff_lines_use_palette_tints_and_stay_readable_without_colour() {
    use ratatui::style::Color;
    let style_of = |transcript: &mut Transcript, text: &str| {
        let line = transcript
            .lines_in(40, diffs(Display::Normal, true))
            .into_iter()
            .find(|line| line.to_string().trim() == text)
            .unwrap();
        (line.spans[1].style, line.spans[2].style)
    };
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let mut transcript = edited();
        let (marker, text) = style_of(&mut transcript, "+ new");
        assert_eq!((marker.fg, marker.bg), (Some(t.good), Some(t.added)));
        assert_eq!(text.bg, Some(t.added));
        let (marker, _) = style_of(&mut transcript, "- old");
        assert_eq!((marker.fg, marker.bg), (Some(t.bad), Some(t.removed)));
        // Tinted rows carry their tint across the width.
        let row = transcript
            .lines_in(40, diffs(Display::Normal, true))
            .into_iter()
            .find(|line| line.to_string().trim() == "+ new")
            .unwrap();
        assert_eq!(row.width(), 40);
    });
    theme::with_test_palette("plain", || {
        let mut transcript = edited();
        for text in ["+ new", "- old"] {
            let (marker, line) = style_of(&mut transcript, text);
            for style in [marker, line] {
                assert!(matches!(style.fg, None | Some(Color::Reset)), "{style:?}");
                assert!(style.bg.is_none(), "{style:?}");
            }
        }
    });
}

#[test]
fn diff_toggles_rerender_only_calls_that_show_a_diff() {
    // The palette is part of the cache key: hold it still.
    theme::with_test_palette("tide", || {
        let mut transcript = edited();
        transcript.push(Cell::Assistant("# reply".into()));
        transcript.height(40, diffs(Display::Normal, true));
        transcript.renders = 0;
        transcript.height(40, diffs(Display::Normal, false));
        // The edit, and the run's lead whose summary counts follow `/diffs`.
        assert_eq!(transcript.renders, 2);
        transcript.renders = 0;
        transcript.height(40, diffs(Display::Normal, false));
        assert_eq!(transcript.renders, 0);
    });
}

/// A successful call `name` with `arguments` whose result applied `hunks`.
fn applied_call(
    id: &str,
    name: &str,
    arguments: &str,
    output: &str,
    hunks: &[(&str, Option<&str>, &str)],
    omitted: usize,
) -> Cell {
    let Cell::Tool(mut call) = edit(id, hunks) else {
        unreachable!()
    };
    call.name = name.into();
    call.arguments = arguments.into();
    call.output = Some(output.into());
    let diffs = crate::transport::AppliedDiffs {
        hunks: if omitted > 0 {
            Vec::new()
        } else {
            hunks
                .iter()
                .map(|(path, old, new)| crate::transport::FileDiff {
                    path: (*path).into(),
                    old: old.map(str::to_owned),
                    new: (*new).into(),
                })
                .collect()
        },
        omitted,
    };
    call.diff = Applied::new(&diffs, str::to_owned);
    Cell::Tool(call)
}

fn summary_of(cell: Cell, view: View) -> String {
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(cell);
    shown(&mut transcript, 60, view)[0].clone()
}

#[test]
fn summary_counts_follow_diffs() {
    // The arguments say three lines out, three in; Harness applied one.
    let arguments = r#"{"file_path":"a.rs","old_string":"a\nb\nc","new_string":"a\nB\nc"}"#;
    let hunk = [("a.rs", Some("a\nb\nc"), "a\nB\nc")];
    let call = || applied_call("e", "edit", arguments, "ok", &hunk, 0);
    assert_eq!(
        summary_of(call(), diffs(Display::Normal, true)),
        "◆ Edited 1 file +1 −1"
    );
    assert_eq!(
        summary_of(call(), diffs(Display::Normal, false)),
        "◆ Edited 1 file +3 −3"
    );
    // Every hunk over the bounds: no applied count, so the estimate.
    let omitted = applied_call("e", "edit", arguments, "ok", &hunk, 1);
    assert_eq!(
        summary_of(omitted, diffs(Display::Normal, true)),
        "◆ Edited 1 file +3 −3"
    );
}

#[test]
fn a_write_that_creates_a_file_shows_every_line_added() {
    let arguments = r#"{"file_path":"new.rs","content":"one\ntwo"}"#;
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(applied_call(
        "w",
        "write",
        arguments,
        "Wrote new.rs",
        &[("new.rs", None, "one\ntwo")],
        0,
    ));
    assert_eq!(
        shown(&mut transcript, 40, diffs(Display::Normal, true)),
        [
            "◆ Edited 1 file +2 −0",
            "  ◆ Write new.rs",
            "    ⎿ Added 2 lines",
            "      + one",
            "      + two",
        ]
    );
}

#[test]
fn a_multi_file_patch_counts_and_labels_its_files() {
    // apply_patch names no file in its arguments; its hunks do.
    let patch = applied_call(
        "p",
        "apply_patch",
        r#"{"input":"*** Begin Patch"}"#,
        "Done",
        &[
            ("a.rs", Some("x\nold"), "x\nnew"),
            ("a.rs", Some("p"), "p\nq"),
            ("b.rs", None, "made"),
        ],
        0,
    );
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(patch);
    let view = diffs(Display::Normal, true);
    let rows = shown(&mut transcript, 40, view);
    assert_eq!(
        rows,
        [
            "◆ Edited 2 files +3 −1",
            "  ◆ Apply Patch {\"input\":\"*** Begin Pat…",
            "    ⎿ Added 3 lines, removed 1 line",
            "      a.rs",
            "        x",
            "      - old",
            "      + new",
            "      ⋮",
            "        p",
            "      + q",
            "      b.rs",
            "      + made",
        ]
    );
    // Path rows copy their path; `⋮` and the result row are hidden.
    let copy = transcript.copy_rows(0, rows.len());
    for row in [3, 10] {
        assert!(copy[row].selectable, "{row}");
        assert_eq!(copy[row].start, 6);
    }
    assert_eq!(
        (copy[3].text.as_str(), copy[10].text.as_str()),
        ("a.rs", "b.rs")
    );
    assert!(!copy[2].selectable && !copy[7].selectable);
    assert!(transcript.hit(7, 30).is_none() && transcript.hit(3, 1).is_none());
    // Off, the summary is what it always was: one call, no counts.
    assert_eq!(
        shown(&mut transcript, 40, diffs(Display::Normal, false)),
        ["◆ Edited 1 file"]
    );
}

#[test]
fn a_patch_with_omitted_hunks_falls_back_for_files_and_lines() {
    // Every hunk over the bounds: neither its paths nor its lines count.
    let patch = applied_call(
        "p",
        "apply_patch",
        r#"{"input":"*** Begin Patch"}"#,
        "Done",
        &[("a.rs", None, "x"), ("b.rs", None, "y")],
        1,
    );
    assert_eq!(
        summary_of(patch, diffs(Display::Normal, true)),
        "◆ Edited 1 file"
    );
    // Some hunks kept, one omitted: still the estimate for both.
    let Cell::Tool(mut call) = applied_call(
        "p",
        "apply_patch",
        r#"{"input":"*** Begin Patch"}"#,
        "Done",
        &[("a.rs", None, "x"), ("b.rs", None, "y")],
        0,
    ) else {
        unreachable!()
    };
    call.diff.as_mut().unwrap().omitted = 1;
    assert_eq!(
        summary_of(Cell::Tool(call), diffs(Display::Normal, true)),
        "◆ Edited 1 file"
    );
}

#[test]
fn a_wrapped_diff_line_copies_as_one_line() {
    let long = "alpha beta gamma delta epsilon zeta";
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(edit("e", &[("a.rs", None, long)]));
    let rows = shown(&mut transcript, 24, diffs(Display::Normal, true));
    let copy = transcript.copy_rows(0, rows.len());
    let line: Vec<_> = (3..rows.len()).collect();
    assert!(line.len() > 1, "{rows:#?}");
    let mut text = String::new();
    for &row in &line {
        assert_eq!(copy[row].start, 8, "{row}");
        text.push_str(&copy[row].text);
        if copy[row].soft {
            text.push_str(&copy[row].join);
        }
    }
    assert!(copy[line[0]].soft && !copy[*line.last().unwrap()].soft);
    assert_eq!(text, long);
}

#[test]
fn find_result_for_an_expanded_edit_shares_the_remaining_row_budget() {
    let created: String = (1..=100).map(|n| format!("new {n}\n")).collect();
    let mut output = String::new();
    for n in 0..1000 {
        if n == 20 {
            output.push_str("out 20 E0425 here\n");
        } else {
            output.push_str(&format!("out {n}\n"));
        }
    }
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(applied_call(
        "e",
        "edit",
        r#"{"file_path":"a.rs"}"#,
        &output,
        &[("a.rs", None, created.trim_end())],
        0,
    ));
    transcript.toggle_tool("e".into());
    let m = transcript
        .find_matches("E0425")
        .into_iter()
        .find(|m| m.field == FindField::ToolResult)
        .unwrap();
    let view = View {
        find: Some(m),
        ..diffs(Display::Normal, true)
    };
    let height = transcript.height(60, view);
    let rows: Vec<String> = transcript
        .rows(0, height)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    let diff = rows.iter().filter(|row| row.contains("+ new")).count();
    let out = rows.iter().filter(|row| row.contains("out ")).count();
    assert_eq!(diff, 100);
    assert_eq!(out, 299, "{rows:#?}");
    assert_eq!(1 + diff + out, TOOL_FULL);
    assert!(transcript.find_row(&m).is_some());
    assert!(
        rows.last()
            .unwrap()
            .contains("▴ collapse · truncated at 299 rows of 1000 lines"),
        "{rows:#?}"
    );

    // When the diff exhausts the shared budget, the find match does not
    // bypass it either.
    let created: String = (1..=600).map(|n| format!("new {n}\n")).collect();
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(applied_call(
        "e",
        "edit",
        r#"{"file_path":"a.rs"}"#,
        &output,
        &[("a.rs", None, created.trim_end())],
        0,
    ));
    transcript.toggle_tool("e".into());
    let m = transcript
        .find_matches("E0425")
        .into_iter()
        .find(|m| m.field == FindField::ToolResult)
        .unwrap();
    let view = View {
        find: Some(m),
        ..diffs(Display::Normal, true)
    };
    let height = transcript.height(200, view);
    let rows: Vec<String> = transcript
        .rows(0, height)
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect();
    assert!(!rows.iter().any(|row| row.contains("out ")), "{rows:#?}");
    assert!(transcript.find_row(&m).is_none());
    assert!(
        rows.last().unwrap().contains(
            "▴ collapse · 1000 lines of output not shown: the diff used this call's \
                 400 rows · /diffs off shows it"
        ),
        "{rows:#?}"
    );
}

#[test]
fn an_expanded_edit_shares_one_budget_between_diff_and_output() {
    let created: String = (1..=100).map(|n| format!("new {n}\n")).collect();
    let output: String = (1..=1000).map(|n| format!("out {n}\n")).collect();
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(applied_call(
        "e",
        "edit",
        r#"{"file_path":"a.rs"}"#,
        &output,
        &[("a.rs", None, created.trim_end())],
        0,
    ));
    transcript.toggle_tool("e".into());
    let rows = shown(&mut transcript, 60, diffs(Display::Normal, true));
    let diff = rows.iter().filter(|row| row.contains("+ new")).count();
    let out = rows.iter().filter(|row| row.contains("out ")).count();
    assert_eq!(diff, 100);
    // The result row and the diff's lines come out of the same 400.
    assert_eq!(1 + diff + out, TOOL_FULL);
    // The collapse row reports the output rows actually drawn.
    assert!(
        rows.last()
            .unwrap()
            .contains("▴ collapse · truncated at 299 rows of 1000 lines"),
        "{}",
        rows.last().unwrap()
    );
    // A diff larger than the budget leaves no output rows and says so.
    let created: String = (1..=600).map(|n| format!("new {n}\n")).collect();
    let mut transcript = Transcript::new(4);
    transcript.begin_turn();
    transcript.push(applied_call(
        "e",
        "edit",
        r#"{"file_path":"a.rs"}"#,
        &output,
        &[("a.rs", None, created.trim_end())],
        0,
    ));
    transcript.toggle_tool("e".into());
    let rows = shown(&mut transcript, 60, diffs(Display::Normal, true));
    // Below the summary, header and argument row, before the collapse row.
    let below: Vec<_> = rows[3..rows.len() - 1].to_vec();
    assert_eq!(below.len(), TOOL_FULL, "{}", rows.len());
    assert!(
        below
            .last()
            .unwrap()
            .contains("… diff truncated at 400 rows · +202 lines")
    );
    assert!(!rows.iter().any(|row| row.contains("out ")));
    // No output rows are left: the collapse row says so and how to see it.
    let wide = shown(&mut transcript, 200, diffs(Display::Normal, true));
    assert!(
        wide.last().unwrap().ends_with(
            "▴ collapse · 1000 lines of output not shown: the diff used this call's \
                 400 rows · /diffs off shows it"
        ),
        "{}",
        wide.last().unwrap()
    );
    // Without a diff, a long output keeps its usual wording.
    let rows = shown(&mut transcript, 60, diffs(Display::Normal, false));
    assert!(
        rows.last()
            .unwrap()
            .contains("▴ collapse · truncated at 400 rows of 1000 lines")
    );
}

#[test]
fn mode_switches_rerender_only_cells_whose_presentation_changed() {
    // The palette is part of the cache key: hold it still.
    theme::with_test_palette("tide", || {
        let mut transcript = Transcript::new(8);
        transcript.push(Cell::User("prompt".into()));
        transcript.push(Cell::Assistant("# reply\n\nwith **markdown**".into()));
        transcript.push(tool("t", "bash", Some("1\n2\n3\n4\n5\n6"), false));
        transcript.push(Cell::Thinking("thought\nmore".into()));
        transcript.height(40, view(Display::Normal));
        transcript.renders = 0;
        transcript.height(40, view(Display::Detailed));
        assert_eq!(
            transcript.renders, 2,
            "the call and the thought after it (a run member)"
        );
        transcript.renders = 0;
        transcript.height(
            40,
            View {
                display: Display::Detailed,
                thinking: Thinking::Full,
                find: None,
                diffs: true,
            },
        );
        assert_eq!(transcript.renders, 1, "only the thought");
        transcript.renders = 0;
        transcript.height(41, view(Display::Detailed));
        assert_eq!(transcript.renders, 4, "a width change re-renders all");
    });
}

#[test]
fn a_result_whose_call_was_evicted_is_not_a_new_call() {
    let mut transcript = Transcript::new(4);
    transcript.push(tool("late", "tool", Some("result only"), false));
    assert_eq!(transcript.arrivals(), Arrivals::default());
    transcript.push(tool("fresh", "bash", None, false));
    assert_eq!(transcript.arrivals().tools, 1);
}

#[test]
fn arrivals_count_new_cells_not_updates() {
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Header(Info::default()));
    transcript.push(Cell::User("u".into()));
    transcript.push(Cell::Thinking("t".into()));
    transcript.push(tool("1", "bash", None, false));
    let seen = transcript.arrivals();
    assert_eq!(
        seen,
        Arrivals {
            messages: 1,
            tools: 1
        }
    );
    transcript.update_tool("1", "done", false, None).unwrap();
    transcript.push_todos(Vec::new());
    transcript.push_todos(Vec::new());
    assert!(transcript.arrivals().since(seen) == Arrivals::default());
    transcript.push(Cell::Assistant("a".into()));
    transcript.push(Cell::Error("e".into()));
    transcript.push(tool("2", "bash", None, false));
    // Eviction does not un-count anything.
    assert_eq!(
        transcript.arrivals().since(seen),
        Arrivals {
            messages: 2,
            tools: 1
        }
    );
}

#[test]
fn anchors_resolve_to_the_same_cell_after_a_relayout() {
    let mut transcript = session();
    transcript.height(60, view(Display::Detailed));
    let rows = shown(&mut transcript, 60, view(Display::Detailed));
    let answer = rows
        .iter()
        .position(|row| row.contains("● answer"))
        .unwrap();
    let anchor = transcript.anchor(answer).unwrap();
    transcript.height(60, view(Display::Focus));
    let rows = shown(&mut transcript, 60, view(Display::Focus));
    let row = transcript.row_of(anchor.0, anchor.1).unwrap();
    assert_eq!(rows[row], "● answer", "{rows:#?}");
}

#[test]
fn regrouping_relays_out_only_cells_whose_presentation_changed() {
    let mut transcript = session();
    transcript.height(60, View::default());
    transcript.push(Cell::Notice("later".into()));
    transcript.regroup(View::default());
    let dirty: Vec<_> = transcript.cells.iter().map(|entry| entry.dirty).collect();
    assert_eq!(dirty.iter().filter(|dirty| **dirty).count(), 0, "{dirty:?}");
    // A result on one call changes the run heading and that call only.
    transcript.height(60, View::default());
    transcript.push(tool("z", "bash", None, false));
    transcript.height(60, View::default());
    transcript.toggle_tool("b".into());
    transcript.regroup(View::default());
    let dirty = transcript.cells.iter().filter(|entry| entry.dirty).count();
    assert_eq!(dirty, 1);
}
#[test]
fn budgeted_wrapping_stops_at_the_budget_and_cuts_by_grapheme() {
    // 570 short words fit the column estimate for 400 rows of 10, but
    // the wrapper must stop at the budget rather than wrap them all.
    let words = vec!["abcdef"; 570].join(" ");
    let (rows, more) =
        crate::wrap::wrap_rows_limited(&[Span::raw(words.clone())], 10, &[], &[], 400);
    assert_eq!((rows.len(), more), (400, true));
    let (rows, more) = crate::wrap::wrap_rows_limited(&[Span::raw(words)], 10, &[], &[], 600);
    assert_eq!((rows.len(), more), (570, false));
    // Joined emoji are measured as the graphemes the terminal draws.
    let family = "👨\u{200d}👩\u{200d}👧";
    assert_eq!(family.width(), 2);
    let line = family.repeat(10);
    let mut content = RenderedContent::new();
    let cut = push_lines_budgeted(
        &mut content,
        [line.as_str()],
        ratatui::style::Style::default(),
        24,
        Span::raw("  │ "),
        Span::raw("  │ "),
        1,
    );
    assert!(!cut);
    assert_eq!(content.lines.len(), 1);
    assert_eq!(content.copy[0].text, line);
}
fn call(id: &str, name: &str, arguments: &str, output: Option<&str>, error: bool) -> Cell {
    Cell::Tool(Tool {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
        output: output.map(str::to_owned),
        error,
        diff: None,
    })
}

#[test]
fn summaries_use_claude_code_verbs_per_kind() {
    let mut transcript = Transcript::new(32);
    transcript.begin_turn();
    for cell in [
        call("1", "read_file", r#"{"path":"a.rs"}"#, Some("1"), false),
        call("2", "read_file", r#"{"path":"a.rs"}"#, Some("1"), false),
        call("3", "read_file", r#"{"path":"b.rs"}"#, Some("1"), false),
        call("4", "grep", r#"{"pattern":"x"}"#, Some(""), false),
        call("5", "list_directory", r#"{"path":"src"}"#, Some("a"), false),
        call(
            "6",
            "str_replace_editor",
            r#"{"path":"a.rs","old_str":"a","new_str":"a\nb"}"#,
            Some("ok"),
            false,
        ),
        call("7", "mcp__slack__post", "{}", Some("ok"), false),
        call("8", "mcp__slack__read", "{}", Some("ok"), false),
        call("9", "task", "{}", Some("ok"), false),
        call("10", "fetch_url", "{}", Some("ok"), false),
        call("11", "bash", r#"{"command":"make"}"#, Some("boom"), true),
    ] {
        transcript.push(cell);
    }
    let rows = shown(&mut transcript, 200, View::default());
    assert_eq!(
        rows[0],
        "● Edited 1 file +2 −1, searched for 1 pattern, read 2 files, listed 1 directory, \
             called slack 2 times, ran 1 agent, called 1 tool, ran 1 shell command · 1 failed"
    );
    // No total count of calls, ever.
    assert!(
        !rows.iter().any(|row| row.contains("tool calls")),
        "{rows:#?}"
    );
    // The failure stays listed under the folded summary.
    assert_eq!(rows[1..], ["  ❯ Bash make", "    ⎿ boom"]);
    // While the turn runs but every call has finished, the row stays in
    // past tense and the hint marks the latest call done.
    transcript.set_live(true);
    let rows = shown(&mut transcript, 200, View::default());
    assert!(rows[0].starts_with("● Edited 1 file +2 −1, searched for 1 pattern"));
    assert!(!rows[0].contains('…'), "{rows:#?}");
    // The latest call failed: its hint carries the failure mark.
    assert_eq!(rows.last().unwrap(), "  ⎿ ✗ make");
    // Only the kind with a running call reads in present tense.
    transcript.push(call(
        "12",
        "bash",
        r#"{"command":"cargo build"}"#,
        None,
        false,
    ));
    let rows = shown(&mut transcript, 200, View::default());
    assert!(rows[0].starts_with("● Edited 1 file +2 −1, searched for 1 pattern"));
    assert!(
        rows[0].contains("running 2 shell commands… · 1 failed"),
        "{rows:#?}"
    );
    assert_eq!(rows.last().unwrap(), "  ⎿ cargo build");
}

#[test]
fn a_new_call_never_moves_the_rows_above_it() {
    // Every call is a run from the start; the run is one summary row
    // plus one hint row while live, so later calls only rewrite words.
    for display in [Display::Focus, Display::Normal] {
        let mut transcript = Transcript::new(64);
        transcript.begin_turn();
        transcript.set_live(true);
        transcript.push(Cell::User("prompt".into()));
        let mut previous: Option<Vec<String>> = None;
        for n in 0..6 {
            let id = n.to_string();
            transcript.push(call(
                &id,
                "bash",
                r#"{"command":"cargo test"}"#,
                None,
                false,
            ));
            let running = shown(&mut transcript, 60, view(display));
            transcript
                .update_tool(&id, "one\ntwo\nthree\nfour\nfive", false, None)
                .unwrap();
            transcript.push(Cell::Thinking(format!("next step {n}\nmore").into()));
            let thought = shown(&mut transcript, 60, view(display));
            for rows in [&running, &thought] {
                assert_eq!(rows.len(), 4, "{display:?} {n}: {rows:#?}");
                assert_eq!(rows[..2], [" › prompt".to_owned(), String::new()]);
                if let Some(previous) = &previous {
                    assert_eq!(rows.len(), previous.len(), "{display:?} {n}");
                }
            }
            assert_eq!(running[3], "  ⎿ cargo test");
            assert_eq!(thought[3], format!("  ⎿ ✻ next step {n}"));
            previous = Some(thought);
        }
    }
}

#[test]
fn display_modes_change_presentation_only() {
    let mut transcript = session();
    let cells = |transcript: &Transcript| {
        transcript
            .cells()
            .map(|cell| match cell {
                Cell::Tool(tool) => format!("tool:{}:{:?}", tool.id, tool.output),
                Cell::User(text) | Cell::Assistant(text) => text.clone(),
                Cell::Thinking(thought) => thought.text.clone(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
    };
    let before = cells(&transcript);
    let normal = shown(&mut transcript, 60, view(Display::Normal));
    let focus = shown(&mut transcript, 60, view(Display::Focus));
    let detailed = shown(&mut transcript, 60, view(Display::Detailed));
    let summary = "● Searched for 1 pattern, read 2 files";
    assert_eq!(
        normal,
        [
            " › prompt",
            "",
            "✻ plan the reads …",
            "",
            summary,
            "",
            "● answer"
        ]
    );
    assert_eq!(focus, normal);
    assert_eq!(
        detailed[4..],
        [
            summary,
            "  ◇ Read File a.txt",
            "    ⎿ a1",
            "      a2",
            "      a3",
            "      a4",
            "      a5",
            "      a6",
            "  ✻ between calls …",
            "  ◇ Read File b.txt",
            "    ⎿ b1",
            "  ⌕ Grep c.txt",
            "    ⎿ no output",
            "",
            "● answer",
        ]
    );
    // Switching back reproduces the same rows; nothing was mutated.
    assert_eq!(shown(&mut transcript, 60, view(Display::Normal)), normal);
    assert_eq!(cells(&transcript), before);
}

#[test]
fn focus_folds_a_turns_interim_replies_into_one_run() {
    let mut transcript = Transcript::new(32);
    transcript.begin_turn();
    transcript.push(Cell::User("go".into()));
    transcript.push(call("1", "bash", r#"{"command":"a"}"#, Some("ok"), false));
    transcript.push(Cell::Assistant("Now the tests.".into()));
    transcript.push(call("2", "bash", r#"{"command":"b"}"#, Some("ok"), false));
    transcript.push(Cell::Assistant("All done.".into()));
    let focus = shown(&mut transcript, 60, view(Display::Focus));
    assert_eq!(
        focus,
        [" › go", "", "❯ Ran 2 shell commands", "", "● All done."]
    );
    let normal = shown(&mut transcript, 60, view(Display::Normal));
    assert_eq!(
        normal,
        [
            " › go",
            "",
            "❯ Ran 1 shell command",
            "",
            "● Now the tests.",
            "",
            "❯ Ran 1 shell command",
            "",
            "● All done."
        ]
    );
}

fn subagent(name: &str, label: Option<&str>) -> Cell {
    Cell::SubagentStarted {
        child: name.into(),
        model: None,
        name: name.into(),
        label: label.map(str::to_owned),
    }
}

fn settled(summary: &str, outcome: SubagentOutcome) -> Cell {
    Cell::SubagentSettled {
        summary: summary.into(),
        outcome,
    }
}

#[test]
fn subagent_cells_stand_apart_and_copy_with_their_mark() {
    theme::with_test_palette("tide", || {
        let mut transcript = Transcript::new(16);
        transcript.push(Cell::User("go".into()));
        transcript.push(subagent(
            "docs-side-panel",
            Some("Implement side inspection panel"),
        ));
        transcript.push(subagent("agent-1", None));
        transcript.push(settled("agent-1 finished.", SubagentOutcome::Completed));
        let rows = shown(&mut transcript, 80, view(Display::Normal));
        assert_eq!(
            rows,
            [
                " › go",
                "",
                "◈ Subagent docs-side-panel · Implement side inspection panel",
                "",
                "◈ Subagent agent-1",
                "",
                "◈ agent-1 finished.",
            ]
        );
        let copy = transcript.copy_rows(2, 5);
        assert_eq!(
            copy[0].text,
            "◈ Subagent docs-side-panel · Implement side inspection panel"
        );
        assert_eq!(copy[0].start, 0);
        assert_eq!(copy[2].text, "◈ Subagent agent-1");
        assert_eq!(copy[4].text, "◈ agent-1 finished.");
        // Theme roles: the heading is bold accent, the label body text.
        let t = theme::get();
        let lines = transcript.lines_in(80, view(Display::Normal));
        let style_of = |row: usize, text: &str| {
            lines[row]
                .spans
                .iter()
                .find(|span| span.content.contains(text))
                .map(|span| span.style)
        };
        let heading = Some(t.accent().add_modifier(Modifier::BOLD));
        assert_eq!(style_of(2, "◈ Subagent docs-side-panel"), heading);
        assert_eq!(style_of(2, "Implement"), Some(t.text()));
        assert_eq!(style_of(6, "finished"), Some(t.text()));
    });
}

#[test]
fn a_subagent_names_its_model_as_soon_as_it_is_known() {
    theme::with_test_palette("tide", || {
        let mut transcript = Transcript::new(16);
        transcript.push(subagent("agent-1", Some("Check PR readiness")));
        transcript.push(subagent("agent-2", None));
        shown(&mut transcript, 80, view(Display::Normal));
        transcript.set_subagent_model("agent-1", "GPT-6 Luna".into());
        transcript.set_subagent_model("agent-2", "Gemini 4 Neon".into());
        transcript.set_subagent_model("unknown", "Other".into());
        assert_eq!(
            shown(&mut transcript, 80, view(Display::Normal)),
            [
                "◈ Subagent agent-1 · GPT-6 Luna · Check PR readiness",
                "",
                "◈ Subagent agent-2 · Gemini 4 Neon",
            ]
        );
        assert_eq!(
            transcript.copy_rows(0, 1)[0].text,
            "◈ Subagent agent-1 · GPT-6 Luna · Check PR readiness"
        );
        assert_eq!(
            shown(&mut transcript, 20, view(Display::Normal))[..3],
            [
                "◈ Subagent agent-1",
                "  GPT-6 Luna · Check",
                "  PR readiness"
            ]
        );
    });
}

#[test]
fn settlement_marks_follow_the_recorded_outcome() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        for (outcome, colour) in [
            (SubagentOutcome::Completed, t.fg(t.good)),
            (SubagentOutcome::Failed, t.fg(t.bad)),
            (SubagentOutcome::Stopped, t.fg(t.warn)),
            // No recorded outcome: neutral, never success.
            (SubagentOutcome::Unknown, t.subdued()),
        ] {
            let mut transcript = Transcript::new(4);
            transcript.push(settled("agent-1 ended.", outcome));
            let lines = transcript.lines_in(40, view(Display::Normal));
            assert_eq!(
                lines[0].spans[0].style,
                colour.add_modifier(Modifier::BOLD),
                "{outcome:?}"
            );
        }
    });
}

#[test]
fn settlements_continue_lines_and_survive_an_empty_summary() {
    let mut transcript = Transcript::new(4);
    transcript.push(settled(
        "agent-1 finished.\nIts closing message follows",
        SubagentOutcome::Completed,
    ));
    transcript.push(settled("  ", SubagentOutcome::Unknown));
    let rows = shown(&mut transcript, 20, view(Display::Normal));
    assert_eq!(
        rows,
        [
            "◈ agent-1 finished.",
            "  Its closing",
            "  message follows",
            "",
            "◈ Subagent settled.",
        ]
    );
    let copy = transcript.copy_rows(0, 3);
    assert_eq!(copy[0].text, "◈ agent-1 finished.");
    assert_eq!((copy[1].text.as_str(), copy[1].start), ("Its closing", 2));
}

#[test]
fn subagent_cells_stay_bold_in_plain() {
    theme::with_test_palette("plain", || {
        let mut transcript = Transcript::new(16);
        transcript.push(subagent("agent-1", Some("probe")));
        transcript.push(settled("agent-1 finished.", SubagentOutcome::Completed));
        let lines = transcript.lines_in(60, view(Display::Normal));
        let bold = |row: usize, text: &str| {
            lines[row].spans.iter().any(|span| {
                span.content.contains(text) && span.style.add_modifier.contains(Modifier::BOLD)
            })
        };
        assert!(bold(0, "◈ Subagent agent-1"), "{lines:?}");
        assert!(!bold(0, "probe"), "{lines:?}");
        assert!(bold(2, "◈"), "{lines:?}");
        assert!(!bold(2, "finished"), "{lines:?}");
        assert_eq!(lines[0].to_string(), "◈ Subagent agent-1 · probe");
        assert_eq!(lines[2].to_string(), "◈ agent-1 finished.");
    });
}

#[test]
fn subagent_labels_wrap_under_the_name() {
    let mut transcript = Transcript::new(16);
    transcript.push(subagent(
        "docs-side-panel",
        Some("Implement the side inspection panel with keyboard navigation"),
    ));
    let rows = shown(&mut transcript, 40, view(Display::Normal));
    assert_eq!(
        rows,
        [
            "◈ Subagent docs-side-panel · Implement",
            "           the side inspection panel",
            "           with keyboard navigation",
        ]
    );
    // Copy joins the wrapped label back into one line.
    let copy = transcript.copy_rows(0, 3);
    assert!(copy[0].soft && copy[1].soft && !copy[2].soft, "{copy:#?}");
    assert_eq!(copy[1].start, "◈ Subagent ".width());
}

#[test]
fn truncation_never_leaves_a_space_before_the_ellipsis() {
    // Cut right after "Subagent " (12 columns) or after the mark (3).
    let mut transcript = Transcript::new(4);
    transcript.push(subagent("agent-1", None));
    assert_eq!(
        shown(&mut transcript, 12, view(Display::Normal)),
        ["◈ Subagent…"]
    );
    assert_eq!(shown(&mut transcript, 3, view(Display::Normal)), ["◈…"]);
    assert_eq!(truncate("a b c", 3), "a…");
    // At widths 1–2 a multiline settlement keeps only its first line.
    let mut transcript = Transcript::new(4);
    transcript.push(settled("done\nmore", SubagentOutcome::Completed));
    assert_eq!(shown(&mut transcript, 2, view(Display::Normal)), ["◈…"]);
    for width in 1..=30 {
        let mut transcript = Transcript::new(4);
        transcript.push(subagent("agent one two", None));
        transcript.push(settled(
            "agent one finished it all",
            SubagentOutcome::Completed,
        ));
        for row in shown(&mut transcript, width, view(Display::Normal)) {
            assert!(!row.contains(" …"), "{width}: {row:?}");
        }
    }
}

#[test]
fn subagent_names_truncate_instead_of_wrapping() {
    let mut transcript = Transcript::new(16);
    transcript.push(subagent("docs-side-inspection-panel", Some("Implement it")));
    transcript.push(subagent("", None));
    assert_eq!(
        shown(&mut transcript, 24, view(Display::Normal)),
        [
            "◈ Subagent docs-side-in…",
            "  Implement it",
            "",
            "◈ Subagent",
        ]
    );
    assert_eq!(
        transcript.copy_rows(0, 1)[0].text,
        "◈ Subagent docs-side-in…"
    );
    for width in 1..=30 {
        let mut transcript = Transcript::new(16);
        transcript.push(subagent(
            "a-very-long-subagent-name-without-spaces",
            Some("label with words"),
        ));
        transcript.push(subagent("", None));
        transcript.push(settled(
            "a long settlement summary",
            SubagentOutcome::Completed,
        ));
        transcript.push(Cell::Notice("a notice".into()));
        let lines = transcript.lines_in(width, view(Display::Normal));
        for line in &lines {
            assert!(line.width() <= width, "{width}: {line}");
        }
        let first = lines[0].to_string();
        assert!(first.starts_with('◈') || first == "…", "{width}: {first}");
        if width > "◈ Subagent a".width() {
            assert!(
                first.starts_with("◈ Subagent a") && first.ends_with('…'),
                "{first}"
            );
        }
    }
}

#[test]
fn subagent_cells_break_runs_in_focus() {
    for breaker in [
        subagent("s", None),
        settled("s finished.", SubagentOutcome::Completed),
    ] {
        let mut transcript = Transcript::new(16);
        transcript.push(tool("1", "bash", Some("x"), false));
        transcript.push(Cell::Assistant("interim".into()));
        transcript.push(breaker);
        transcript.push(tool("2", "bash", Some("y"), false));
        let rows = shown(&mut transcript, 50, view(Display::Focus));
        let summaries = rows.iter().filter(|row| row.starts_with("❯ Ran")).count();
        assert_eq!(summaries, 2, "{rows:#?}");
    }
}

#[test]
fn runs_stop_at_every_semantic_boundary() {
    let breakers = [
        Cell::User("u".into()),
        Cell::Assistant("a".into()),
        Cell::Notice("n".into()),
        subagent("s", None),
        settled("s finished.", SubagentOutcome::Completed),
        Cell::Error("e".into()),
        Cell::Todos(Vec::new()),
    ];
    let summaries = |rows: &[String]| rows.iter().filter(|row| row.starts_with("❯ Ran")).count();
    for breaker in breakers {
        let mut transcript = Transcript::new(16);
        transcript.push(tool("1", "bash", Some("x"), false));
        transcript.push(breaker);
        transcript.push(tool("2", "bash", Some("y"), false));
        let rows = shown(&mut transcript, 50, view(Display::Normal));
        assert_eq!(summaries(&rows), 2, "{rows:#?}");
    }
    // A new turn ends a run even with nothing between the calls.
    let mut transcript = Transcript::new(16);
    transcript.begin_turn();
    transcript.push(tool("1", "bash", Some("x"), false));
    transcript.begin_turn();
    transcript.push(tool("2", "bash", Some("y"), false));
    let rows = shown(&mut transcript, 50, view(Display::Normal));
    assert_eq!(summaries(&rows), 2, "{rows:#?}");
    // Reasoning before the first call stays out; after it, it folds in.
    let mut transcript = Transcript::new(16);
    transcript.push(Cell::Thinking("before".into()));
    transcript.push(tool("1", "bash", Some("x"), false));
    transcript.push(Cell::Thinking("after".into()));
    transcript.push(tool("2", "bash", Some("y"), false));
    let rows = shown(&mut transcript, 50, view(Display::Normal));
    assert_eq!(
        rows,
        ["✻ before", "", "❯ Ran 2 shell commands"],
        "{rows:#?}"
    );
}

#[test]
fn runs_and_calls_open_independently_and_survive_mode_switches() {
    let mut transcript = session();
    shown(&mut transcript, 60, view(Display::Normal));
    let (lead, toggle) = transcript.hit(4, 30).expect("summary target");
    assert_eq!(toggle, Toggle::Group);
    assert!(transcript.toggle(lead, Toggle::Group));
    let rows = shown(&mut transcript, 60, view(Display::Normal));
    // Opened in Normal: one line per call, with its one-line result.
    assert_eq!(
        rows[4..10],
        [
            "● Searched for 1 pattern, read 2 files",
            "  ◇ Read File a.txt",
            "    ⎿ Read 6 lines",
            "  ✻ between calls …",
            "  ◇ Read File b.txt",
            "    ⎿ Read 1 line",
        ]
    );
    // An explicit choice outlives a mode switch.
    let rows = shown(&mut transcript, 60, view(Display::Focus));
    assert!(
        rows.iter().any(|row| row.contains("Read File a.txt")),
        "{rows:#?}"
    );
    transcript.toggle(lead, Toggle::Group);
    let rows = shown(&mut transcript, 60, view(Display::Detailed));
    assert!(
        !rows.iter().any(|row| row.contains("Read File a.txt")),
        "{rows:#?}"
    );

    // Expanding a call inside a folded run shows that call only, with
    // its arguments and a way back.
    transcript.toggle_tool("b".into());
    let rows = shown(&mut transcript, 60, view(Display::Detailed));
    assert!(rows.contains(&"    ┆ path: b.txt".to_owned()), "{rows:#?}");
    assert!(
        rows.contains(&"      ▴ collapse · 1 line".to_owned()),
        "{rows:#?}"
    );
    assert!(!rows.iter().any(|row| row.contains("a.txt")), "{rows:#?}");
    // One tool output is expanded at a time.
    transcript.toggle_tool("a".into());
    let expanded: Vec<_> = transcript
        .tool_outputs()
        .filter(|(_, expanded)| *expanded)
        .map(|(tool, _)| tool.id.clone())
        .collect();
    assert_eq!(expanded, ["a"]);
    transcript.toggle_tool("a".into());
    assert!(transcript.tool_outputs().all(|(_, expanded)| !expanded));
}

#[test]
fn click_targets_never_cover_copyable_text() {
    for display in [Display::Normal, Display::Detailed] {
        let mut transcript = session();
        transcript.push(tool("x", "bash", Some("e1\ne2"), true));
        let height = transcript.height(60, view(display));
        let copy = transcript.copy_rows(0, height);
        let mut targets = 0;
        for (row, row_copy) in copy.iter().enumerate() {
            for col in 0..60 {
                if transcript.hit(row, col).is_some() {
                    targets += 1;
                    assert!(
                        !row_copy.selectable || col < row_copy.start,
                        "{display:?} row {row} col {col} is copy text"
                    );
                    assert!(
                        crate::select::word_at(&copy, crate::select::Point { row, col }).is_none(),
                        "{display:?} row {row} col {col} starts a word copy"
                    );
                }
            }
        }
        assert!(targets > 0);
    }
    // A "+N lines" row expands its call.
    let mut lone = Transcript::new(4);
    lone.push(tool("x", "bash", Some("1\n2\n3\n4\n5\n6\n7\n8\n9"), false));
    let rows = shown(&mut lone, 40, view(Display::Detailed));
    let more = rows
        .iter()
        .position(|row| row.contains("… +1 line · click to expand"))
        .unwrap();
    let (id, toggle) = lone.hit(more, 20).unwrap();
    assert_eq!(toggle, Toggle::Expand);
    lone.toggle(id, toggle);
    let rows = shown(&mut lone, 40, view(Display::Detailed));
    assert!(rows.iter().any(|row| row.ends_with(" 9")), "{rows:#?}");
}

#[test]
fn a_separator_anchor_stays_a_separator_after_expansion() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Notice("one row".into()));
    transcript.push(tool("t", "bash", Some("1\n2\n3\n4\n5\n6"), false));
    let rows = shown(&mut transcript, 40, View::default());
    assert_eq!(
        (rows[1].as_str(), rows[2].as_str()),
        ("", "❯ Ran 1 shell command")
    );
    let anchor = transcript.anchor(1).unwrap();
    assert_eq!(anchor.1, -2);
    transcript.toggle_tool("t".into());
    let rows = shown(&mut transcript, 40, View::default());
    assert_eq!(transcript.row_of(anchor.0, anchor.1), Some(1));
    assert_eq!(rows[2], "❯ Ran 1 shell command", "{rows:#?}");
    assert_eq!(rows[3], "  ❯ Bash t.txt", "{rows:#?}");
}

#[test]
fn a_summary_keeps_its_anchor_when_the_run_opens_or_folds() {
    let mut transcript = Transcript::new(16);
    transcript.push(Cell::Notice("above".into()));
    for id in 0..6 {
        transcript.push(tool(&id.to_string(), "bash", Some("ok"), false));
    }
    let rows = shown(&mut transcript, 40, View::default());
    assert_eq!(rows, ["· above", "", "❯ Ran 6 shell commands"]);
    let summary = transcript.anchor(2).unwrap();
    let separator = transcript.anchor(1).unwrap();
    assert_eq!((summary.1, separator.1), (-1, -2));
    let (lead, _) = transcript.hit(2, 0).unwrap();
    for open in [true, false] {
        transcript.toggle(lead, Toggle::Group);
        let rows = shown(&mut transcript, 40, View::default());
        assert_eq!(rows.len() > 3, open, "{rows:#?}");
        assert_eq!(
            transcript.row_of(summary.0, summary.1),
            Some(2),
            "{rows:#?}"
        );
        assert_eq!(transcript.row_of(separator.0, separator.1), Some(1));
    }
}

#[test]
fn eviction_of_a_runs_first_call_keeps_the_reader_on_the_same_cell() {
    // An open run (Detailed) of six calls loses its first call: the next
    // call draws the summary, and the notice below stays in place.
    let mut transcript = Transcript::new(7);
    for id in 0..6 {
        let output = format!("{id}-out");
        transcript.push(tool(&id.to_string(), "bash", Some(&output), false));
    }
    transcript.push(Cell::Notice("first notice".into()));
    let before = shown(&mut transcript, 40, view(Display::Detailed));
    let notice = before
        .iter()
        .position(|row| row == "· first notice")
        .unwrap();
    transcript.push(Cell::Notice("second notice".into()));
    transcript.take_evicted_rows();
    let after = shown(&mut transcript, 40, view(Display::Detailed));
    let relocation = transcript.take_relocation().unwrap();
    let now = relocation.relocate(&transcript, relocation.shifted_row(notice), after.len());
    assert_eq!(after[now], "· first notice", "{after:#?}");
    assert!(after[0].starts_with("❯ Ran 5 shell commands"), "{after:#?}");
    assert!(transcript.take_relocation().is_none());
}
#[test]
fn a_run_of_one_kind_leads_with_that_kinds_icon() {
    for (names, icon) in [
        (&["read_file", "read_file"][..], "◇"),
        (&["edit_file"], "◆"),
        (&["grep"], "⌕"),
        (&["list_dir"], "⌕"),
        (&["bash", "bash"], "❯"),
        (&["task"], "◈"),
        (&["web_fetch"], "❯"),
        (&["read_file", "bash"], "●"),
    ] {
        let mut transcript = Transcript::new(16);
        for (index, name) in names.iter().enumerate() {
            transcript.push(tool(&index.to_string(), name, Some("ok"), false));
        }
        transcript.height(80, view(Display::Normal));
        let row = transcript.rows(0, 1)[0].to_string();
        assert!(row.starts_with(&format!("{icon} ")), "{names:?}: {row}");
    }
}

#[test]
fn failed_edits_and_mcp_servers_are_summarized_faithfully() {
    let mut transcript = Transcript::new(16);
    let edit = |id: &str, error: bool| {
        call(
            id,
            "edit_file",
            r#"{"path":"a.rs","old_string":"a","new_string":"b\nc"}"#,
            Some("x"),
            error,
        )
    };
    transcript.push(edit("1", true));
    transcript.push(call("2", "mcp__slack__post", "{}", Some("ok"), false));
    transcript.push(call("3", "mcp__github__issue", "{}", Some("ok"), false));
    transcript.push(call("4", "mcp__slack__read", "{}", Some("ok"), false));
    let rows = shown(&mut transcript, 200, View::default());
    // The failed edit changed nothing: no "edited", no +/− lines.
    assert_eq!(rows[0], "❯ Called slack and github 3 times · 1 failed");
    transcript.push(edit("5", false));
    let rows = shown(&mut transcript, 200, View::default());
    assert_eq!(
        rows[0],
        "● Edited 1 file +2 −1, called slack and github 3 times · 1 failed"
    );
}

#[test]
fn a_call_without_a_result_after_its_turn_is_not_running() {
    let mut transcript = Transcript::new(8);
    transcript.set_live(true);
    transcript.push(call("1", "bash", r#"{"command":"sleep"}"#, None, false));
    let rows = shown(&mut transcript, 60, view(Display::Detailed));
    assert_eq!(
        rows,
        [
            "❯ Running 1 shell command…",
            "  ❯ Bash sleep",
            "    ⎿ running…",
            "  ⎿ sleep"
        ]
    );
    // The turn ended (interrupted): the call never reported a result.
    transcript.set_live(false);
    let rows = shown(&mut transcript, 60, view(Display::Detailed));
    assert_eq!(
        rows,
        [
            "❯ Ran 1 shell command",
            "  ❯ Bash sleep",
            "    ⎿ no result recorded"
        ]
    );
}

#[test]
fn failed_latest_call_hints_use_a_failed_marker_and_style() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        for (error, mark) in [(false, "✓"), (true, "✗")] {
            let mut transcript = Transcript::new(8);
            transcript.set_live(true);
            transcript.push(call(
                "1",
                "bash",
                r#"{"command":"make"}"#,
                Some("boom"),
                error,
            ));
            let height = transcript.height(60, View::default());
            let lines = transcript.rows(0, height);
            let rows: Vec<String> = lines
                .iter()
                .map(|line| line.to_string().trim_end().to_owned())
                .collect();
            assert_eq!(rows[height - 1], format!("  ⎿ {mark} make"), "{rows:#?}");
            let marker = lines[height - 1]
                .spans
                .iter()
                .find(|span| span.content == format!("{mark} "))
                .unwrap();
            let expected = if error { t.fg(t.bad) } else { t.fg(t.good) };
            assert_eq!(marker.style.fg, expected.fg);
            if error {
                assert!(
                    rows[0].ends_with("· 1 failed"),
                    "summary still counts the failure: {rows:#?}"
                );
            }
        }
    });
}

#[test]
fn live_summary_dot_is_subdued_and_pulses_between_calls() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let mut transcript = Transcript::new(16);
        transcript.set_live(true);
        transcript.push(call(
            "1",
            "bash",
            r#"{"command":"make"}"#,
            Some("ok"),
            false,
        ));
        let height = transcript.height(60, view(Display::Normal));
        let lines = transcript.rows(0, height);
        assert_eq!(summary_dot_style(&lines).unwrap().fg, t.subdued().fg);
        assert_eq!(transcript.pulses(0, height), [Pulse { row: 0, span: 0 }]);

        // A failure while the turn is live keeps the dot subdued and the
        // pulse marker present; only the historical suffix is red.
        transcript.push(call(
            "2",
            "bash",
            r#"{"command":"make"}"#,
            Some("boom"),
            true,
        ));
        let height = transcript.height(60, view(Display::Normal));
        let lines = transcript.rows(0, height);
        let rows: Vec<String> = lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        assert_eq!(summary_dot_style(&lines).unwrap().fg, t.subdued().fg);
        assert_eq!(failure_suffix_style(&lines).unwrap().fg, t.fg(t.bad).fg);
        assert!(rows[0].ends_with("· 1 failed"), "{rows:#?}");
        assert_eq!(transcript.pulses(0, height), [Pulse { row: 0, span: 0 }]);

        // A following success keeps the live dot subdued and the
        // failure count red. Once the turn settles the dot follows the
        // last result-bearing call and turns green.
        transcript.push(call(
            "3",
            "bash",
            r#"{"command":"make"}"#,
            Some("ok"),
            false,
        ));
        let height = transcript.height(60, view(Display::Normal));
        let lines = transcript.rows(0, height);
        assert_eq!(summary_dot_style(&lines).unwrap().fg, t.subdued().fg);
        assert_eq!(failure_suffix_style(&lines).unwrap().fg, t.fg(t.bad).fg);
        assert_eq!(transcript.pulses(0, height), [Pulse { row: 0, span: 0 }]);
        transcript.set_live(false);
        let height = transcript.height(60, view(Display::Normal));
        let lines = transcript.rows(0, height);
        let rows: Vec<String> = lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        assert_eq!(summary_dot_style(&lines).unwrap().fg, t.fg(t.good).fg);
        assert_eq!(failure_suffix_style(&lines).unwrap().fg, t.fg(t.bad).fg);
        assert!(rows[0].ends_with("· 1 failed"), "{rows:#?}");
        assert!(transcript.pulses(0, height).is_empty());
    });
}

#[test]
fn settled_summary_dot_uses_last_result_bearing_call() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let outcome = |cells: Vec<Cell>| {
            let mut transcript = Transcript::new(16);
            for cell in cells {
                transcript.push(cell);
            }
            let height = transcript.height(120, view(Display::Normal));
            let lines = transcript.rows(0, height);
            let rows: Vec<String> = lines
                .iter()
                .map(|line| line.to_string().trim_end().to_owned())
                .collect();
            (
                summary_dot_style(&lines).unwrap().fg,
                rows,
                failure_suffix_fg(&lines),
            )
        };
        let bash = |id: &str, output: Option<&str>, error: bool| {
            call(id, "bash", r#"{"command":"make"}"#, output, error)
        };

        let (dot, rows, suffix) = outcome(vec![bash("1", Some("ok"), false)]);
        assert_eq!(dot, t.fg(t.good).fg, "{rows:#?}");
        assert!(suffix.is_none());

        let (dot, rows, suffix) = outcome(vec![bash("1", Some("boom"), true)]);
        assert_eq!(dot, t.fg(t.bad).fg, "{rows:#?}");
        assert!(rows[0].ends_with("· 1 failed"), "{rows:#?}");
        assert_eq!(suffix, t.fg(t.bad).fg);

        // Failure followed by success: green dot, historical failure suffix.
        let (dot, rows, suffix) = outcome(vec![
            bash("1", Some("boom"), true),
            bash("2", Some("ok"), false),
        ]);
        assert_eq!(dot, t.fg(t.good).fg, "{rows:#?}");
        assert!(rows[0].ends_with("· 1 failed"), "{rows:#?}");
        assert_eq!(suffix, t.fg(t.bad).fg);

        // Failure, success, failure: the last result-bearing call failed.
        let (dot, rows, suffix) = outcome(vec![
            bash("1", Some("boom"), true),
            bash("2", Some("ok"), false),
            bash("3", Some("boom"), true),
        ]);
        assert_eq!(dot, t.fg(t.bad).fg, "{rows:#?}");
        assert!(rows[0].ends_with("· 2 failed"), "{rows:#?}");
        assert_eq!(suffix, t.fg(t.bad).fg);

        // A settled call with no recorded result is unresolved, not green.
        let (dot, rows, suffix) = outcome(vec![bash("1", None, false)]);
        assert_eq!(dot, t.subdued().fg, "{rows:#?}");
        assert!(suffix.is_none());
        assert!(rows[0].starts_with("❯ Ran 1 shell command"), "{rows:#?}");

        // A success followed by a call with no recorded result is also
        // unresolved; an intervening failure stays in the suffix.
        let (dot, rows, _) = outcome(vec![bash("1", Some("ok"), false), bash("2", None, false)]);
        assert_eq!(dot, t.subdued().fg, "{rows:#?}");
        let (dot, rows, suffix) =
            outcome(vec![bash("1", Some("boom"), true), bash("2", None, false)]);
        assert_eq!(dot, t.subdued().fg, "{rows:#?}");
        assert!(rows[0].ends_with("· 1 failed"), "{rows:#?}");
        assert_eq!(suffix, t.fg(t.bad).fg);

        // Any missing result overrides even a later success or failure:
        // the run mirrors a missing result even when later calls returned.
        let (dot, rows, suffix) =
            outcome(vec![bash("1", None, false), bash("2", Some("ok"), false)]);
        assert_eq!(dot, t.subdued().fg, "{rows:#?}");
        assert!(suffix.is_none());
        assert!(rows[0].starts_with("❯ Ran 2 shell commands"), "{rows:#?}");
        let (dot, rows, suffix) =
            outcome(vec![bash("1", None, false), bash("2", Some("boom"), true)]);
        assert_eq!(dot, t.subdued().fg, "{rows:#?}");
        assert!(rows[0].ends_with("· 1 failed"), "{rows:#?}");
        assert_eq!(suffix, t.fg(t.bad).fg);
    });
}

#[test]
fn only_a_live_tail_runs_summary_dot_pulses() {
    theme::with_test_palette("tide", || {
        let t = theme::get();
        let mut transcript = Transcript::new(8);
        transcript.set_live(true);
        transcript.push(call(
            "1",
            "bash",
            r#"{"command":"make"}"#,
            Some("boom"),
            true,
        ));
        transcript.begin_turn();
        transcript.push(Cell::User("next".into()));
        transcript.push(call("2", "bash", r#"{"command":"make"}"#, None, false));
        let height = transcript.height(60, view(Display::Normal));
        let lines = transcript.rows(0, height);
        let texts: Vec<String> = lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        let old = texts
            .iter()
            .position(|row| row.starts_with("❯ Ran 1 shell command"))
            .unwrap();
        let live = texts
            .iter()
            .position(|row| row.starts_with("❯ Running 1 shell command"))
            .unwrap();
        assert_eq!(lines[old].spans[0].style.fg, t.fg(t.bad).fg);
        assert_eq!(lines[live].spans[0].style.fg, t.subdued().fg);
        let pulses = transcript.pulses(0, height);
        assert!(!pulses.iter().any(|pulse| pulse.row == old), "{pulses:?}");
        assert!(
            pulses
                .iter()
                .any(|pulse| pulse.row == live && pulse.span == 0),
            "{pulses:?}"
        );
    });
}

#[test]
fn a_streaming_thought_is_the_active_runs_hint() {
    let mut transcript = Transcript::new(8);
    transcript.set_live(true);
    transcript.push(call(
        "1",
        "bash",
        r#"{"command":"make"}"#,
        Some("ok"),
        false,
    ));
    assert_eq!(transcript.tail_run_open(View::default()), Some(false));
    transcript.set_streaming_thought(Some("next step".into()));
    let streaming = shown(&mut transcript, 60, View::default());
    assert_eq!(streaming, ["❯ Ran 1 shell command", "  ⎿ ✻ next step"]);
    // Committed: the same rows, now from the thought cell.
    transcript.set_streaming_thought(None);
    transcript.push(Cell::Thinking("next step\nmore".into()));
    assert_eq!(shown(&mut transcript, 60, View::default()), streaming);
    // A reply ends the run: nothing streams into it any more.
    transcript.push(Cell::Assistant("done".into()));
    assert_eq!(transcript.tail_run_open(View::default()), None);
}

fn reversed_texts(lines: &[Line<'static>]) -> Vec<String> {
    lines
        .iter()
        .flat_map(|line| {
            line.spans
                .iter()
                .filter(|span| span.style.add_modifier.contains(Modifier::REVERSED))
                .map(|span| span.content.to_string())
        })
        .collect()
}

fn find_view(m: FindMatch) -> View {
    View {
        find: Some(m),
        ..View::default()
    }
}

#[test]
fn find_matches_committed_fields_in_transcript_order_only() {
    let mut transcript = Transcript::new(32);
    transcript.push(Cell::Header(Info {
        model: "E0425/model".into(),
        cwd: "/E0425".into(),
        session: "E0425".into(),
    }));
    transcript.push(Cell::User("prompt E0425".into()));
    transcript.push(Cell::Thinking("reasoning E0425".into()));
    transcript.push(Cell::Notice("notice E0425".into()));
    transcript.push(Cell::Error("error E0425".into()));
    transcript.push(Cell::Todos(Vec::new()));
    transcript.push(Cell::Tool(Tool {
        id: "bash-1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"cargo check E0425"}"#.into(),
        output: Some("line1\nE0425 repeated E0425\nline3".into()),
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Tool(Tool {
        id: "read-1".into(),
        name: "read_file".into(),
        arguments: r#"{"file_path":"E0425.txt"}"#.into(),
        output: Some("ok".into()),
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Assistant("reply E0425".into()));
    let matches = transcript.find_matches("e0425");
    let summary: Vec<_> = matches
        .iter()
        .map(|m| (m.cell, m.field, m.start, m.end))
        .collect();
    assert_eq!(
        summary,
        [
            (1, FindField::Prompt, 7, 12),
            (6, FindField::ToolTarget, 12, 17),
            (6, FindField::ToolResult, 6, 11),
            (6, FindField::ToolResult, 21, 26),
            (7, FindField::ToolTarget, 0, 5),
            (8, FindField::Reply, 6, 11),
        ]
    );
    let positions: Vec<_> = matches.iter().map(crate::find::match_position).collect();
    assert!(positions.windows(2).all(|pair| pair[0] <= pair[1]));
    // Reasonings, notices, errors, headers, summary headings and
    // provisional streams are not searched.
    assert!(transcript.find_matches("reasoning").is_empty());
    assert!(transcript.find_matches("notice").is_empty());
    assert!(transcript.find_matches("error E0425").is_empty());
    assert!(transcript.find_matches("E0425/model").is_empty());
    assert!(transcript.find_matches("Ran 1 shell command").is_empty());
    assert_eq!(transcript.find_matches("Read File").len(), 1);
    assert!(transcript.find_matches("").is_empty());
}

#[test]
fn find_matches_tool_name_and_target_and_ignores_wrapping_and_previews() {
    let mut transcript = Transcript::new(32);
    transcript.push(call(
        "1",
        "bash",
        r#"{"command":"grep needle file.txt"}"#,
        Some(&format!("{}needle{}", "x".repeat(120), "y".repeat(120))),
        false,
    ));
    let matches = transcript.find_matches("needle");
    // Target once and result once, independent of wrapping or preview.
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].field, FindField::ToolTarget);
    assert_eq!(matches[1].field, FindField::ToolResult);
    assert!(transcript.find_matches("grep needle file.txt").len() == 1);
    assert_eq!(transcript.find_matches("bash").len(), 1);
    // Detailed preview and full expansion derive from the same cell,
    // never adding a duplicate match.
    let _ = transcript.height(30, view(Display::Detailed));
    assert_eq!(transcript.find_matches("needle").len(), 2);
}

#[test]
fn find_highlights_exact_prompt_occurrence_with_wide_chars_plain_and_copy() {
    crate::theme::with_test_palette("plain", || {
        let mut transcript = Transcript::new(8);
        transcript.push(Cell::User("前缀模型 E0425 后缀模型".into()));
        let matches = transcript.find_matches("模型");
        assert_eq!(matches.len(), 2);
        let second = matches[1];
        let plain_view = View::default();
        let plain_height = transcript.height(40, plain_view);
        let (plain_lines, plain_copy) = transcript.rows_with_copy(0, plain_height);
        let view = find_view(second);
        let height = transcript.height(40, view);
        let (lines, copy) = transcript.rows_with_copy(0, height);
        assert_eq!(plain_lines.len(), lines.len());
        assert_eq!(
            plain_lines.iter().map(Line::to_string).collect::<Vec<_>>(),
            lines.iter().map(Line::to_string).collect::<Vec<_>>(),
            "find highlight must not change layout"
        );
        assert_eq!(plain_copy, copy, "copy metadata must be unaffected");
        let row = transcript.find_row(&second).expect("find row");
        let line = &lines[row];
        let reversed = reversed_texts(std::slice::from_ref(line));
        assert_eq!(reversed, ["模型"], "plain theme uses reverse video");
        assert!(
            line.to_string().contains("前缀模型 E0425 后缀模型"),
            "{line}"
        );
        // The first occurrence is not highlighted.
        let reversed_start = line
            .spans
            .iter()
            .take_while(|span| !span.style.add_modifier.contains(Modifier::REVERSED))
            .map(|span| span.content.len())
            .sum::<usize>();
        let text = line.to_string();
        assert!(text[..reversed_start].contains("前缀模型"), "{text}");
        assert_eq!(text[..reversed_start].matches("模型").count(), 1, "{text}");
        assert!(text[..reversed_start].ends_with("后缀"), "{text}");
    });
}

#[test]
fn find_highlights_second_reply_and_code_occurrence_without_changing_copy() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Assistant(
        "# E0425 title\n\nFirst E0425 and second E0425.\n\n```rust\nlet e = \"E0425\";\n```\n"
            .into(),
    ));
    let matches = transcript.find_matches("E0425");
    assert_eq!(matches.len(), 4);
    let second_paragraph = matches[2];
    let plain = transcript.height(40, View::default());
    let plain_copy = transcript.copy_rows(0, plain);
    let plain_lines: Vec<String> = transcript
        .rows(0, plain)
        .iter()
        .map(Line::to_string)
        .collect();
    for m in [second_paragraph, matches[3]] {
        let height = transcript.height(40, find_view(m));
        let lines = transcript.rows(0, height);
        assert_eq!(
            plain_lines,
            lines.iter().map(Line::to_string).collect::<Vec<_>>(),
            "highlight must not alter rendered text"
        );
        assert_eq!(plain_copy, transcript.copy_rows(0, height));
        let row = transcript.find_row(&m).expect("find row");
        let reversed = reversed_texts(std::slice::from_ref(&lines[row]));
        assert_eq!(reversed, ["E0425"], "{m:?}: {lines:#?}");
        if m == second_paragraph {
            assert!(
                lines[row].to_string().contains("second"),
                "{:?}",
                lines[row]
            );
        } else {
            assert!(lines[row].to_string().contains("let e"), "{:?}", lines[row]);
        }
    }
}

#[test]
fn find_reveals_only_matching_run_and_restores_folds() {
    let mut transcript = Transcript::new(32);
    transcript.begin_turn();
    transcript.push(Cell::User("run".into()));
    transcript.push(tool("a", "bash", Some("alpha-out"), false));
    transcript.push(tool(
        "b",
        "read_file",
        Some("one\ntwo\nE0425 at line 3\nfour"),
        false,
    ));
    transcript.push(Cell::Assistant("done".into()));
    let default_rows = shown(&mut transcript, 60, View::default());
    assert!(
        default_rows.iter().all(|row| !row.contains("E0425")),
        "{default_rows:?}"
    );
    let matches = transcript.find_matches("E0425");
    assert_eq!(matches.len(), 1);
    let m = matches[0];
    let rows = shown(&mut transcript, 60, find_view(m));
    assert!(rows.iter().any(|row| row.contains("E0425")), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.contains("▴ collapse")),
        "{rows:?}"
    );
    // A second, non-matching run stays folded.
    transcript.push(Cell::Assistant("between".into()));
    transcript.push(tool("c", "bash", Some("other-out"), false));
    let rows = shown(&mut transcript, 60, find_view(m));
    assert!(rows.iter().any(|row| row.contains("E0425")), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.contains("Ran 1 shell command"))
            && !rows.iter().any(|row| row.contains("other-out")),
        "{rows:?}"
    );
    // Back to the ordinary view: the matched call is folded again and
    // neither run's output leaks.
    let after = shown(&mut transcript, 60, View::default());
    assert!(!after.iter().any(|row| row.contains("E0425")), "{after:?}");
    assert!(
        !after.iter().any(|row| row.contains("other-out")),
        "{after:?}"
    );
    assert!(
        after
            .iter()
            .any(|row| row.as_str() == "● Read 1 file, ran 1 shell command"),
        "{after:?}"
    );
    assert!(
        after
            .iter()
            .any(|row| row.as_str() == "❯ Ran 1 shell command"),
        "{after:?}"
    );
    assert!(default_rows.len() < after.len());
}

#[test]
fn find_highlights_tool_name_and_target_in_header() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Tool(Tool {
        id: "1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"cargo check E0425"}"#.into(),
        output: Some("ok".into()),
        error: false,
        diff: None,
    }));
    let name = transcript.find_matches("Bash")[0];
    assert_eq!(name.field, FindField::ToolName);
    let height = transcript.height(60, find_view(name));
    let row = transcript.find_row(&name).unwrap();
    let lines = transcript.rows(0, height);
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["Bash"]);
    let target = transcript.find_matches("cargo")[0];
    assert_eq!(target.field, FindField::ToolTarget);
    let height = transcript.height(60, find_view(target));
    let row = transcript.find_row(&target).unwrap();
    let lines = transcript.rows(0, height);
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["cargo"]);
    assert_eq!(
        transcript.copy_rows(row, 1)[0].text,
        "Bash cargo check E0425"
    );
}

#[test]
fn find_highlights_second_match_in_one_result_and_preserves_copy() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Tool(Tool {
        id: "1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some("first E0425\nsecond E0425 and E0425".into()),
        error: false,
        diff: None,
    }));
    let matches = transcript.find_matches("E0425");
    assert_eq!(matches.len(), 3);
    let second = matches[1];
    let height = transcript.height(60, find_view(second));
    let lines = transcript.rows(0, height);
    let copy = transcript.copy_rows(0, height);
    let row = transcript.find_row(&second).unwrap();
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["E0425"]);
    assert!(
        lines[row].to_string().contains("second"),
        "{:?}",
        lines[row]
    );
    let copied: Vec<_> = copy
        .iter()
        .filter(|row| row.selectable && !row.text.is_empty())
        .map(|row| row.text.as_str())
        .collect();
    assert!(copied.contains(&"first E0425"), "{copied:?}");
    assert!(copied.contains(&"second E0425 and E0425"), "{copied:?}");
}

#[test]
fn find_result_past_the_row_cap_uses_a_bounded_matched_excerpt() {
    let mut transcript = Transcript::new(8);
    let mut output = String::new();
    for n in 0..500 {
        if n == 450 {
            output.push_str("line 450 has E0425 here\n");
        } else {
            output.push_str(&format!("line {n}\n"));
        }
    }
    transcript.push(Cell::Tool(Tool {
        id: "1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some(output),
        error: false,
        diff: None,
    }));
    let m = transcript.find_matches("E0425")[0];
    let height = transcript.height(50, find_view(m));
    let lines = transcript.rows(0, height);
    assert!(height < 60, "excerpt must be bounded: {height}");
    let row = transcript.find_row(&m).expect("excerpt find row");
    let reversed = reversed_texts(std::slice::from_ref(&lines[row]));
    assert_eq!(reversed, ["E0425"], "{:?}", lines[row]);
    assert!(
        lines[row].to_string().contains("line 450 has"),
        "{:?}",
        lines[row]
    );
    let joined = lines
        .iter()
        .map(Line::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !joined.contains("line 1\n"),
        "must not render from line 1: {joined}"
    );
    assert!(joined.contains("earlier lines"), "{joined}");
    assert!(joined.contains("more lines"), "{joined}");
    assert!(
        joined.contains("matched excerpt · 9 rows of 50"),
        "{joined}"
    );
    assert_eq!(
        matched_excerpt(1, 1000),
        "▴ collapse · matched excerpt · 1 row of 1000 lines"
    );

    // A single enormous line whose match is far beyond the row cap is
    // windowed around the occurrence rather than rendered unbounded.
    let mut transcript = Transcript::new(8);
    let output = format!("{}E0425{}", "x".repeat(20_000), "y".repeat(20_000));
    transcript.push(Cell::Tool(Tool {
        id: "1".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some(output),
        error: false,
        diff: None,
    }));
    let m = transcript.find_matches("E0425")[0];
    let height = transcript.height(40, find_view(m));
    let lines = transcript.rows(0, height);
    assert!(height < 60, "windowed line must be bounded: {height}");
    let row = transcript.find_row(&m).expect("windowed find row");
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["E0425"]);
    assert!(lines[row].to_string().contains("E0425"));
}

#[test]
fn find_never_reveals_thinking_or_overrides_hidden() {
    let mut transcript = Transcript::new(8);
    transcript.set_live(true);
    transcript.begin_turn();
    transcript.push(Cell::User("go".into()));
    transcript.push(Cell::Thinking("secret thought".into()));
    transcript.push(tool("1", "bash", Some("needle result"), false));
    assert!(transcript.find_matches("secret").is_empty());
    let m = transcript.find_matches("needle")[0];
    let hidden = View {
        thinking: Thinking::Hidden,
        find: Some(m),
        ..View::default()
    };
    let rows = shown(&mut transcript, 60, hidden);
    assert!(!rows.iter().any(|row| row.contains("secret")), "{rows:?}");
    assert!(
        rows.iter().any(|row| row.contains("needle result")),
        "{rows:?}"
    );
}

#[test]
fn find_row_survives_resize_relayout_and_surviving_anchor() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::User("needle prompt".into()));
    for n in 0..4 {
        transcript.push(Cell::Notice(format!("filler {n}")));
    }
    let m = transcript.find_matches("needle")[0];
    for width in [10, 40, 80, 24] {
        let _ = transcript.height(width, find_view(m));
        let row = transcript.find_row(&m).expect("match row on resize");
        let lines = transcript.rows(row, 1);
        let reversed = reversed_texts(&lines);
        assert_eq!(reversed, ["needle"], "width {width}: {lines:?}");
    }
    // Anchors resolve through eviction.
    let anchor = transcript.anchor(0).unwrap();
    assert_eq!(
        transcript.surviving_anchor(anchor.0, anchor.1),
        Some(anchor)
    );
    assert_eq!(transcript.surviving_anchor(9999, 2), None);
    assert_eq!(transcript.surviving_anchor(1, 0), Some((1, 0)));
}

#[test]
fn find_highlights_reply_emphasis_code_and_wide_text() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Assistant(
        "**E0425** and `E0425` and 模型 E0425\n".into(),
    ));
    let matches = transcript.find_matches("E0425");
    assert_eq!(matches.len(), 3);
    let plain = transcript.height(60, View::default());
    let plain_copy = transcript.copy_rows(0, plain);
    let plain_lines: Vec<String> = transcript
        .rows(0, plain)
        .iter()
        .map(Line::to_string)
        .collect();
    let wide = transcript.find_matches("模型")[0];
    for (m, want) in matches
        .iter()
        .copied()
        .map(|m| (m, "E0425"))
        .chain([(wide, "模型")])
    {
        let height = transcript.height(60, find_view(m));
        let lines = transcript.rows(0, height);
        assert_eq!(
            plain_lines,
            lines.iter().map(Line::to_string).collect::<Vec<_>>()
        );
        assert_eq!(plain_copy, transcript.copy_rows(0, height));
        let row = transcript.find_row(&m).expect("find row");
        let reversed = reversed_texts(std::slice::from_ref(&lines[row]));
        assert_eq!(reversed, [want], "{m:?}");
    }
}

#[test]
fn find_in_a_huge_prompt_preview_shows_a_bounded_excerpt() {
    let mut transcript = Transcript::new(8);
    let mut prompt = String::new();
    for n in 0..20 {
        prompt.push_str(&format!("prompt line {n} {}\n", "x".repeat(4_000)));
    }
    prompt.push_str("prompt needle target\n");
    assert!(prompt.len() > USER_PREVIEW_BYTES);
    transcript.push(Cell::User(prompt));
    let m = transcript.find_matches("needle")[0];
    let height = transcript.height(60, find_view(m));
    assert!(height < 20, "prompt excerpt must stay bounded: {height}");
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&m).expect("prompt find row");
    assert_eq!(
        reversed_texts(std::slice::from_ref(&lines[row])),
        ["needle"]
    );
    let joined = lines
        .iter()
        .map(Line::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("prompt needle target"), "{joined}");
    assert!(joined.contains("earlier lines"), "{joined}");
}

#[test]
fn find_tool_target_beyond_truncation_windows_to_the_match() {
    let long = format!("cargo check {}", "a".repeat(120));
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Tool(Tool {
        id: "1".into(),
        name: "bash".into(),
        arguments: serde_json::json!({"command": format!("{long} E0425")}).to_string(),
        output: Some("ok".into()),
        error: false,
        diff: None,
    }));
    let m = transcript.find_matches("E0425")[0];
    assert_eq!(m.field, FindField::ToolTarget);
    let height = transcript.height(50, find_view(m));
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&m).unwrap();
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["E0425"]);
    assert!(lines[row].to_string().contains("E0425"));
}

#[test]
fn find_excerpt_bounds_tabs_before_expanding_huge_lines() {
    use unicode_width::UnicodeWidthStr;
    // Direct windowing: select the source window before expanding tabs, so
    // a huge tab-heavy line yields a tiny bounded string and exact mapping.
    let mut line = String::new();
    for _ in 0..20_000 {
        line.push_str("ab\t");
    }
    line.push_str("E0425");
    for _ in 0..20_000 {
        line.push_str("\tcd");
    }
    let start = line.find("E0425").unwrap();
    let (show, mapped) = window_text(&line, 30, Some((start, start + 5)));
    assert!(show.width() <= 30, "{}", show.width());
    assert!(show.len() < 200, "bounded bytes, got {}", show.len());
    let mapped = mapped.expect("mapped highlight");
    assert_eq!(&show[mapped], "E0425");
    let (plain, _) = window_text(&line, 30, None);
    assert!(plain.width() <= 30);
    assert!(plain.len() < 200);

    // A wide-character/combining window keeps exact slices.
    let wide = format!(
        "{}模型 e\u{301} E0425{}",
        "汉".repeat(100),
        "字".repeat(100)
    );
    let start = wide.find("E0425").unwrap();
    let (show, mapped) = window_text(&wide, 20, Some((start, start + 5)));
    assert!(show.width() <= 20, "{}", show.width());
    assert_eq!(&show[mapped.unwrap()], "E0425");

    // End to end: a huge single-line JSON-ish result with tabs before and
    // after the match still renders a bounded excerpt with the exact hit.
    let output = format!(
        "{{\"data\":\"{}\tE0425\t{}\"}}",
        "x\t".repeat(30_000),
        "y\t".repeat(30_000)
    );
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Tool(Tool {
        id: "json".into(),
        name: "bash".into(),
        arguments: r#"{"command":"dump"}"#.into(),
        output: Some(output),
        error: false,
        diff: None,
    }));
    let m = transcript.find_matches("E0425")[0];
    let height = transcript.height(40, find_view(m));
    assert!(height < 60, "excerpt must stay bounded: {height}");
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&m).expect("find row");
    assert!(lines[row].width() <= 40, "{}", lines[row].width());
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["E0425"]);
    let joined = lines
        .iter()
        .map(Line::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!joined.contains("data"), "must not render from line start");
    assert!(joined.contains("matched excerpt"), "{joined}");
}

#[test]
fn find_suppresses_a_previous_pin_while_open_and_restores_it_on_close() {
    let mut transcript = Transcript::new(32);
    transcript.begin_turn();
    transcript.push(tool(
        "pin",
        "bash",
        Some("pinned-first\npinned-second"),
        false,
    ));
    transcript.push(Cell::Assistant("between".into()));
    transcript.push(tool(
        "match",
        "bash",
        Some("matched E0425 first\nmatched second"),
        false,
    ));
    transcript.push(Cell::Assistant("done".into()));
    transcript.toggle_tool("pin".into());
    let before = shown(&mut transcript, 60, View::default());
    assert!(
        before.iter().any(|row| row.contains("pinned-second")),
        "{before:?}"
    );

    let m = transcript.find_matches("E0425")[0];
    let rows = shown(&mut transcript, 60, find_view(m));
    assert!(
        rows.iter().any(|row| row.contains("matched E0425 first")),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("pinned-second")),
        "pinned output must be suppressed while find reveals another output: {rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|row| row.contains("▴ collapse")).count(),
        1,
        "only one tool output may be Full at a time: {rows:?}"
    );
    assert_eq!(
        transcript
            .tool_outputs()
            .filter(|(_, expanded)| *expanded)
            .map(|(tool, _)| tool.id.as_str())
            .collect::<Vec<_>>(),
        ["pin"],
        "suppression is presentation-only; the saved pin is untouched"
    );

    let after = shown(&mut transcript, 60, View::default());
    assert!(
        after.iter().any(|row| row.contains("pinned-second")),
        "{after:?}"
    );
    assert!(!after.iter().any(|row| row.contains("E0425")), "{after:?}");

    // Same run: the pinned call is still not Full while find matches a
    // different call's result, even though the matched run opens.
    let mut same_run = Transcript::new(32);
    same_run.begin_turn();
    same_run.push(tool("pin", "bash", Some("pinned-one\npinned-two"), false));
    same_run.push(tool("match", "bash", Some("here E0425 now"), false));
    same_run.toggle_tool("pin".into());
    let m = same_run.find_matches("E0425")[0];
    let rows = shown(&mut same_run, 60, find_view(m));
    assert!(
        rows.iter().any(|row| row.contains("here E0425 now")),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("pinned-two")),
        "{rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|row| row.contains("▴ collapse")).count(),
        1,
        "{rows:?}"
    );
    let after = shown(&mut same_run, 60, View::default());
    assert!(
        after.iter().any(|row| row.contains("pinned-two")),
        "{after:?}"
    );
}

#[test]
fn find_searches_canonical_tool_names_full_targets_and_aliases_without_duplicates() {
    let mut transcript = Transcript::new(16);
    transcript.push(Cell::Tool(Tool {
        id: "read".into(),
        name: "read_file".into(),
        arguments: serde_json::json!({
            "file_path": "src/very/deep/module.rs",
            "note": "not a target"
        })
        .to_string(),
        output: Some("ok".into()),
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Tool(Tool {
        id: "mcp".into(),
        name: "mcp__ops__fetch".into(),
        arguments: serde_json::json!({"url": "https://example.test/a/b?q=needle"}).to_string(),
        output: None,
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Tool(Tool {
        id: "bash".into(),
        name: "bash".into(),
        arguments: serde_json::json!({
            "command": "first line\ncargo test --package needle_pkg"
        })
        .to_string(),
        output: Some("out".into()),
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Tool(Tool {
        id: "grep".into(),
        name: "grep".into(),
        arguments: serde_json::json!({
            "pattern": "needle_regex",
            "path": "components/search.rs"
        })
        .to_string(),
        output: None,
        error: false,
        diff: None,
    }));

    let names = transcript.find_matches("read_file");
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].field, FindField::ToolName);
    assert_eq!((names[0].start, names[0].end), (0, 9));
    let alias = transcript.find_matches("Read File");
    assert_eq!(alias.len(), 1);
    assert_eq!(alias[0].field, FindField::ToolName);
    assert_eq!((alias[0].start, alias[0].end), (0, 9));
    // Canonical name and label alias never double-count.
    assert_eq!(transcript.find_matches("read").len(), 1);
    assert_eq!(transcript.find_matches("bash").len(), 1);
    assert_eq!(transcript.find_matches("Bash").len(), 1);
    let mcp = transcript.find_matches("mcp__ops__fetch");
    assert_eq!(mcp.len(), 1);
    assert_eq!(mcp[0].field, FindField::ToolName);
    assert_eq!((mcp[0].start, mcp[0].end), (0, 15));
    let mcp_alias = transcript.find_matches("Mcp Ops Fetch");
    assert_eq!(mcp_alias.len(), 1);
    assert_eq!((mcp_alias[0].start, mcp_alias[0].end), (0, 15));
    let ops = transcript.find_matches("ops");
    assert_eq!(ops.len(), 1);
    assert_eq!((ops[0].start, ops[0].end), (5, 8));

    // Full explicit target values (not truncated summaries) are searched.
    let path = transcript.find_matches("src/very/deep/module.rs");
    assert_eq!(path.len(), 1);
    assert_eq!(path[0].field, FindField::ToolTarget);
    assert_eq!((path[0].start, path[0].end), (0, 23));
    let url = transcript.find_matches("https://example.test/a/b?q=needle");
    assert_eq!(url.len(), 1);
    assert_eq!(url[0].field, FindField::ToolTarget);
    let command = transcript.find_matches("cargo test --package needle_pkg");
    assert_eq!(command.len(), 1);
    assert_eq!(command[0].field, FindField::ToolTarget);
    let expected = "first line\ncargo test --package needle_pkg"
        .find("cargo test --package needle_pkg")
        .unwrap();
    assert_eq!(command[0].start, expected);
    // Both grep target keys are explicit targets.
    assert_eq!(transcript.find_matches("needle_regex").len(), 1);
    let grep_path = transcript.find_matches("components/search.rs");
    assert_eq!(grep_path.len(), 1);
    assert_eq!(grep_path[0].field, FindField::ToolTarget);
    // Non-target argument content is not promoted to a summary.
    assert!(transcript.find_matches("not a target").is_empty());
}

#[test]
fn find_highlights_canonical_names_aliases_and_multiline_targets() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Tool(Tool {
        id: "read".into(),
        name: "read_file".into(),
        arguments: serde_json::json!({"file_path": "/tmp/项目/E0425.rs"}).to_string(),
        output: Some("ok".into()),
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Tool(Tool {
        id: "mcp".into(),
        name: "mcp__ops__fetch".into(),
        arguments: serde_json::json!({"url": "https://example.test/x"}).to_string(),
        output: None,
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Tool(Tool {
        id: "bash".into(),
        name: "bash".into(),
        arguments: serde_json::json!({"command": "first line\nsecond E0425 line"}).to_string(),
        output: Some("ok".into()),
        error: false,
        diff: None,
    }));
    for (query, want) in [
        ("read_file", "Read File"),
        ("Read File", "Read File"),
        ("file", "File"),
    ] {
        let m = transcript
            .find_matches(query)
            .into_iter()
            .find(|m| m.field == FindField::ToolName && m.cell == 0)
            .unwrap();
        let height = transcript.height(60, find_view(m));
        let lines = transcript.rows(0, height);
        let row = transcript.find_row(&m).expect("name find row");
        assert_eq!(
            reversed_texts(std::slice::from_ref(&lines[row])),
            [want],
            "{query}: {:?}",
            lines[row]
        );
    }
    let mcp = transcript.find_matches("mcp ops")[0];
    assert_eq!(mcp.field, FindField::ToolName);
    let height = transcript.height(60, find_view(mcp));
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&mcp).expect("mcp row");
    assert_eq!(
        reversed_texts(std::slice::from_ref(&lines[row])),
        ["Mcp Ops"]
    );
    assert!(
        lines[row].to_string().contains("Mcp Ops Fetch"),
        "{:?}",
        lines[row]
    );
    let full = transcript.find_matches("mcp__ops__fetch")[0];
    let height = transcript.height(60, find_view(full));
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&full).unwrap();
    assert_eq!(
        reversed_texts(std::slice::from_ref(&lines[row])),
        ["Mcp Ops Fetch"]
    );

    // A match on a later line of the full command target reveals that
    // exact line rather than showing the first-line summary silently.
    let target = transcript
        .find_matches("second E0425")
        .into_iter()
        .find(|m| m.field == FindField::ToolTarget)
        .unwrap();
    let height = transcript.height(80, find_view(target));
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&target).expect("target row");
    assert_eq!(
        reversed_texts(std::slice::from_ref(&lines[row])),
        ["second E0425"]
    );
    assert!(lines[row].to_string().contains("second E0425 line"));
    assert!(!lines[row].to_string().contains("first line"));
    let copy = transcript.copy_rows(row, 1);
    assert!(
        copy[0].text.contains("second E0425 line"),
        "{:?}",
        copy[0].text
    );

    // Wide target text stays exact and bounded.
    let wide = transcript.find_matches("项目")[0];
    assert_eq!(wide.field, FindField::ToolTarget);
    let height = transcript.height(50, find_view(wide));
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&wide).unwrap();
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["项目"]);
}

fn reversed_offsets(line: &Line<'static>) -> Vec<usize> {
    let mut at = 0usize;
    let mut offsets = Vec::new();
    for span in &line.spans {
        if span.style.add_modifier.contains(Modifier::REVERSED) {
            offsets.push(at);
        }
        at += span.content.len();
    }
    offsets
}

#[test]
fn find_highlights_long_table_rows_and_multiple_matches() {
    let mut source = String::from("| status | detail |\n|---|---|\n");
    for n in 0..40 {
        if n == 5 {
            source.push_str("| warn | early E0425 row |\n");
        } else if n == 37 {
            source.push_str("| error | late E0425 模型 row |\n");
        } else {
            source.push_str(&format!("| ok | row {n} |\n"));
        }
    }
    source.push_str("\nAfter table.\n");
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant(source));
    let matches = transcript.find_matches("E0425");
    assert_eq!(matches.len(), 2);
    let plain_height = transcript.height(80, View::default());
    let (plain_lines, plain_copy) = transcript.rows_with_copy(0, plain_height);
    let plain_text: Vec<String> = plain_lines.iter().map(Line::to_string).collect();
    let mut rows = Vec::new();
    for m in matches {
        let height = transcript.height(80, find_view(m));
        let (lines, copy) = transcript.rows_with_copy(0, height);
        assert_eq!(
            plain_text,
            lines.iter().map(Line::to_string).collect::<Vec<_>>()
        );
        assert_eq!(plain_copy, copy, "table highlight must not alter copy");
        let row = transcript.find_row(&m).expect("table find row");
        assert!(!lines[row].to_string().contains("status"), "{}", lines[row]);
        assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["E0425"]);
        rows.push((row, lines[row].to_string()));
    }
    assert!(rows[0].0 != rows[1].0);
    assert!(rows[0].1.contains("early E0425 row"), "{:?}", rows[0]);
    assert!(rows[1].1.contains("late E0425 模型 row"), "{:?}", rows[1]);
    assert!(
        rows[1].1.contains("37") || rows[1].1.contains("late"),
        "{:?}",
        rows[1]
    );

    let wide = transcript.find_matches("模型")[0];
    let height = transcript.height(80, find_view(wide));
    let (lines, copy) = transcript.rows_with_copy(0, height);
    assert_eq!(plain_copy, copy);
    let row = transcript.find_row(&wide).expect("wide table row");
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["模型"]);
    assert!(lines[row].to_string().contains("late E0425 模型 row"));
}

#[test]
fn find_highlights_link_text_and_inline_destinations_or_falls_back() {
    let source =
        "Intro line.\n\nSee [the E0425 docs](https://example.test/path/E0425?q=1) for details.\n";
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant(source.into()));
    let matches = transcript.find_matches("E0425");
    assert_eq!(matches.len(), 2);
    let plain_height = transcript.height(80, View::default());
    let (plain_lines, plain_copy) = transcript.rows_with_copy(0, plain_height);
    let plain_text: Vec<String> = plain_lines.iter().map(Line::to_string).collect();
    let mut offsets = Vec::new();
    for m in matches {
        let height = transcript.height(80, find_view(m));
        let (lines, copy) = transcript.rows_with_copy(0, height);
        assert_eq!(
            plain_text,
            lines.iter().map(Line::to_string).collect::<Vec<_>>()
        );
        assert_eq!(plain_copy, copy, "link highlight must not alter copy");
        let row = transcript.find_row(&m).expect("link find row");
        let text = lines[row].to_string();
        assert!(text.contains("See the E0425 docs"), "{text}");
        assert!(!text.contains("Intro line"), "{text}");
        let highlighted = reversed_offsets(&lines[row]);
        assert_eq!(highlighted.len(), 1, "{:?}", lines[row]);
        let at = highlighted[0];
        assert_eq!(&text[at..at + 5], "E0425");
        offsets.push(at);
    }
    let text = plain_text[2].clone();
    assert_eq!(offsets[0], text.find("E0425").unwrap());
    assert_eq!(offsets[1], text.rfind("E0425").unwrap());
    assert_ne!(offsets[0], offsets[1]);

    let dest = transcript.find_matches("example.test").remove(0);
    let height = transcript.height(80, find_view(dest));
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&dest).unwrap();
    assert_eq!(
        reversed_texts(std::slice::from_ref(&lines[row])),
        ["example.test"]
    );

    // A reference-link destination lives in a definition, not in the link
    // span: the rendered destination cannot be mapped, so find shows an
    // exact bounded source excerpt containing the definition line.
    let defs = "Intro line.\n\nSee [ref link][r] and more.\n\n[r]: https://hidden.example/needle\n";
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant(defs.into()));
    let m = transcript.find_matches("hidden.example/needle")[0];
    let height = transcript.height(80, find_view(m));
    assert!(height < 60, "fallback excerpt must be bounded: {height}");
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&m).expect("fallback find row");
    assert!(lines[row].to_string().contains("[r]:"), "{:?}", lines[row]);
    assert_eq!(
        reversed_texts(std::slice::from_ref(&lines[row])),
        ["hidden.example/needle"]
    );
    assert!(!lines[row].to_string().contains("Intro line"));
}

#[test]
fn find_markdown_syntax_uses_bounded_exact_source_excerpt() {
    let mut source = String::from("First paragraph line.\n\n");
    for n in 0..20 {
        source.push_str(&format!("filler paragraph {n}.\n\n"));
    }
    source.push_str("**E0425**\n\n");
    for n in 20..40 {
        source.push_str(&format!("tail paragraph {n}.\n\n"));
    }
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant(source));
    let matches = transcript.find_matches("**");
    assert_eq!(matches.len(), 2);
    let m = matches[0];
    let plain_height = transcript.height(60, View::default());
    let height = transcript.height(60, find_view(m));
    assert!(
        height <= plain_height + 30,
        "fallback excerpt must be bounded: plain {plain_height}, find {height}"
    );
    let lines = transcript.rows(0, height);
    let row = transcript.find_row(&m).expect("fallback find row");
    assert!(
        !lines[row].to_string().contains("First paragraph"),
        "{:?}",
        lines[row]
    );
    assert!(
        lines[row].to_string().contains("**E0425**"),
        "{:?}",
        lines[row]
    );
    assert_eq!(reversed_texts(std::slice::from_ref(&lines[row])), ["**"]);
    let joined = lines
        .iter()
        .map(Line::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("earlier lines"), "{joined}");
    assert!(joined.contains("more lines"), "{joined}");
}

#[test]
fn tool_target_and_name_cache_are_reused_by_find_render_and_context() {
    reset_tool_argument_parses();
    reset_name_mapping_builds();
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Tool(Tool {
        id: "call".into(),
        name: "read_file".into(),
        arguments: serde_json::json!({
            "file_path": "/tmp/needle.rs",
            "prompt": "target needle line"
        })
        .to_string(),
        output: Some("result needle".into()),
        error: false,
        diff: None,
    }));
    assert_eq!(tool_argument_parses(), 1);
    assert_eq!(name_mapping_builds(), 1);
    reset_tool_argument_parses();
    reset_name_mapping_builds();

    let alias = transcript.find_matches("Read File");
    assert_eq!(alias.len(), 1);
    assert_eq!(alias[0].field, FindField::ToolName);
    let target = transcript.find_matches("target needle");
    assert_eq!(target.len(), 1);
    assert_eq!(target[0].field, FindField::ToolTarget);
    let result = transcript.find_matches("result needle");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].field, FindField::ToolResult);
    assert_eq!(
        transcript.tool_summary("call").as_deref(),
        Some("/tmp/needle.rs")
    );
    assert_eq!(
        transcript.tool_label_context("call"),
        Some(("Read File", "/tmp/needle.rs"))
    );
    for m in [alias[0], target[0], result[0]] {
        let height = transcript.height(80, find_view(m));
        assert!(height > 0);
        assert!(transcript.find_row(&m).is_some(), "{m:?}");
    }
    assert_eq!(tool_argument_parses(), 0);
    assert_eq!(name_mapping_builds(), 0);

    // Updating the result reuses the cached target/name as well.
    let _ = transcript.update_tool("call", "changed result needle", false, None);
    let m = transcript.find_matches("changed result").remove(0);
    let height = transcript.height(80, find_view(m));
    assert!(height > 0);
    assert!(transcript.find_row(&m).is_some());
    assert_eq!(tool_argument_parses(), 0);
    assert_eq!(name_mapping_builds(), 0);
}

#[test]
fn find_highlight_layout_is_stable_for_wrapped_links_and_tables() {
    let link =
        "Intro line.\n\nSee [the E0425 docs](https://example.test/path/E0425?q=1) for details.\n";
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant(link.into()));
    let matches = transcript.find_matches("E0425");
    for width in [20, 30, 40] {
        let plain_height = transcript.height(width, View::default());
        let (plain_lines, plain_copy) = transcript.rows_with_copy(0, plain_height);
        let plain_text: Vec<String> = plain_lines.iter().map(Line::to_string).collect();
        for m in &matches {
            let height = transcript.height(width, find_view(*m));
            let (lines, copy) = transcript.rows_with_copy(0, height);
            assert_eq!(
                plain_text,
                lines.iter().map(Line::to_string).collect::<Vec<_>>(),
                "width {width} match {m:?}"
            );
            assert_eq!(plain_copy, copy, "width {width} copy");
            let row = transcript.find_row(m).expect("row");
            assert!(!reversed_texts(std::slice::from_ref(&lines[row])).is_empty());
        }
    }
    let table = "Intro.\n\n| status | detail |\n|---|---|\n| ok | one long cell with E0425 words wrapping around here |\n";
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant(table.into()));
    let m = transcript.find_matches("E0425")[0];
    for width in [20, 30, 40] {
        let plain_height = transcript.height(width, View::default());
        let (plain_lines, plain_copy) = transcript.rows_with_copy(0, plain_height);
        let plain_text: Vec<String> = plain_lines.iter().map(Line::to_string).collect();
        let height = transcript.height(width, find_view(m));
        let (lines, copy) = transcript.rows_with_copy(0, height);
        assert_eq!(
            plain_text,
            lines.iter().map(Line::to_string).collect::<Vec<_>>(),
            "table width {width}"
        );
        assert_eq!(plain_copy, copy, "table width {width} copy");
        assert_eq!(
            reversed_texts(std::slice::from_ref(
                &lines[transcript.find_row(&m).unwrap()]
            )),
            ["E0425"]
        );
    }
}

#[test]
fn turn_zero_calls_become_no_result_once_a_turn_starts() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Notice("before any turn".into()));
    transcript.set_live(true);
    transcript.push(call("zero", "bash", r#"{"command":"zero"}"#, None, false));
    let normal = view(Display::Normal);
    let run = transcript.runs(normal).remove(0);
    assert_eq!(run.turn, 0);
    assert_eq!(run.running, 1);
    assert_eq!(run.no_result, 0);

    // Starting the first Harness turn retires turn-0 calls while live.
    transcript.begin_turn();
    assert!(transcript.live);
    let run = transcript.runs(normal).remove(0);
    assert_eq!(run.turn, 0);
    assert_eq!(run.running, 0);
    assert_eq!(run.no_result, 1);
    assert_eq!(run.phrase, "Ran 1 shell command");
    assert!(!run.calls[0].running);
    transcript.push(call("one", "bash", r#"{"command":"one"}"#, None, false));
    let runs = transcript.runs(normal);
    assert_eq!(runs.len(), 2);
    assert_eq!(
        (runs[0].turn, runs[0].running, runs[0].no_result),
        (0, 0, 1)
    );
    assert_eq!(
        (runs[1].turn, runs[1].running, runs[1].no_result),
        (1, 1, 0)
    );
}

#[test]
fn revision_tracks_run_relevant_mutations_only_cheaply() {
    let mut transcript = Transcript::new(8);
    let mut revision = transcript.revision();
    let changed = |transcript: &Transcript, revision: &mut u64, what: &str| {
        assert_ne!(
            transcript.revision(),
            *revision,
            "{what} did not bump revision"
        );
        *revision = transcript.revision();
    };
    transcript.push(call("a", "bash", r#"{"command":"a"}"#, Some("ok"), false));
    changed(&transcript, &mut revision, "push");
    let _ = transcript.update_tool("a", "done", false, None);
    changed(&transcript, &mut revision, "update_tool");
    transcript.toggle_tool("a".into());
    changed(&transcript, &mut revision, "toggle");
    transcript.set_live(true);
    changed(&transcript, &mut revision, "set_live");
    transcript.begin_turn();
    changed(&transcript, &mut revision, "begin_turn");
    let view = view(Display::Detailed);
    transcript.height(40, view);
    changed(&transcript, &mut revision, "regroup");
    let lead = transcript.runs(view)[0].id;
    transcript.toggle_run(lead, view);
    changed(&transcript, &mut revision, "toggle_run");
    transcript.set_streaming_thought(Some("next".into()));
    changed(&transcript, &mut revision, "streaming thought");
    transcript.clear();
    changed(&transcript, &mut revision, "clear");

    // Reading or laying out an unchanged transcript is not a mutation.
    let _ = transcript.height(40, view);
    let revision = transcript.revision();
    let _ = transcript.runs(view);
    let _ = transcript.height(40, view);
    assert_eq!(transcript.revision(), revision);
}

#[test]
fn call_details_keep_every_argument() {
    use CallDetail::*;
    assert_eq!(
        call_details(r#"{"command":"a\nb","description":"why","timeoutMs":5}"#),
        [
            Target("a\nb".into()),
            Argument("description".into(), "why".into()),
            Argument("timeoutMs".into(), "5".into()),
        ]
    );
    assert_eq!(
        call_details(r#"{"file_path":"f","old_string":"x","new_string":"y","pattern":"p"}"#),
        [
            Target("f".into()),
            Removed("x".into()),
            Added("y".into()),
            Argument("pattern".into(), "p".into()),
        ]
    );
    assert_eq!(call_details("not json"), [Target("not json".into())]);
    assert_eq!(
        call_details(r#"{"command":["a"]}"#),
        [Argument("command".into(), r#"["a"]"#.into())]
    );
    assert!(call_details("").is_empty() && call_details("{}").is_empty());
}

#[test]
fn managing_a_schedule_is_not_shown_as_editing_files() {
    for name in ["schedule_create", "schedule_edit"] {
        assert_eq!(kind(name), Kind::Other, "{name}");
    }
    assert_eq!(kind("create_file"), Kind::Edit);
}

#[test]
fn the_live_line_ends_the_run_below_its_diffs() {
    theme::with_test_palette("tide", || {
        let mut transcript = Transcript::new(16);
        transcript.set_live(true);
        transcript.push(call("r", "read", r#"{"path":"a.rs"}"#, Some("x"), false));
        for id in ["1", "2", "3"] {
            transcript.push(edit(id, &[("a.rs", Some("old"), "new")]));
            let rows = shown(&mut transcript, 60, View::default());
            assert!(rows.last().unwrap().starts_with("  ⎿ ✓ "), "{rows:#?}");
            assert_eq!(rows.iter().filter(|row| row.contains('✓')).count(), 1);
        }
        let settled = shown(&mut transcript, 60, View::default());
        transcript.set_streaming_thought(Some("what next".into()));
        let thinking = shown(&mut transcript, 60, View::default());
        assert_eq!(thinking.last().unwrap(), "  ⎿ ✻ what next");
        assert_eq!(thinking[..thinking.len() - 1], settled[..settled.len() - 1]);

        // The words change without laying any cell out again.
        let renders = transcript.renders();
        transcript.set_streaming_thought(Some("something else".into()));
        let rows = shown(&mut transcript, 60, View::default());
        assert_eq!(rows.last().unwrap(), "  ⎿ ✻ something else");
        assert_eq!(transcript.renders(), renders);

        // A click on it opens the run its first cell leads.
        let (id, toggle) = transcript.hit(rows.len() - 1, 20).unwrap();
        assert_eq!(toggle, Toggle::Group);
        assert_eq!(
            transcript.hit(rows.len() - 1, 4).unwrap(),
            (id, Toggle::Stream)
        );
        assert!(transcript.toggle(id, toggle));
        assert_eq!(transcript.tail_run_open(View::default()), Some(true));

        // The turn ends: only the live line goes.
        transcript.height(60, View::default());
        assert!(transcript.toggle(transcript.cells[0].id, Toggle::Group));
        transcript.set_streaming_thought(None);
        transcript.set_live(false);
        assert_eq!(
            shown(&mut transcript, 60, View::default()),
            settled[..settled.len() - 1]
        );
    });
}

#[test]
fn find_reaches_shell_commands_and_their_output() {
    let output: String = (0..900).map(|n| format!("line {n}\n")).collect();
    let mut transcript = Transcript::new(10);
    transcript.push(Cell::Shell(Shell {
        run: 1,
        command: "echo start\nseq 900".into(),
        state: crate::shell::State::Running(String::new()),
    }));
    assert!(transcript.find_matches("line 5").is_empty());
    transcript.update_shell(
        1,
        crate::shell::State::finished(&serde_json::json!({"exitCode": 0}), &output),
    );
    for (query, field) in [
        ("seq", FindField::ToolTarget),
        ("line 5", FindField::ToolResult),
        ("line 899", FindField::ToolResult),
    ] {
        let found = transcript.find_matches(query)[0];
        assert_eq!(found.field, field);
        transcript.height(60, find_view(found));
        let row = transcript.find_row(&found).expect(query);
        let line = &transcript.rows(row, 1)[0];
        assert!(line.to_string().contains(query), "{query}: {line}");
        assert!(super::text::row_has_highlight(line), "{query}");
    }
}

#[test]
fn a_long_line_of_shell_output_never_hides_the_end() {
    let output = format!("{}\n{}the error", "a".repeat(60_000), "row\n".repeat(600));
    for (lines, exit) in [(&output, 1), (&output, 0), (&"b".repeat(60_000), 0)] {
        let mut transcript = Transcript::new(10);
        transcript.push(Cell::Shell(Shell {
            run: 1,
            command: "x".into(),
            state: crate::shell::State::finished(&serde_json::json!({"exitCode": exit}), lines),
        }));
        let show = |transcript: &mut Transcript, display| {
            let view = View {
                display,
                ..View::default()
            };
            let height = transcript.height(60, view);
            let rows = transcript.rows(0, height);
            rows.iter().map(Line::to_string).collect::<Vec<_>>()
        };
        let folded = show(&mut transcript, Display::Normal);
        assert!(folded.len() < 20, "{}", folded.len());
        assert!(folded.iter().any(|row| row.contains("click to expand")));
        let open = show(&mut transcript, Display::Detailed);
        assert!(open.len() <= TOOL_FULL + 8 && open.len() > 30);
        assert!(open.iter().any(|row| row.contains("collapse")));
        if exit == 1 {
            for rows in [folded, open] {
                assert!(rows.iter().any(|row| row.contains("the error")));
            }
        }
    }
}

#[test]
fn a_finished_shell_command_says_what_matters() {
    let rows = |result: serde_json::Value, output: &str, width| {
        let mut transcript = Transcript::new(10);
        transcript.push(Cell::Shell(Shell {
            run: 1,
            command: "x".into(),
            state: crate::shell::State::finished(&result, output),
        }));
        let height = transcript.height(width, View::default());
        let rows = transcript.rows(0, height);
        rows.iter()
            .map(|row| row.to_string().trim().to_owned())
            .filter(|row| !row.is_empty())
            .collect::<Vec<_>>()
    };
    let lines: Vec<String> = (1..=20).map(|n| format!("l{n}")).collect();
    // One that worked: how it began and how it ended.
    let shown = rows(
        serde_json::json!({"exitCode": 0, "durationMs": 12_300}),
        &lines.join("\n"),
        80,
    );
    assert_eq!(shown[1..4], ["⎿ l1", "l2", "l3"]);
    assert_eq!(shown[4], "… 8 lines · click to expand");
    assert_eq!(shown[5..14], lines[11..]);
    assert_eq!(shown[14..], ["took 12s"]);
    // One that failed: only how it ended.
    let shown = rows(
        serde_json::json!({"exitCode": 2, "durationMs": 999}),
        &lines.join("\n"),
        80,
    );
    assert_eq!(shown[1], "⎿ … 8 earlier lines · click to expand");
    assert_eq!(shown.last().unwrap(), "exit code 2");
    let silent = rows(
        serde_json::json!({"exitCode": 0, "durationMs": 1_000}),
        "",
        80,
    );
    assert_eq!(silent[1..], ["⎿ no output · took 1s"]);
    // The path of the whole output is shown whole.
    let path = format!("/tmp/{}/all.log", "deep".repeat(20));
    let shown = rows(
        serde_json::json!({"exitCode": 0, "truncated": true, "spillPath": path}),
        "end",
        40,
    );
    assert!(shown.concat().ends_with(&path), "{shown:?}");
}
