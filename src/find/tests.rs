use super::*;
use crate::transcript::{Cell, FindField, Tool};

#[test]
fn literal_matches_are_case_insensitive_and_non_overlapping() {
    let needle = Needle::new("e0425");
    assert_eq!(
        needle.matches("E0425 then e0425 and ee0425"),
        [(0, 5), (11, 16), (22, 27)]
    );
    assert!(Needle::new("").matches("anything").is_empty());
    assert_eq!(Needle::new("aa").matches("aaaa"), [(0, 2), (2, 4)]);
    assert_eq!(Needle::new("aa").matches("aaaaa"), [(0, 2), (2, 4)]);
    assert_eq!(needle.count("E0425 E0425"), 2);
    assert_eq!(needle.nth("E0425 E0425", 1), Some((6, 11)));
    assert_eq!(needle.nth("E0425 E0425", 2), None);
}

#[test]
fn literal_matches_keep_exact_ranges_for_wide_and_folded_text() {
    let needle = Needle::new("模型");
    assert_eq!(needle.matches("前缀模型和后缀模型"), [(6, 12), (21, 27)]);
    // İ lowercases to two chars; the original char is highlighted whole.
    let needle = Needle::new("i");
    assert_eq!(needle.matches("İx"), [(0, 2)]);
    assert_eq!(needle.matches("xİy"), [(1, 3)]);
    // A match starting at the combining part of an expanded fold keeps
    // the original character whole too.
    assert_eq!(Needle::new("\u{307}").matches("İx"), [(0, 2)]);
    // Wide characters and combining marks keep exact char ranges.
    assert_eq!(Needle::new("漢").matches("a漢b漢"), [(1, 4), (5, 8)]);
    let combined = "e\u{301}x";
    assert_eq!(Needle::new("e\u{301}").matches(combined), [(0, 3)]);
    // Multi-char Unicode queries fold lazily too.
    assert_eq!(Needle::new("MÖ").matches("x mö y MÖ"), [(2, 5), (8, 11)]);
}

#[test]
fn query_sanitization_is_single_line() {
    assert_eq!(crate::display::find_query("a\nb\tc\u{1}"), "a b c ");
    assert_eq!(
        crate::display::find_query("x\u{202e}y\u{2028}z\u{200b}"),
        "x y z "
    );
}

#[test]
fn step_wraps_both_ways_and_refresh_tracks_eviction() {
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant("x E0425 one".into()));
    transcript.push(Cell::Assistant("E0425 two".into()));
    transcript.push(Cell::Assistant("E0425 three".into()));
    let mut find = Find::new(
        "e0425",
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.position(), Some((1, 3)));
    assert_eq!(find.current_match().unwrap().field, FindField::Reply);
    assert!(find.step(true, &transcript));
    assert_eq!(find.position(), Some((2, 3)));
    assert!(!find.wrapped);
    assert!(find.step(true, &transcript));
    assert_eq!(find.position(), Some((3, 3)));
    assert!(find.step(true, &transcript));
    assert_eq!(find.position(), Some((1, 3)));
    assert!(find.wrapped);
    assert!(find.step(false, &transcript));
    assert_eq!(find.position(), Some((3, 3)));
    assert!(find.wrapped);
    assert!(find.step(false, &transcript));
    assert_eq!(find.position(), Some((2, 3)));
    assert!(!find.wrapped);

    // Current is the second match; evict its cell: the next surviving
    // match is selected and a scroll is requested.
    assert_eq!(find.current, Some(1));
    find.scroll_pending = false;
    transcript.push(Cell::Assistant("fresh".into()));
    transcript.push(Cell::Assistant("another E0425 fresh".into()));
    transcript.push(Cell::Assistant("one more".into()));
    find.refresh(&transcript);
    assert!(find.scroll_pending);
    assert!(find.current_match().unwrap().cell >= 2);
    assert_eq!(find.position(), Some((1, 2)));
}

#[test]
fn refresh_does_not_steal_the_view_when_new_matches_appear() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Assistant("nothing yet".into()));
    let mut find = Find::new(
        "needle",
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.total(), 0);
    assert_eq!(find.current, None);
    transcript.push(Cell::Assistant("a needle".into()));
    find.refresh(&transcript);
    assert_eq!(find.position(), Some((1, 1)));
    assert!(!find.scroll_pending, "new arrivals must not pull viewport");
}

#[test]
fn dense_query_stores_counts_not_every_occurrence() {
    let mut transcript = Transcript::new(4);
    let body = "x".repeat(100_000);
    transcript.push(Cell::Tool(Tool {
        id: "big".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some(body),
        error: false,
        diff: None,
    }));
    let mut find = Find::new(
        "x",
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.position(), Some((1, 100_000)));
    assert_eq!(
        find.cached_cells(),
        1,
        "counts are per cell, not per occurrence"
    );
    let first = find.current_match().unwrap();
    assert_eq!((first.start, first.end), (0, 1));
    assert!(find.step(true, &transcript));
    assert_eq!(find.position(), Some((2, 100_000)));
    assert_eq!(find.current_match().unwrap().start, 1);
    // Stepping backwards from the first wraps to the last occurrence.
    find.current = Some(0);
    find.resolve_index(&transcript, 0);
    assert!(find.step(false, &transcript));
    assert!(find.wrapped);
    assert_eq!(find.position(), Some((100_000, 100_000)));
    assert_eq!(find.current_match().unwrap().start, 99_999);
}

#[test]
fn unchanged_cells_reuse_counts_and_changed_cells_rescan() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Assistant("needle one".into()));
    transcript.push(Cell::Tool(Tool {
        id: "call".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some("needle result".into()),
        error: false,
        diff: None,
    }));
    let mut find = Find::new(
        "needle",
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.total(), 2);
    assert_eq!(
        find.last_refresh_scans(),
        2,
        "initial query scans every cell"
    );
    let before = find.current_match().unwrap();

    // A new matching reply scans only the new cell.
    transcript.push(Cell::Assistant("new needle".into()));
    find.refresh(&transcript);
    assert_eq!(find.last_refresh_scans(), 1);
    assert_eq!(find.total(), 3);
    assert_eq!(find.current_match(), Some(before));
    assert_eq!(find.position(), Some((1, 3)));

    // Updating a tool result rescans only that tool cell, and the retained
    // reply/tool counts survive.
    let _ = transcript.update_tool("call", "changed needle needle", false, None);
    find.refresh(&transcript);
    assert_eq!(find.last_refresh_scans(), 1);
    assert_eq!(find.total(), 4);
    assert_eq!(find.current_match(), Some(before));

    // A query edit rescans all searchable cells; evicted cells are dropped.
    for n in 0..10 {
        transcript.push(Cell::Assistant(format!("filler {n}")));
    }
    find.query.set("needle");
    find.refresh(&transcript);
    assert_eq!(find.cached_cells(), transcript.cells().count());
    assert!(find.cached_cells() <= 8);
}

#[test]
fn ascii_adversarial_repetition_scans_linearly_and_matches_exactly() {
    // "a" * N haystacks with an almost-matching needle are the quadratic
    // worst case for a naive first-byte-plus-slice scan.
    let haystack = "a".repeat(200_000);
    let needle = Needle::new(&format!("{}b", "a".repeat(2_000)));
    assert_eq!(needle.count(&haystack), 0);
    assert!(needle.matches(&haystack).is_empty());

    // Repeated prefix mismatches also exercise the failure table.
    let needle = Needle::new(&format!("{}bb", "ab".repeat(1_000)));
    assert_eq!(needle.count(&"ab".repeat(50_000)), 0);

    // Non-overlapping matches and lazy nth stay exact.
    let needle = Needle::new(&"a".repeat(4_096));
    assert_eq!(needle.count(&haystack), haystack.len() / 4_096);
    assert_eq!(needle.nth(&haystack, 3), Some((3 * 4_096, 4 * 4_096)));
    assert_eq!(needle.nth(&haystack, haystack.len() / 4_096), None);

    // Case-insensitive ASCII uses the same precomputed byte table.
    let mixed = "aA".repeat(50_000);
    let needle = Needle::new(&format!("{}B", "A".repeat(1_000)));
    assert_eq!(needle.count(&mixed), 0);
    let needle = Needle::new("aAaA");
    assert_eq!(needle.count(&mixed), mixed.len() / 4);
    assert_eq!(needle.nth(&mixed, 1), Some((4, 8)));
    assert_eq!(needle.matches("xxAAaaYY"), [(2, 6)]);
}

#[test]
fn unicode_kmp_prefix_and_ring_reuse_preserve_folded_ranges() {
    // A non-ASCII haystack forces the folded character stream even for an
    // ASCII pattern; the precomputed failure table keeps it linear.
    let haystack = format!("é{}", "a".repeat(100_000));
    let needle = Needle::new(&format!("{}b", "a".repeat(1_000)));
    assert_eq!(needle.count(&haystack), 0);
    assert!(needle.matches("éaaaa").is_empty());
    let needle = Needle::new("aa");
    assert_eq!(needle.matches("éaaaa"), [(2, 4), (4, 6)]);
    assert_eq!(needle.nth("éaaaa", 1), Some((4, 6)));
    let needle = Needle::new("abab");
    assert_eq!(needle.matches("éabababab"), [(2, 6), (6, 10)]);

    // Multi-character Unicode folding: a match can start/end inside the
    // lowered expansion of an original character and still maps to the
    // whole character span.
    let needle = Needle::new("İa");
    assert_eq!(needle.matches("xİay"), [(1, 4)]);
    let needle = Needle::new("i\u{307}");
    assert_eq!(needle.matches("xi\u{307}y"), [(1, 4)]);
    let needle = Needle::new("型模型");
    assert_eq!(needle.matches("模型模型"), [(3, 12)]);

    // Reusing the same needle across calls (and the same scratch ring)
    // does not corrupt later scans or early-stopped iteration.
    let needle = Needle::new("模型");
    let text = "模型模型模型";
    assert_eq!(needle.matches(text), [(0, 6), (6, 12), (12, 18)]);
    assert_eq!(needle.matches("模型"), [(0, 6)]);
    assert_eq!(needle.nth(text, 1), Some((6, 12)));
    assert_eq!(needle.matches(text), [(0, 6), (6, 12), (12, 18)]);
}

#[test]
fn prefix_positions_stay_exact_after_result_count_changes() {
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Assistant("x zero".into()));
    transcript.push(Cell::Tool(Tool {
        id: "call".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some("none".into()),
        error: false,
        diff: None,
    }));
    transcript.push(Cell::Assistant("plain".into()));
    transcript.push(Cell::Assistant("x two".into()));
    let mut find = Find::new(
        "x",
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.position(), Some((1, 2)));
    assert_eq!(find.current_match().unwrap().cell, 0);
    assert!(find.step(true, &transcript));
    assert_eq!(find.position(), Some((2, 2)));
    let cell_three_match = find.current_match().unwrap();
    assert_eq!(cell_three_match.cell, 3);

    // The tool result gains three matches before the currently selected
    // cell; cached counts and prefix offsets must shift the current match
    // without rescanning its unchanged cell.
    let _ = transcript.update_tool("call", "x x x", false, None);
    find.refresh(&transcript);
    assert_eq!(find.last_refresh_scans(), 1);
    assert_eq!(find.total(), 5);
    assert_eq!(find.position(), Some((5, 5)));
    assert_eq!(find.current_match(), Some(cell_three_match));
    assert!(find.step(true, &transcript));
    assert!(find.wrapped);
    assert_eq!(find.position(), Some((1, 5)));
    assert_eq!(find.current_match().unwrap().cell, 0);
    assert!(find.step(true, &transcript));
    assert_eq!(find.position(), Some((2, 5)));
    let tool_match = find.current_match().unwrap();
    assert_eq!(
        (tool_match.cell, tool_match.field, tool_match.start),
        (1, FindField::ToolResult, 0)
    );
    assert!(find.step(true, &transcript));
    assert_eq!(find.current_match().unwrap().start, 2);
    assert!(find.step(true, &transcript));
    assert_eq!(find.current_match().unwrap().start, 4);
    assert!(find.step(true, &transcript));
    assert_eq!(find.position(), Some((5, 5)));
}

#[test]
fn find_reuses_cached_tool_target_and_name_mapping_across_queries() {
    use crate::transcript::{
        name_mapping_builds, reset_name_mapping_builds, reset_tool_argument_parses,
        tool_argument_parses,
    };
    let long_target = format!("{}b", "a".repeat(20_000));
    let long_result = format!("{}\nneedle result\n{}", "a".repeat(2_000), "b".repeat(100));
    reset_tool_argument_parses();
    reset_name_mapping_builds();
    let mut transcript = Transcript::new(8);
    transcript.push(Cell::Tool(Tool {
        id: "call".into(),
        name: "read_file".into(),
        arguments: serde_json::json!({
            "file_path": long_target.clone(),
            "prompt": "second target line",
        })
        .to_string(),
        output: Some(long_result),
        error: false,
        diff: None,
    }));
    assert_eq!(
        tool_argument_parses(),
        1,
        "tool target parsed once when the call arrives"
    );
    assert_eq!(
        name_mapping_builds(),
        1,
        "canonical-to-label mapping built once when the call arrives"
    );
    reset_tool_argument_parses();
    reset_name_mapping_builds();

    // Adversarial repetition on the cached target resolves the exact
    // trailing match without reparsing or remapping.
    let needle_text = format!("{}b", "a".repeat(1_000));
    let mut find = Find::new(
        &needle_text,
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.total(), 1);
    assert_eq!(find.position(), Some((1, 1)));
    assert_eq!(find.cached_cells(), 1);
    let target_match = find.current_match().unwrap();
    assert_eq!(target_match.field, FindField::ToolTarget);
    assert_eq!((target_match.start, target_match.end), (19_000, 20_001));
    assert_eq!(tool_argument_parses(), 0);
    assert_eq!(name_mapping_builds(), 0);

    // Repeated alias queries and requeries reuse the precomputed mapping.
    for query in ["Read File", "read_file", "read", "Read File"] {
        find.query.set(query);
        find.refresh(&transcript);
        assert_eq!(find.total(), 1, "{query}");
        assert_eq!(find.cached_cells(), 1, "{query}");
        assert_eq!(find.current_match().unwrap().field, FindField::ToolName);
        assert_eq!(tool_argument_parses(), 0, "{query}");
        assert_eq!(name_mapping_builds(), 0, "{query}");
    }
    // Query edits scan every retained cell once but only use cached facts.
    assert_eq!(find.last_refresh_scans(), 1);
    let alias_match = find.current_match().unwrap();
    assert_eq!((alias_match.start, alias_match.end), (0, 9));

    // A query edit scans both retained cells but only uses cached facts.
    transcript.push(Cell::Assistant("new needle".into()));
    find.query.set("Needle");
    find.refresh(&transcript);
    assert_eq!(
        find.last_refresh_scans(),
        2,
        "query edit rescans both cells"
    );
    assert_eq!(find.total(), 2);
    assert_eq!(find.current_match().unwrap().field, FindField::ToolResult);
    assert_eq!(find.current_match().unwrap().cell, 0);
    assert_eq!(tool_argument_parses(), 0);
    assert_eq!(name_mapping_builds(), 0);

    find.query.set("Read File");
    find.refresh(&transcript);
    assert_eq!(find.total(), 1);
    assert_eq!(find.current_match().unwrap().field, FindField::ToolName);
    assert_eq!(tool_argument_parses(), 0);
    assert_eq!(name_mapping_builds(), 0);

    // Updating the result rescans only that tool cell; cached target and
    // current alias match stay intact.
    let current = find.current_match().unwrap();
    let _ = transcript.update_tool("call", "changed result", false, None);
    find.refresh(&transcript);
    assert_eq!(find.last_refresh_scans(), 1);
    assert_eq!(find.position(), Some((1, 1)));
    assert_eq!(find.current_match(), Some(current));
    assert_eq!(tool_argument_parses(), 0);
    assert_eq!(name_mapping_builds(), 0);

    // Rendering a reveal and reading cached context reuse the same data.
    let height = transcript.height(
        80,
        crate::transcript::View {
            find: Some(current),
            ..Default::default()
        },
    );
    assert!(height > 0);
    assert!(transcript.find_row(&current).is_some());
    assert_eq!(
        transcript.tool_summary("call").as_deref(),
        Some(long_target.as_str())
    );
    assert_eq!(
        transcript
            .tool_label_context("call")
            .map(|(label, context)| (label.to_owned(), context.to_owned())),
        Some(("Read File".to_owned(), long_target.clone()))
    );
    assert_eq!(tool_argument_parses(), 0);
    assert_eq!(name_mapping_builds(), 0);
}

#[test]
fn long_result_lines_scan_linearly_and_resolve_exact_offsets() {
    let line = "a".repeat(200);
    let output = vec![line.as_str(); 1_000].join("\n");
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Tool(Tool {
        id: "call".into(),
        name: "bash".into(),
        arguments: r#"{"command":"check"}"#.into(),
        output: Some(output),
        error: false,
        diff: None,
    }));
    let needle_text = format!("{}b", "a".repeat(200));
    let mut find = Find::new(
        &needle_text,
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.total(), 0);
    assert_eq!(find.cached_cells(), 1);

    // A match on the last of many long lines keeps exact logical offsets
    // and stores one count for the cell rather than every line.
    let mut output_lines: Vec<String> = (0..1_000).map(|_| "a".repeat(200)).collect();
    output_lines.push(format!("tail needle {}", "a".repeat(200)));
    let output = output_lines.join("\n");
    let _ = transcript.update_tool("call", &output, false, None);
    find.query.set("needle");
    find.refresh(&transcript);
    assert_eq!(find.total(), 1);
    assert_eq!(find.cached_cells(), 1);
    let m = find.current_match().unwrap();
    assert_eq!(m.field, FindField::ToolResult);
    let expected = output.rfind("needle").unwrap();
    assert_eq!((m.start, m.end), (expected, expected + "needle".len()));
}

#[test]
fn unicode_dense_and_eviction_keep_exact_counts() {
    let mut transcript = Transcript::new(4);
    transcript.push(Cell::Assistant("模型 模型 x 模型".into()));
    transcript.push(Cell::Assistant("ok".into()));
    transcript.push(Cell::Assistant("tail 模型".into()));
    let mut find = Find::new(
        "模型",
        FindOrigin {
            tail: true,
            anchor: None,
            live_anchor: None,
        },
        transcript.revision(),
    );
    find.refresh(&transcript);
    assert_eq!(find.position(), Some((1, 4)));
    assert_eq!(find.current_match().unwrap().start, 0);
    find.step(true, &transcript);
    assert_eq!(find.current_match().unwrap().start, 7);
    find.step(true, &transcript);
    assert_eq!(find.current_match().unwrap().start, 16);
    find.step(true, &transcript);
    assert_eq!(find.current_match().unwrap().cell, 2);
    // Evict the oldest matching cell; the current surviving match stays
    // selected and counts shrink.
    transcript.push(Cell::Assistant("more".into()));
    transcript.push(Cell::Assistant("even more".into()));
    find.refresh(&transcript);
    assert_eq!(find.total(), 1);
    assert_eq!(find.current_match().unwrap().cell, 2);
}
