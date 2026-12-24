thread_local! {
    /// How many times this thread derived a paste's line count.
    pub(super) static LINE_COUNTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The marker's original derivation, kept as the reference semantics.
fn rescanned_lines(text: &str) -> usize {
    text.replace("\r\n", "\n")
        .bytes()
        .filter(|&b| b == b'\n' || b == b'\r')
        .count()
        + 1
}

#[test]
fn paste_line_count_matches_the_normalizing_scan() {
    for (text, lines) in [
        ("", 1),
        ("x", 1),
        ("\n", 2),
        ("a\n", 2),
        ("a\r\n", 2),
        ("a\r", 2),
        ("\r\r\n", 3),
        ("\n\r", 3),
        ("\r\n\r\n", 3),
        ("a\r\nb\rc\nd\n", 5),
        ("界\r\n\u{301}\r", 3),
    ] {
        assert_eq!(line_count(text), lines, "{text:?}");
        assert_eq!(rescanned_lines(text), lines, "{text:?}");
    }
    let mut seed = 5;
    for _ in 0..500 {
        let text: String = (0..roll(&mut seed, 12))
            .map(|_| ['\r', '\n', 'a', 'é'][roll(&mut seed, 4)])
            .collect();
        assert_eq!(line_count(&text), rescanned_lines(&text), "{text:?}");
    }
}

fn roll(seed: &mut u64, n: usize) -> usize {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (*seed >> 33) as usize % n
}

#[test]
fn markers_keep_their_text_for_mixed_and_trailing_breaks() {
    let mut c = Composer::default();
    assert!(c.paste_collapsed(""));
    assert!(c.collapsed_pastes().is_empty());
    assert!(c.paste_collapsed("a\r\nb\rc\nd\n"));
    assert!(c.paste_collapsed("tail\n"));
    assert!(c.paste_collapsed("one"));
    assert_eq!(
        c.layout(WIDE).rows,
        ["[Pasted text 1: 5 lines][Pasted text 2: 2 lines][Pasted text 3: 1 line]"]
    );
}

#[test]
fn repeated_layouts_reuse_the_paste_line_count() {
    let mut c = Composer::default();
    c.paste("ab");
    c.left();
    LINE_COUNTS.with(|n| n.set(0));
    assert!(c.paste_collapsed("x\r\ny\rz\n"));
    assert!(c.paste_collapsed("p\nq"));
    assert_eq!(LINE_COUNTS.with(|n| n.get()), 2, "once per paste");
    let marked = "a[Pasted text 1: 4 lines][Pasted text 2: 2 lines]b";
    let narrow = c.layout(4).rows;
    assert!(narrow.len() > 1);
    for _ in 0..3 {
        assert_eq!(c.layout(WIDE).rows, [marked]);
        assert_eq!(c.layout(4).rows, narrow);
    }
    // Moving, shifting the ranges, removing one and moving the whole
    // composer (as a per-session stash does) keep the counts aligned.
    assert!(!c.up(WIDE));
    c.home();
    c.insert('>');
    let mut stashed = std::mem::take(&mut c).clone();
    assert_eq!(
        stashed.layout(WIDE).rows,
        [">a[Pasted text 1: 4 lines][Pasted text 2: 2 lines]b"]
    );
    stashed.end();
    stashed.left();
    stashed.backspace();
    assert_eq!(stashed.layout(WIDE).rows, [">a[Pasted text 1: 4 lines]b"]);
    assert_eq!(LINE_COUNTS.with(|n| n.get()), 2, "layout rescanned a paste");
}

/// Per-layout cost with one collapsed paste at the production limit's
/// scale. Prints timings only; run with `--ignored --nocapture`.
#[test]
#[ignore = "measurement"]
fn measure_layout_with_a_large_collapsed_paste() {
    for mib in [1, 16, 128] {
        let text = "line\r\n".repeat(mib * 1024 * 1024 / 6);
        let started = std::time::Instant::now();
        let lines = std::hint::black_box(line_count(&text));
        let once = started.elapsed();
        let c = Composer {
            cursor: text.len(),
            collapsed: std::iter::once(0..text.len()).collect(),
            pastes: vec![Paste { id: 1, lines }],
            text,
            ..Composer::default()
        };
        let started = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(c.layout(80));
        }
        let each = started.elapsed() / 20;
        eprintln!("{mib} MiB: {once:?} once at paste, {each:?} per layout");
    }
}

#[test]
fn inline_paste_is_exact_safe_and_tracks_provenance() {
    let mut c = Composer::default();
    assert!(c.paste_exact("héllo"));
    assert_eq!(c.text(), "héllo");
    assert!(c.has_paste());
    assert!(!c.paste_exact("\u{202e}bad"));
    assert!(!c.paste_exact("a\rb"));
    assert_eq!(c.text(), "héllo");
    c.backspace();
    assert!(c.has_paste());
    c.clear();
    assert!(!c.has_paste());
}

#[test]
fn adjacent_blocks_keep_ids_and_hide_controls() {
    let mut c = Composer::default();
    assert!(c.paste_collapsed("a\rb\u{202e}"));
    assert!(c.paste_collapsed("界\r\nz"));
    assert_eq!(
        c.layout(80).rows,
        ["[Pasted text 1: 2 lines][Pasted text 2: 2 lines]"]
    );
    c.left();
    c.backspace();
    assert_eq!(c.layout(80).rows, ["[Pasted text 2: 2 lines]"]);
    assert_eq!(c.text(), "界\r\nz");
}

#[test]
fn vertical_navigation_never_enters_a_collapsed_paste() {
    let mut c = Composer::default();
    c.paste("abc\n");
    c.paste_collapsed("x\ny");
    c.paste("\nabc");
    assert!(c.up(WIDE));
    assert_eq!(c.paste_at_cursor(), Some("x\ny"));
    assert!(c.up(WIDE));
    assert!(c.down(WIDE));
    assert!(
        c.collapsed_pastes()
            .iter()
            .all(|r| c.cursor <= r.start || c.cursor >= r.end)
    );
}

#[test]
fn atomic_paste_preserves_text_and_edits_as_one_unit() {
    let mut c = Composer::default();
    c.paste("a");
    assert!(c.paste_collapsed("x\r\ny\t界"));
    assert_eq!(c.text(), "ax\r\ny\t界");
    assert_eq!(c.paste_at_cursor(), Some("x\r\ny\t界"));
    assert_eq!(c.layout(80).rows, ["a[Pasted text 1: 2 lines]"]);
    c.left();
    c.delete();
    assert_eq!(c.text(), "a");
    assert!(c.collapsed_pastes().is_empty());
    assert!(!c.paste_collapsed(&"x".repeat(LIMIT)));
    assert_eq!(c.text(), "a");
}

#[test]
fn search_keeps_a_wide_query_and_its_caret_in_view() {
    let mut composer = Composer::default();
    composer.paste("abc界界");
    assert_eq!(composer.search_window(5), ("界界", 4));
    composer.home();
    assert_eq!(composer.search_window(5), ("abc界", 0));
}
use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[test]
fn edits_by_character_not_byte() {
    let mut composer = Composer::default();
    composer.paste("aé漢🙂b");
    composer.left();
    composer.backspace();
    composer.home();
    composer.right();
    composer.delete();
    assert_eq!(composer.text(), "a漢b");
    composer.end();
    composer.insert('\u{7}');
    composer.paste("x\r\ny\tz");
    assert_eq!(composer.text(), "a漢bx\ny    z");
}

/// Wide enough that visual rows are logical lines.
const WIDE: usize = 200;

fn at(text: &str, cursor: usize) -> Composer {
    let mut composer = Composer::default();
    composer.set(text);
    composer.cursor = cursor;
    composer
}

#[test]
fn drag_preserves_undrawn_breaks_and_snaps_wide_glyphs() {
    let c = at("abc def\n界e\u{301}🧑‍💻", 0);
    let layout = c.layout(4);
    assert_eq!(layout.rows, ["abc", "def", "界e\u{301}", "🧑‍💻"]);
    let start = Point { row: 0, col: 2 };
    let end = Point { row: 2, col: 1 };
    let selected = layout.selection_range(start, end).unwrap();
    assert_eq!(layout.selection_range(end, start), Some(selected.clone()));
    assert_eq!(&c.text()[selected.source.clone()], "c def\n界");
    assert_eq!(layout.selected_row(0, &selected), Some(2..3));
    assert_eq!(layout.selected_row(1, &selected), Some(0..3));
    assert_eq!(layout.selected_row(2, &selected), Some(0.."界".len()));
    assert_eq!(layout.selected_row(3, &selected), None);
    assert_eq!(layout.selection_range(end, end), None);

    let selected = layout
        .selection_range(Point { row: 2, col: 1 }, Point { row: 3, col: 1 })
        .unwrap();
    assert_eq!(&c.text()[selected.source.clone()], "界e\u{301}🧑‍💻");
    assert_eq!(layout.selected_row(3, &selected), Some(0.."🧑‍💻".len()));

    // Undrawn breaks can be selected without tinting visual padding.
    for (row, expected) in [(0, " "), (1, "\n")] {
        let selected = layout
            .selection_range(
                Point { row, col: 4 },
                Point {
                    row: row + 1,
                    col: 0,
                },
            )
            .unwrap();
        assert_eq!(&c.text()[selected.source.clone()], expected);
        assert_eq!(layout.selected_row(row, &selected), None);
        assert_eq!(layout.selected_row(row + 1, &selected), None);
    }
}

#[test]
fn padding_and_synthetic_eof_row_do_not_add_bytes() {
    let layout = at("ab\n1234", 7).layout(4);
    assert_eq!(layout.rows, ["ab", "1234", ""]);
    assert_eq!(layout.cursor, (2, 0));
    assert_eq!(
        layout.selection_range(Point { row: 0, col: 2 }, Point { row: 0, col: 5 }),
        None
    );
    let selected = layout
        .selection_range(Point { row: 1, col: 3 }, Point { row: 2, col: 3 })
        .unwrap();
    assert_eq!(selected.source, 6..7);
    assert_eq!(layout.selected_row(1, &selected), Some(3..4));
    assert_eq!(layout.selected_row(2, &selected), None);
    assert_eq!(
        layout.selection_range(Point { row: 1, col: 4 }, Point { row: 2, col: 0 }),
        None
    );
}

#[test]
fn word_selection_joins_only_byte_contiguous_rows() {
    let c = at("alpha_beta\nx zz 界!", 0);
    let layout = c.layout(4);
    assert_eq!(layout.rows, ["alph", "a_be", "ta", "x zz", "界!"]);
    let word = layout.word_at(Point { row: 1, col: 1 }).unwrap();
    assert_eq!(&c.text()[word.source.clone()], "alpha_beta");
    assert_eq!(layout.word_at(Point { row: 0, col: 0 }), Some(word.clone()));
    assert_eq!(layout.word_at(Point { row: 2, col: 1 }), Some(word));
    for (row, col, expected) in [(3, 0, "x"), (3, 2, "zz"), (4, 1, "界"), (4, 2, "!")] {
        let word = layout.word_at(Point { row, col }).unwrap();
        assert_eq!(&c.text()[word.source], expected);
    }
    assert_eq!(layout.word_at(Point { row: 3, col: 1 }), None);
    assert_eq!(layout.word_at(Point { row: 4, col: 3 }), None);
}

#[test]
fn wrapped_marker_intersection_selects_exactly_one_atomic_paste() {
    let mut c = at("a", 1);
    assert!(c.paste_collapsed("raw\r\n🧑‍💻"));
    assert!(c.paste_collapsed("different\nexact"));
    c.paste("b");
    let layout = c.layout(8);
    let expected = "raw\r\n🧑‍💻";
    // Hit every drawn cell of the first marker, including continuation
    // rows and spaces, to lock down consistent word and drag expansion.
    let marker = &layout.segments[1].display;
    for (row, (offset, text)) in layout.starts.iter().zip(&layout.rows).enumerate() {
        for col in 0..text.len() {
            if marker.contains(&(offset + col)) {
                let from = Point { row, col };
                let to = Point { row, col: col + 1 };
                let word = layout.word_at(from).unwrap();
                assert_eq!(&c.text()[word.source.clone()], expected);
                assert_eq!(layout.selection_range(from, to), Some(word.clone()));
                assert_eq!(
                    layout.selected_row(row, &word),
                    Some(
                        marker.start.saturating_sub(*offset)..(marker.end - offset).min(text.len())
                    )
                );
            }
        }
    }
    let all = layout
        .selection_range(
            Point { row: 0, col: 0 },
            Point {
                row: layout.rows.len() - 1,
                col: 8,
            },
        )
        .unwrap();
    assert_eq!(&c.text()[all.source], "araw\r\n🧑‍💻different\nexactb");
}

#[test]
fn revision_changes_only_for_edits_and_explicit_resets() {
    let mut c = Composer::default();
    let mut previous = c.revision();
    for mutate in [
        |c: &mut Composer| c.insert('a'),
        |c: &mut Composer| c.paste("é"),
        |c: &mut Composer| assert!(c.paste_exact("b")),
        |c: &mut Composer| assert!(c.paste_collapsed("c\nd")),
        |c: &mut Composer| c.backspace(),
        |c: &mut Composer| c.clear(),
        |c: &mut Composer| c.set(""),
    ] {
        mutate(&mut c);
        assert!(c.revision() > previous);
        previous = c.revision();
    }
    c.left();
    c.right();
    c.delete();
    c.backspace();
    c.insert('\u{7}');
    assert!(c.paste_exact(""));
    assert!(c.paste_collapsed(""));
    assert!(!c.paste_exact("\r"));
    assert!(!c.paste_collapsed(&"a".repeat(LIMIT + 1)));
    assert_eq!(c.revision(), previous);
}

#[test]
fn left_and_right_step_over_whole_graphemes() {
    // A zero-width joiner belongs to the letter before it.
    for cluster in [
        "e\u{301}",
        "👩\u{200d}💻",
        "👍🏽",
        "🇪🇸",
        "❤\u{fe0f}",
        "漢",
        "a\u{200d}",
    ] {
        let text = format!("x{cluster}y");
        let mut composer = at(&text, 1);
        composer.right();
        assert_eq!(composer.cursor, 1 + cluster.len(), "{cluster:?}");
        composer.left();
        assert_eq!(composer.cursor, 1, "{cluster:?}");
    }
    // A zero-width space is a grapheme of its own: one stop, no cells.
    let mut composer = at("a\u{200b}b", 1);
    composer.right();
    assert_eq!(composer.cursor, 1 + '\u{200b}'.len_utf8());
    // Two flags side by side are two graphemes, not one or four.
    let mut composer = at("🇪🇸🇫🇷", 0);
    composer.right();
    assert_eq!(composer.cursor, "🇪🇸".len());
}

#[test]
fn backspace_and_delete_remove_one_whole_grapheme() {
    for cluster in ["e\u{301}", "👩\u{200d}💻", "👍🏽", "🇪🇸", "❤\u{fe0f}"] {
        let text = format!("ab{cluster}cd");
        let mut composer = at(&text, 2 + cluster.len());
        composer.backspace();
        assert_eq!(composer.text(), "abcd", "{cluster:?}");
        assert_eq!(composer.cursor, 2);
        let mut composer = at(&text, 2);
        composer.delete();
        assert_eq!(composer.text(), "abcd", "{cluster:?}");
        assert_eq!(composer.cursor, 2);
    }
}

#[test]
fn word_motion_and_kills_never_split_a_grapheme() {
    let mut composer = at("hola 👩\u{200d}💻ok café\u{301} fin", 0);
    composer.word_right();
    composer.word_right();
    assert_eq!(&composer.text()[..composer.cursor], "hola 👩\u{200d}💻ok");
    composer.end();
    composer.word_left();
    composer.word_left();
    assert_eq!(&composer.text()[composer.cursor..], "café\u{301} fin");
    composer.end();
    composer.delete_word();
    composer.delete_word();
    assert_eq!(composer.text(), "hola 👩\u{200d}💻ok ");
}

#[test]
fn the_caret_snaps_to_a_boundary_when_an_edit_joins_graphemes() {
    // A combining mark at the very start has no base. Typing a base in
    // front of it makes one cluster; the caret moves past the whole of it
    // so the next key still lands after what was typed.
    let mut composer = at("\u{301}x", 0);
    composer.insert('e');
    assert_eq!(composer.text(), "e\u{301}x");
    assert_eq!(composer.cursor, "e\u{301}".len());
    composer.insert('!');
    assert_eq!(composer.text(), "e\u{301}!x");
}

#[test]
fn up_and_down_move_by_visual_row_and_keep_the_column() {
    // Soft-wrapped at 10: "the quick" / "brown fox" / "jumps".
    let mut composer = at("the quick brown fox jumps", 0);
    composer.end();
    assert_eq!(composer.layout(10).cursor, (2, 5));
    assert!(composer.up(10));
    assert_eq!(composer.layout(10).cursor, (1, 5));
    assert!(composer.up(10));
    assert_eq!(composer.layout(10).cursor, (0, 5));
    assert!(!composer.up(10), "the first row hands Up to history");
    assert!(composer.down(10));
    assert!(composer.down(10));
    assert!(!composer.down(10), "the last row hands Down to history");
    assert_eq!(composer.layout(10).cursor, (2, 5));
}

#[test]
fn the_preferred_column_survives_shorter_rows() {
    let mut composer = at("a long first line\nab\nanother long line", 0);
    for _ in 0..12 {
        composer.right();
    }
    assert_eq!(composer.layout(WIDE).cursor, (0, 12));
    assert!(composer.down(WIDE));
    assert_eq!(
        composer.layout(WIDE).cursor,
        (1, 2),
        "clamped to the short row"
    );
    assert!(composer.down(WIDE));
    assert_eq!(composer.layout(WIDE).cursor, (2, 12), "column restored");
    // Any other move forgets it.
    composer.left();
    assert!(composer.up(WIDE));
    assert_eq!(composer.layout(WIDE).cursor, (1, 2));
    assert!(composer.up(WIDE));
    assert_eq!(composer.layout(WIDE).cursor, (0, 11));
}

#[test]
fn visual_rows_with_wide_text_land_on_a_grapheme() {
    // At 6 columns: "漢字" / "漢字漢" / "字" (each 漢 or 字 is 2 wide).
    let mut composer = at("漢字 漢字漢字", 0);
    composer.right(); // after the first 漢: column 2
    assert!(composer.down(6));
    assert_eq!(composer.layout(6).cursor, (1, 2));
    composer.right(); // column 4
    assert!(composer.down(6));
    assert_eq!(
        composer.layout(6).cursor,
        (2, 2),
        "clamped after the only 字"
    );
    // A goal in the middle of a wide glyph lands before it.
    let mut composer = at("ab 漢字", 0);
    composer.right(); // column 1
    assert!(composer.down(3));
    assert_eq!(composer.layout(3).cursor, (1, 0));
}

#[test]
fn soft_and_hard_breaks_mix_predictably() {
    // "one two" wraps at 4; then a hard newline and a short line.
    let mut composer = at("one two\nx", 0);
    assert!(composer.down(4));
    assert_eq!(composer.layout(4).cursor, (1, 0), "to the wrapped row");
    assert!(composer.down(4));
    assert_eq!(composer.layout(4).cursor, (2, 0), "across the newline");
    assert!(!composer.down(4));
}

/// A draft with two collapsed pastes (consecutive and separated) whose
/// markers wrap over several rows at narrow widths.
fn pasted_draft() -> Composer {
    let mut composer = Composer::default();
    composer.paste("ab ");
    composer.paste_collapsed("x\ny\nz");
    composer.paste_collapsed("1\n2");
    composer.paste(" cd ");
    composer.paste_collapsed("p\nq\nr\ns");
    composer.paste(" ef");
    composer
}

#[test]
fn vertical_moves_over_wrapped_markers_always_make_progress() {
    for width in 2..=30 {
        let mut composer = pasted_draft();
        let text = composer.text().to_owned();
        composer.cursor = 0;
        composer.goal = None;
        let rows = composer.layout(width).rows.len();
        // Down to the end: every success moves to a later drawn row.
        let mut steps = 0;
        loop {
            let (row, cursor) = (composer.layout(width).cursor.0, composer.cursor);
            if !composer.down(width) {
                break;
            }
            steps += 1;
            assert!(steps <= rows, "width {width}: Down never ends");
            assert_ne!(
                composer.cursor, cursor,
                "width {width}: Down reported a move but stayed"
            );
            assert!(
                composer.layout(width).cursor.0 > row,
                "width {width}: Down did not go down"
            );
            assert!(
                valid(&composer, composer.cursor),
                "width {width}: inside a paste"
            );
        }
        // And back up to the first row; then Up belongs to history.
        let mut steps = 0;
        loop {
            let (row, cursor) = (composer.layout(width).cursor.0, composer.cursor);
            if !composer.up(width) {
                break;
            }
            steps += 1;
            assert!(steps <= rows, "width {width}: Up never ends");
            assert_ne!(
                composer.cursor, cursor,
                "width {width}: Up reported a move but stayed"
            );
            assert!(
                composer.layout(width).cursor.0 < row,
                "width {width}: Up did not go up"
            );
            assert!(
                valid(&composer, composer.cursor),
                "width {width}: inside a paste"
            );
        }
        assert_eq!(
            composer.layout(width).cursor.0,
            0,
            "width {width}: Up stopped short"
        );
        assert_eq!(
            composer.text(),
            text,
            "width {width}: navigation edited the draft"
        );
        assert_eq!(composer.collapsed_pastes().len(), 3);
    }
}

#[test]
fn vertical_moves_step_over_a_collapsed_paste() {
    let mut composer = Composer::default();
    composer.paste("first line here");
    composer.paste("\n");
    composer.paste_collapsed("one\ntwo\nthree");
    composer.paste(" tail\nlast line here");
    // Column 5 on the last row; the row above starts with the marker.
    composer.home();
    for _ in 0..5 {
        composer.right();
    }
    assert!(composer.up(WIDE));
    let range = composer.collapsed_pastes()[0].clone();
    assert!(composer.cursor <= range.start || composer.cursor >= range.end);
    assert!(composer.up(WIDE));
    assert_eq!(composer.layout(WIDE).cursor, (0, 5));
    assert_eq!(
        composer.text().matches("one\ntwo\nthree").count(),
        1,
        "paste intact"
    );
}

/// Every position the caret can reach: grapheme boundaries outside
/// collapsed pastes, and the edges of those pastes.
fn valid(composer: &Composer, at: usize) -> bool {
    if composer
        .collapsed
        .iter()
        .any(|r| r.start < at && at < r.end)
    {
        return false;
    }
    composer
        .collapsed
        .iter()
        .any(|r| r.start == at || r.end == at)
        || unicode_segmentation::GraphemeCursor::new(at, composer.text.len(), true)
            .is_boundary(&composer.text, 0)
            .unwrap_or(false)
}

#[test]
fn generated_edits_keep_the_caret_valid_and_the_text_intact() {
    const KEYS: [&str; 11] = [
        "left",
        "right",
        "up",
        "down",
        "backspace",
        "delete",
        "word_left",
        "word_right",
        "insert",
        "paste",
        "collapsed",
    ];
    let mut seed: u64 = 11;
    let mut roll = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for round in 0..300 {
        let length = 1 + roll(10);
        let mut seed_text = String::new();
        for _ in 0..length {
            seed_text.push_str(PIECES[roll(PIECES.len())]);
        }
        let width = [1, 2, 3, 5, 8, 13, 40][roll(7)];
        let mut composer = at(&seed_text, 0);
        composer.cursor = composer.text.len();
        for step in 0..40 {
            let key = KEYS[roll(KEYS.len())];
            let before = composer.text.clone();
            let cursor = composer.cursor;
            match key {
                "left" => composer.left(),
                "right" => composer.right(),
                "up" => {
                    let row = composer.layout(width).cursor.0;
                    if composer.up(width) {
                        // One row up, or more past rows wholly inside a
                        // wrapped paste marker; never staying put.
                        let now = composer.layout(width).cursor.0;
                        assert!(now < row, "{round}/{step} up from {row} to {now}");
                        if composer.draws_plainly() {
                            assert_eq!(now + 1, row, "{round}/{step} up");
                        }
                    }
                }
                "down" => {
                    let row = composer.layout(width).cursor.0;
                    if composer.down(width) {
                        let now = composer.layout(width).cursor.0;
                        assert!(now > row, "{round}/{step} down from {row} to {now}");
                        if composer.draws_plainly() {
                            assert_eq!(now, row + 1, "{round}/{step} down");
                        }
                    }
                }
                "backspace" => {
                    composer.backspace();
                    // One contiguous stretch ending at the old caret went
                    // away; nothing else changed. The caret is at or after
                    // where it started (it settles forward if the edit
                    // joined two graphemes).
                    let gone = before.len() - composer.text.len();
                    let from = cursor - gone;
                    assert_eq!(&before[..from], &composer.text[..from], "{round}/{step}");
                    assert_eq!(&before[cursor..], &composer.text[from..], "{round}/{step}");
                    assert!(composer.cursor >= from, "{round}/{step}");
                }
                "delete" => {
                    composer.delete();
                    let gone = before.len() - composer.text.len();
                    assert_eq!(
                        &before[..cursor],
                        &composer.text[..cursor],
                        "{round}/{step}"
                    );
                    assert_eq!(
                        &before[cursor + gone..],
                        &composer.text[cursor..],
                        "{round}/{step}"
                    );
                    assert!(composer.cursor >= cursor, "{round}/{step}");
                }
                "word_left" => composer.word_left(),
                "word_right" => composer.word_right(),
                "insert" => composer.insert(['a', ' ', '漢', '\u{301}', '\n'][roll(5)]),
                "paste" => {
                    let piece = PIECES[roll(PIECES.len())];
                    composer.paste_exact(piece);
                }
                _ => {
                    let lines = 2 + roll(3);
                    composer.paste_collapsed(&vec!["pasted"; lines].join("\n"));
                }
            }
            assert!(
                valid(&composer, composer.cursor),
                "{round}/{step} {key}: {:?} at {}",
                composer.text,
                composer.cursor
            );
            assert_eq!(composer.pastes.len(), composer.collapsed.len());
            for (range, paste) in composer.collapsed.iter().zip(&composer.pastes) {
                let lines = rescanned_lines(&composer.text[range.clone()]);
                assert_eq!(paste.lines, lines, "{round}/{step} {key}");
            }
            let layout = composer.layout(width);
            assert!(layout.cursor.0 < layout.rows.len() && layout.cursor.1 <= width.max(1));
        }
    }
}

#[test]
fn moves_between_lines_keeping_the_column() {
    let mut composer = Composer::default();
    composer.paste("first line\nab\nthird line");
    assert!(composer.up(WIDE));
    assert!(composer.up(WIDE));
    assert!(!composer.up(WIDE));
    composer.end();
    assert!(composer.down(WIDE));
    composer.insert('!');
    assert_eq!(composer.text(), "first line\nab!\nthird line");
    assert!(composer.down(WIDE));
    assert!(!composer.down(WIDE));
}

#[test]
fn word_and_line_kills() {
    let mut composer = Composer::default();
    composer.paste("hello big  world");
    composer.delete_word();
    assert_eq!(composer.text(), "hello big  ");
    composer.word_left();
    composer.kill_line_end();
    assert_eq!(composer.text(), "hello ");
    composer.kill_line_start();
    assert!(composer.is_empty());
}

#[test]
fn layout_wraps_at_words_without_leading_spaces() {
    let mut composer = Composer::default();
    composer.set("the quick brown fox");
    let layout = composer.layout(10);
    assert_eq!(layout.rows, ["the quick", "brown fox"]);
    assert_eq!(layout.cursor, (1, 9));
    // A caret on the soft break starts the next row.
    composer.home();
    for _ in 0.."the quick ".len() {
        composer.right();
    }
    assert_eq!(composer.layout(10).cursor, (1, 0));
    // On the space that ended a row, it stays at the end of that row.
    composer.left();
    assert_eq!(composer.layout(10).cursor, (0, 9));
}

#[test]
fn layout_breaks_long_words_and_wide_text() {
    let mut composer = Composer::default();
    composer.set("go supercalifragilistic now");
    assert_eq!(
        composer.layout(8).rows,
        ["go", "supercal", "ifragili", "stic now", ""],
        "the caret after a full row gets a fresh one"
    );
    composer.home();
    assert_eq!(
        composer.layout(8).rows,
        ["go", "supercal", "ifragili", "stic now"]
    );
    composer.set("漢字 漢字漢字");
    let layout = composer.layout(6);
    assert_eq!(layout.rows, ["漢字", "漢字漢", "字"]);
    assert_eq!(layout.cursor, (2, 2));
    // A full final row moves the caret to a fresh row, not onto the border.
    composer.set("abc def");
    assert_eq!(composer.layout(7).cursor, (1, 0));
    // Trailing spaces never push the caret past the row.
    composer.set("abc      ");
    let layout = composer.layout(5);
    assert!(layout.cursor.1 <= 5, "{:?}", layout.cursor);
}

fn rows(text: &str, width: usize) -> Vec<String> {
    let mut composer = Composer::default();
    composer.set(text);
    composer.layout(width).rows
}

#[test]
fn layout_keeps_indentation_and_whitespace_as_typed() {
    assert_eq!(rows("    let x = 1;", 40), ["    let x = 1;"]);
    assert_eq!(rows("a\n\n  b", 10), ["a", "", "  b", ""][..3]);
    // A run of spaces stays visible across rows; the space at each soft
    // break is the only one not drawn (here, the last before "efgh").
    assert_eq!(rows("abcd      efgh", 5), ["abcd ", "    ", "efgh"]);
    // The space at which a full row overflows hangs, undrawn.
    assert_eq!(rows("abcde fgh", 5), ["abcde", "fgh"]);
    // Spaces before a break are drawn; only the breaking one is not.
    assert_eq!(rows("ab   cdefg", 6), ["ab  ", "cdefg"]);
    let mut composer = Composer::default();
    composer.set("keep   these\tspaces  ");
    composer.layout(4);
    assert_eq!(
        composer.text(),
        "keep   these\tspaces  ",
        "layout never edits"
    );
}

#[test]
fn layout_keeps_graphemes_whole_and_measures_them_as_drawn() {
    assert_eq!(
        rows("cafe\u{301} au lait", 5),
        ["cafe\u{301}", "au", "lait"]
    );
    let family = "👩\u{200d}💻";
    assert_eq!(
        rows(&family.repeat(3), 4),
        [family.repeat(2), family.to_owned()]
    );
    let heart = "❤\u{fe0f}";
    assert_eq!(
        rows(&heart.repeat(3), 4),
        [heart.repeat(2), heart.to_owned()]
    );
    assert_eq!(rows("🇪🇸🇪🇸", 3), ["🇪🇸", "🇪🇸"]);
    // Left steps over the base and its combining mark together.
    let mut composer = Composer::default();
    composer.set("xe\u{301}");
    composer.left();
    assert_eq!(composer.layout(10).cursor, (0, 1));
    composer.left();
    assert_eq!(composer.layout(10).cursor, (0, 0));
}

#[test]
fn narrow_widths_never_overflow_the_caret() {
    for width in 0..4 {
        for text in ["漢a漢", "a b", "  ", "👩\u{200d}💻x", "x\n\ny"] {
            let mut composer = Composer::default();
            composer.set(text);
            loop {
                let layout = composer.layout(width);
                assert!(layout.cursor.0 < layout.rows.len(), "{text:?} {width}");
                assert!(layout.cursor.1 <= width.max(1), "{text:?} {width}");
                if composer.cursor == 0 {
                    break;
                }
                composer.left();
            }
        }
    }
}

/// Pieces for generated drafts: words, runs of spaces, newlines, and
/// wide, combining and joined text.
const PIECES: [&str; 14] = [
    "a",
    "word",
    " ",
    "  ",
    "     ",
    "\n",
    "漢",
    "e\u{301}",
    "👩\u{200d}💻",
    "❤\u{fe0f}",
    "supercalifragilistic",
    "-",
    "\t",
    "\r\n",
];

fn sample(seed: &mut u64, length: usize) -> String {
    (0..length)
        .map(|_| {
            *seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            PIECES[(*seed >> 33) as usize % PIECES.len()]
        })
        .collect()
}

#[test]
fn wrapping_invariants_hold_for_generated_drafts() {
    let mut seed = 7;
    for _ in 0..150 {
        let length = 1 + (seed >> 40) as usize % 16;
        let text = sample(&mut seed, length);
        for width in [1, 2, 3, 5, 8, 13, 40] {
            for line in text.split('\n') {
                let ranges = wrap(line, width);
                // Rows are in order, gaps are exactly one break space, and
                // together they hold the whole line.
                assert_eq!(ranges[0].0, 0);
                assert_eq!(ranges.last().unwrap().1, line.len());
                for pair in ranges.windows(2) {
                    let gap = &line[pair[0].1..pair[1].0];
                    assert!(gap.is_empty() || gap == " ", "{line:?} {width} {ranges:?}");
                }
                for &(start, end) in &ranges {
                    let row = &line[start..end];
                    let single = row.graphemes(true).count() <= 1;
                    assert!(row.width() <= width || single, "{row:?} wider than {width}");
                }
            }
            // The caret walks forward through the rows without jumping back.
            let mut composer = Composer::default();
            composer.set(&text);
            composer.cursor = 0;
            let mut last = (0, 0);
            loop {
                let layout = composer.layout(width);
                assert!(layout.cursor.0 < layout.rows.len());
                assert!(layout.cursor.1 <= width);
                assert!(
                    layout.cursor >= last,
                    "{text:?} {width}: {last:?} then {:?}",
                    layout.cursor
                );
                last = layout.cursor;
                if composer.cursor == composer.text.len() {
                    break;
                }
                composer.right();
            }
        }
    }
}

#[test]
fn layout_wraps_and_tracks_the_cursor() {
    let mut composer = Composer::default();
    composer.paste("abcdef\n漢漢漢");
    let layout = composer.layout(4);
    assert_eq!(layout.rows, ["abcd", "ef", "漢漢", "漢"]);
    assert_eq!(layout.cursor, (3, 2));
    composer.paste("xy");
    assert_eq!(composer.layout(4).cursor, (4, 0));
    composer.home();
    assert_eq!(composer.layout(4).cursor, (2, 0));
}

#[test]
fn undo_steps_back_by_word_and_by_edit() {
    let mut c = Composer::default();
    for ch in "one two".chars() {
        c.insert(ch);
    }
    c.paste_collapsed(" a\nb");
    c.kill_line_start();
    assert!(c.undo());
    assert!(c.has_paste() && c.text() == "one two a\nb");
    assert!(c.undo());
    assert_eq!(c.text(), "one two");
    assert!(c.undo());
    assert_eq!(c.text(), "one ");
    assert!(c.undo());
    assert!(c.is_empty() && !c.undo());
    // An edit that changed nothing is not a step.
    c.insert('x');
    c.home();
    c.backspace();
    assert!(c.undo());
    assert!(c.is_empty());
}

#[test]
fn undo_history_is_bounded() {
    let mut c = Composer::default();
    for _ in 0..UNDO_STEPS * 2 {
        c.paste("x ");
    }
    assert_eq!(c.undo.len(), UNDO_STEPS);
}

#[test]
fn a_killed_paste_yanks_back_as_the_same_block() {
    let mut c = Composer::default();
    let mut kills = KillRing::default();
    c.paste_collapsed("a\tb\nc");
    kills.kill(&mut c, true, Composer::delete_word);
    assert!(c.is_empty());
    assert_eq!(kills.yank(&mut c), Ok(()));
    assert_eq!(c.collapsed_pastes().len(), 1);
    assert_eq!(c.text(), "a\tb\nc");
    assert!(!c.is_visible_single_line());
}

fn blocks(c: &Composer) -> Vec<&str> {
    c.collapsed.iter().map(|r| &c.text[r.clone()]).collect()
}

#[test]
fn a_block_is_one_word_whatever_its_text() {
    for block in ["l1\nl2\n", "l1\nl2", " \n ", "a b\nc"] {
        let mut c = Composer::default();
        c.paste("please check ");
        c.paste_collapsed(block);
        c.word_left();
        assert_eq!(c.cursor, "please check ".len(), "{block:?}");
        c.word_right();
        assert_eq!(c.cursor, c.text.len(), "{block:?}");
        for cut in [Composer::delete_word, Composer::delete_word_left] {
            let mut c = c.clone();
            cut(&mut c);
            assert_eq!(c.text(), "please check ", "{block:?}");
        }
        c.word_left();
        c.delete_word_right();
        assert_eq!(c.text(), "please check ", "{block:?}");
        // A word that touches a block ends at it.
        let mut c = at("ab", 2);
        c.paste_collapsed(block);
        c.paste("cd");
        c.delete_word();
        assert_eq!(c.text(), format!("ab{block}"));
        c.home();
        c.word_right();
        assert_eq!(c.cursor, 2);
    }
}

#[test]
fn words_stop_at_punctuation_except_for_ctrl_w() {
    let mut c = at("see src/utils/foo_bar.ts", 24);
    let mut stops = Vec::new();
    while c.cursor > 0 {
        c.word_left();
        stops.push(c.cursor);
    }
    assert_eq!(stops, [22, 18, 14, 8, 4, 0]);
    c.word_right();
    c.word_right();
    assert_eq!(c.cursor, 7);
    c.delete_word_right();
    assert_eq!(c.text(), "see src/foo_bar.ts");
    c.end();
    c.delete_word_left();
    assert_eq!(c.text(), "see src/foo_bar.");
    c.delete_word();
    assert_eq!(c.text(), "see ");
    // Without spaces, each Chinese character and each kana run is a word.
    let mut c = at("漢字カタカナひらがなab", 0);
    let mut words = Vec::new();
    while c.cursor < c.text.len() {
        let from = c.cursor;
        c.word_right();
        words.push(c.text[from..c.cursor].to_owned());
    }
    assert_eq!(words, ["漢", "字", "カタカナ", "ひらがな", "ab"]);
}

#[test]
fn tabs_stay_exact_and_move_as_one() {
    let mut c = Composer::default();
    assert!(c.paste_exact("a\tb\r\n\t\tc"));
    assert_eq!(c.text(), "a\tb\r\n\t\tc");
    let layout = c.layout(40);
    assert_eq!(layout.rows, ["a    b", "        c"]);
    assert_eq!(layout.cursor, (1, 9));
    // Clicks land on the nearer edge of the tab.
    for (col, at) in [(0, 0), (1, 1), (2, 1), (3, 2), (4, 2), (5, 2), (6, 3)] {
        assert_eq!(layout.source_at(Point { row: 0, col }), Some(at), "{col}");
    }
    assert_eq!(layout.word_at(Point { row: 0, col: 2 }), None);
    let word = layout.word_at(Point { row: 0, col: 5 }).unwrap();
    assert_eq!(word.source, 2..3);
    // A drag over part of a tab takes it whole; over the break, the CRLF.
    let drag = |from: (usize, usize), to: (usize, usize)| {
        let point = |(row, col)| Point { row, col };
        let range = layout.selection_range(point(from), point(to)).unwrap();
        c.text()[range.source].to_owned()
    };
    assert_eq!(drag((0, 2), (0, 3)), "\t");
    assert_eq!(drag((0, 5), (1, 1)), "b\r\n\t");
    // Up from column 9 clamps to the end; column 4 of a tab is no stop.
    assert!(c.up(40));
    assert_eq!(c.layout(40).cursor, (0, 6));
    c.left();
    c.left();
    assert_eq!(c.cursor, 1);
    c.right();
    c.backspace();
    assert_eq!(c.text(), "ab\r\n\t\tc");
    c.end();
    c.delete();
    assert_eq!(c.text(), "ab\t\tc", "a CRLF goes at once");
    c.home();
    c.kill_line_end();
    assert!(c.is_empty());
}

#[test]
#[ignore = "measurement"]
fn measure_layout_with_many_tabs() {
    let c = at(&"\tlet x = 1;\n".repeat(4_000), 0);
    let plain = at(&"    let x = 1;\n".repeat(4_000), 0);
    for (name, mut c) in [("tabs", c), ("spaces", plain)] {
        let started = std::time::Instant::now();
        for _ in 0..10 {
            std::hint::black_box(c.layout(80));
        }
        let layout = started.elapsed() / 10;
        let started = std::time::Instant::now();
        for _ in 0..10 {
            c.down(80);
        }
        eprintln!(
            "{name}: {layout:?} per layout, {:?} per Down",
            started.elapsed() / 10
        );
    }
}

#[test]
fn short_pastes_stay_inline_and_exact() {
    for text in [
        "one line\n",
        "a\nb\nc",
        "a\nb\nc\n",
        "a\r\nb",
        "a\r\nb\r\nc\r\n",
        "a\tb",
        "cafe\u{301}",
        "ok ❤\u{fe0f}",
        "👩\u{200d}💻",
        "각",
        &"x".repeat(800),
    ] {
        let mut c = Composer::default();
        assert!(c.paste_text(text));
        assert!(blocks(&c).is_empty(), "{text:?}");
        assert_eq!(c.text(), text);
        assert!(c.has_paste());
    }
    for text in [
        "a\nb\nc\nd",
        &"x".repeat(801),
        "a\rb",
        "a\u{1b}[31m",
        "\u{202e}abc",
        "\u{301}x",
        "a\u{200b}b",
        "a\u{200d}b",
        "a\u{200c}b",
        "a\u{e0100}b",
        "a\u{e0041}b",
        "a\u{3164}b",
    ] {
        let mut c = Composer::default();
        assert!(c.paste_text(text));
        assert_eq!(blocks(&c), [text]);
        assert!(!c.is_visible_single_line());
    }
}

#[test]
fn pasting_a_block_again_opens_it() {
    let text = "1\n2\n3\n4\t.";
    let mut c = Composer::default();
    c.paste_text(text);
    c.paste_text(text);
    assert_eq!(c.text(), text);
    assert!(blocks(&c).is_empty());
    assert!(c.undo());
    assert_eq!(blocks(&c), [text], "one undo folds it again");
    // Not right after the block, or not drawable: another block.
    c.insert(' ');
    c.paste_text(text);
    assert_eq!(blocks(&c), [text, text]);
    let mut c = Composer::default();
    c.paste_text("a\u{1b}b");
    c.paste_text("a\u{1b}b");
    assert_eq!(blocks(&c).len(), 2);
}

fn mixed() -> Composer {
    let mut c = Composer::default();
    c.paste("fix ");
    c.paste_collapsed("fn a() {\n\tb();\n}");
    c.paste(" and ");
    c.paste_collapsed("x\r\ny\u{1b}");
    c.paste(" now");
    c
}

#[test]
fn blocks_are_found_read_and_edited_by_number() {
    let mut c = mixed();
    assert_eq!(c.nearest_block(), Some(2));
    c.home();
    assert_eq!(c.nearest_block(), Some(1));
    c.cursor = c.collapsed[0].end + 2;
    assert_eq!(c.nearest_block(), Some(1));
    c.cursor += 1;
    assert_eq!(c.nearest_block(), Some(2));
    assert_eq!(c.block(2), Some("x\r\ny\u{1b}"));
    assert_eq!(c.block(3), None);
    assert_eq!(Composer::default().nearest_block(), None);

    let before = c.clone();
    let caret = c.text().len() - c.cursor;
    assert!(c.replace_block(1, "one\ttwo"));
    assert_eq!(c.text(), "fix one\ttwo and x\r\ny\u{1b} now");
    assert_eq!(blocks(&c), ["one\ttwo", "x\r\ny\u{1b}"]);
    assert_eq!(
        c.text().len() - c.cursor,
        caret,
        "the caret keeps its place"
    );
    assert_eq!(
        c.layout(WIDE).rows,
        ["fix [Pasted text 1: 1 line] and [Pasted text 2: 2 lines] now"]
    );
    assert!(c.undo());
    assert_eq!((c.text(), blocks(&c)), (before.text(), blocks(&before)));
    assert_eq!(c.cursor, before.cursor);

    let revision = c.revision();
    assert!(c.replace_block(1, "fn a() {\n\tb();\n}"));
    assert!(!c.replace_block(9, "x"));
    assert!(!c.replace_block(1, &"x".repeat(LIMIT)));
    assert!(!c.expand_block(2), "it holds a control");
    assert_eq!(c.revision(), revision);

    assert!(c.expand_block(1));
    assert_eq!(c.text(), before.text());
    assert_eq!(blocks(&c), ["x\r\ny\u{1b}"]);
    assert!(c.replace_block(2, ""));
    assert!(blocks(&c).is_empty() && c.text().ends_with(" and  now"));
}

#[test]
fn a_block_pasted_after_undoing_a_clear_gets_its_own_number() {
    let mut c = Composer::default();
    c.paste_collapsed("one\n2");
    c.replace("");
    assert!(c.undo());
    c.paste_collapsed("two\n2");
    assert_eq!(c.nearest_block(), Some(2));
    assert!(c.replace_block(2, "new"));
    assert_eq!(blocks(&c), ["one\n2", "new"]);
    assert_eq!((c.block(1), c.block(2)), (Some("one\n2"), Some("new")));
}

#[test]
fn the_editor_round_trip_is_lossless() {
    let original = mixed();
    let (one, two) = ("fn a() {\n\tb();\n}", "x\r\ny\u{1b}");
    for (edited, kept) in [
        // Typed text changed around the blocks.
        (format!("Fix {one} and {two} now, please"), vec![one, two]),
        (format!("{two} before {one}"), vec![two, one]),
        (format!("{one}{two}"), vec![one, two]),
        // One edit inside a block keeps it folded.
        (
            format!("fix fn a() {{\n\tc();\n}} and {two} now"),
            vec!["fn a() {\n\tc();\n}", two],
        ),
        // Edits in and out of a block open it.
        (format!("do fn z() {{\n\tb();\n}} and {two} now"), vec![two]),
        // Which copy was the block is anyone's guess.
        (format!("{one} or {one}, {two}!"), vec![two]),
        // A line that cannot be drawn becomes a block.
        ("a\n\u{1b}[1m\tb\r\nc".into(), vec!["\u{1b}[1m\tb"]),
        (String::new(), vec![]),
    ] {
        let mut c = original.clone();
        assert!(c.replace_edited(&edited));
        assert_eq!(c.text(), edited);
        assert_eq!(blocks(&c), kept, "{edited:?}");
        assert_eq!(c.pastes.len(), kept.len());
        assert_eq!(c.cursor, edited.len());
        for (block, paste) in blocks(&c).iter().zip(&c.pastes) {
            assert_eq!(paste.lines, line_count(block));
        }
        assert!(c.undo(), "one undo reverts it");
        assert_eq!((c.text(), blocks(&c)), (original.text(), blocks(&original)));
    }
    let mut c = original.clone();
    assert!(!c.replace_edited(&"x".repeat(LIMIT + 1)));
    assert_eq!(c.text(), original.text());
}

#[test]
fn generated_editor_round_trips_keep_every_byte() {
    let mut seed = 3;
    let pieces = ["a", "b", "\n", "\t", "\u{1b}", "\r", "é", "\u{301}", "漢"];
    for round in 0..2_000 {
        let mut text = |max| -> String {
            (0..roll(&mut seed, max))
                .map(|_| pieces[roll(&mut seed, pieces.len())])
                .collect()
        };
        let mut c = Composer::default();
        c.set(&text(6));
        c.paste_collapsed(&text(6));
        c.set_tail(&text(4));
        c.paste_collapsed(&text(4));
        let edited = text(16);
        assert!(c.replace_edited(&edited));
        assert_eq!(c.text(), edited, "{round}");
        assert_eq!(c.pastes.len(), c.collapsed.len());
        for pair in c.collapsed.windows(2) {
            assert!(pair[0].end <= pair[1].start, "{round} {:?}", c.collapsed);
        }
        for width in [1, 5, 40] {
            let layout = c.layout(width);
            assert!(layout.cursor.0 < layout.rows.len() && layout.cursor.1 <= width);
        }
    }
}

impl Composer {
    fn set_tail(&mut self, text: &str) {
        for ch in text.chars() {
            self.insert(ch);
        }
    }
}

#[test]
fn redo_repeats_what_undo_took_back() {
    let mut c = Composer::default();
    c.paste("one ");
    c.paste_collapsed("a\nb");
    c.insert('!');
    let full = c.text().to_owned();
    for _ in 0..3 {
        assert!(c.undo());
    }
    assert!(c.is_empty());
    for _ in 0..3 {
        assert!(c.redo());
    }
    assert_eq!((c.text(), blocks(&c)), (full.as_str(), vec!["a\nb"]));
    assert_eq!(c.cursor, full.len());
    assert!(!c.redo());
    // A key that changes nothing keeps the redo; an edit drops it.
    c.undo();
    c.home();
    c.backspace();
    assert!(c.redo());
    c.undo();
    c.insert('?');
    assert!(!c.redo());
}

#[test]
fn kills_in_a_row_yank_back_as_they_were() {
    let mut kills = KillRing::default();
    let mut c = mixed();
    let rows = c.layout(WIDE).rows;
    let text = c.text().to_owned();
    while !c.is_empty() {
        kills.kill(&mut c, true, Composer::delete_word);
    }
    assert_eq!(kills.yank(&mut c), Ok(()));
    assert_eq!((c.text(), &c.layout(WIDE).rows), (text.as_str(), &rows));
    // Both directions around the caret.
    c.cursor = c.collapsed[0].end;
    kills.kill(&mut c, true, Composer::kill_line_start);
    kills.kill(&mut c, false, Composer::kill_line_end);
    assert_eq!(kills.yank(&mut c), Ok(()));
    // The first block spans lines, but is one place on its line.
    assert_eq!((c.text(), &c.layout(WIDE).rows), (text.as_str(), &rows));
    // Yanked twice, the copies get numbers of their own.
    assert_eq!(kills.yank(&mut c), Ok(()));
    let ids: std::collections::HashSet<_> = c.pastes.iter().map(|paste| paste.id).collect();
    assert_eq!(ids.len(), 4);
}

#[test]
fn alt_y_cycles_through_older_kills() {
    let mut kills = KillRing::default();
    let mut c = Composer::default();
    for word in ["one", "two", "three"] {
        c.set(word);
        kills.kill(&mut c, true, Composer::delete_word);
        kills.interrupt();
    }
    c.set("> ");
    assert_eq!(kills.cycle(&mut c), Ok(()));
    assert_eq!(c.text(), "> ", "only after a yank");
    let _ = kills.yank(&mut c);
    for expected in ["> two", "> one", "> three", "> two"] {
        let _ = kills.cycle(&mut c);
        assert_eq!(c.text(), expected);
    }
    c.left();
    let _ = kills.cycle(&mut c);
    assert_eq!(c.text(), "> two", "the caret moved");
}

#[test]
fn the_oldest_kills_are_dropped() {
    let mut kills = KillRing::default();
    let mut c = Composer::default();
    for kill in 0..100 {
        c.set(&kill.to_string());
        kills.kill(&mut c, true, Composer::delete_word);
        kills.interrupt();
    }
    let _ = kills.yank(&mut c);
    for kill in (68..100).rev().chain([99]) {
        assert_eq!(c.text(), kill.to_string());
        let _ = kills.cycle(&mut c);
    }
}

#[test]
fn alt_y_with_a_single_kill_changes_nothing() {
    let mut kills = KillRing::default();
    let mut c = at("one", 3);
    kills.kill(&mut c, true, Composer::delete_word);
    let _ = kills.yank(&mut c);
    let (revision, steps) = (c.revision(), c.undo.len());
    assert_eq!(kills.cycle(&mut c), Ok(()));
    assert_eq!((c.text(), c.revision()), ("one", revision));
    assert_eq!(c.undo.len(), steps);
}

#[test]
fn mentions_follow_the_harness_file_grammar() {
    let at = |text: &str| {
        let mut c = Composer::default();
        c.set(text);
        c.mention()
            .map(|m| (text[m.range.clone()].to_owned(), m.query, m.quoted))
    };
    let some = |token: &str, query: &str, quoted| Some((token.into(), query.into(), quoted));
    assert_eq!(at("see @src/a"), some("@src/a", "src/a", false));
    assert_eq!(at("@"), some("@", "", false));
    assert_eq!(at("line\n@\"my file"), some("@\"my file", "my file", true));
    assert_eq!(at("é @é"), some("@é", "é", false));
    for text in [
        "me@example.com",
        "@src done",
        "@\"a b\"",
        "a\n\"@",
        "x@\"a b",
    ] {
        assert_eq!(at(text), None, "{text:?}");
    }
    let long = format!("{} @tail", "x".repeat(5000));
    assert_eq!(at(&long), some("@tail", "tail", false));
    assert_eq!(at(&format!("@{}", "x".repeat(5000))), None);

    let mut c = Composer::default();
    c.set("see @sr");
    let mention = c.mention().unwrap();
    c.complete_mention(&mention, "@src/");
    assert_eq!(c.text(), "see @src/");
    assert!(c.undo());
    assert_eq!(c.text(), "see @sr");
}

/// One key's worth of work for the paste editor's size limit. Run with
/// `cargo test --release measure_editing_a_large_text -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_editing_a_large_text() {
    for line in [
        "let value = call(argument, other);\n",
        "\tif x {\t// 注释 é\n",
    ] {
        for kib in [64, 128, 256, 512, 1024] {
            let mut draft = Composer::restored(&line.repeat(kib * 1024 / line.len()), &[], true);
            draft.place(draft.text().len() / 2);
            let mut kills = KillRing::default();
            let mut worst = std::time::Duration::ZERO;
            for code in ['x', ' ', 'y']
                .map(KeyCode::Char)
                .into_iter()
                .chain([KeyCode::Up; 5])
            {
                let start = std::time::Instant::now();
                draft.edit_key(&mut kills, KeyEvent::new(code, KeyModifiers::NONE), 92);
                std::hint::black_box(draft.layout(92));
                worst = worst.max(start.elapsed());
            }
            println!("{kib} KiB of {line:?}: worst key and layout {worst:?}");
        }
    }
}

/// The plain text around `at` up to the blocks beside it, and `at` in it.
/// Blocks are drawn apart, so graphemes never reach across their edges.
fn plain_around(c: &Composer, at: usize) -> (&str, usize) {
    let blocks = c.collapsed_pastes();
    let from = blocks.iter().map(|b| b.end).filter(|&end| end <= at).max();
    let to = blocks.iter().map(|b| b.start).filter(|&s| s >= at).min();
    let from = from.unwrap_or(0);
    (&c.text()[from..to.unwrap_or(c.text().len())], at - from)
}

fn assert_sound(c: &Composer, context: &str) {
    let mut at = 0;
    assert_eq!(c.collapsed.len(), c.pastes.len(), "{context}");
    for (block, paste) in c.collapsed.iter().zip(&c.pastes) {
        assert!(at <= block.start && block.start < block.end, "{context}");
        let text = c.text.get(block.clone());
        let text = text.unwrap_or_else(|| panic!("{context}: a block cuts a character"));
        assert_eq!(paste.lines, line_count(text), "{context}");
        at = block.end;
    }
    let cursor = c.cursor;
    assert!(
        !c.collapsed
            .iter()
            .any(|b| b.start < cursor && cursor < b.end),
        "{context}: caret {cursor} is inside a block"
    );
    let (plain, at) = plain_around(c, cursor);
    assert!(
        at == plain.len() || plain.grapheme_indices(true).any(|(stop, _)| stop == at),
        "{context}: caret {cursor} is inside a grapheme"
    );
}

#[test]
fn typing_beside_a_block_never_reaches_into_it() {
    // Each block starts with a character that joins the one before it.
    for first in ["\u{301}", "\u{1f3fd}", "\u{fe0f}", "\u{200d}", "\u{e33}"] {
        let block = format!("{first}a\nb\nc\né");
        let mut c = Composer::default();
        assert!(c.paste_collapsed(&block));
        c.home();
        for ch in ['x', '👍', 'y'] {
            c.insert(ch);
            assert_sound(&c, &block);
        }
        assert_eq!(c.text(), format!("x👍y{block}"));
        assert_eq!(c.block(1), Some(block.as_str()));
        c.backspace();
        c.backspace();
        assert_eq!(c.text(), format!("x{block}"));
        c.delete();
        assert_eq!(c.text(), "x", "Delete takes the whole block");
        // The same characters typed after a block.
        let mut c = Composer::default();
        c.paste_collapsed("1\n2\n3\n4");
        c.insert(first.chars().next().unwrap());
        assert_sound(&c, first);
        c.left();
        assert_eq!(c.cursor, 7, "the block's edge is a stop");
        assert_eq!(c.layout(80).cursor.1, "[Pasted text 1: 4 lines]".len());
    }
}

/// Every click and drag maps to places in the text, in order, and can be
/// typed over.
#[test]
fn the_mouse_maps_exactly_beside_what_is_drawn_apart() {
    for (before, after) in [
        ("", "\u{301}a"),
        ("", "\u{301}"),
        ("\u{600}", "\u{200d}é\tb"),
    ] {
        let mut c = Composer::default();
        c.paste_text(before);
        assert!(c.paste_collapsed("1\n2\n3\n4"));
        for ch in after.chars() {
            c.insert(ch);
        }
        let text = c.text().to_owned();
        let edge = c.collapsed[0].end;
        for width in [7, 80] {
            let layout = c.layout(width);
            let points: Vec<_> = (0..layout.rows.len())
                .flat_map(|row| (0..=width).map(move |col| Point { row, col }))
                .collect();
            let mut last = 0;
            for &point in &points {
                let at = layout.source_at(point).unwrap();
                assert!(
                    last <= at && text.is_char_boundary(at),
                    "{text:?} {point:?}"
                );
                last = at;
            }
            for (index, &from) in points.iter().enumerate() {
                for &to in &points[index..] {
                    let Some(range) = layout.selection_range(from, to) else {
                        continue;
                    };
                    let range = range.source;
                    assert!(range.start <= range.end, "{text:?} {from:?} {to:?}");
                    assert!(text.get(range.clone()).is_some(), "{text:?} {range:?}");
                    let cuts = |at| before.len() < at && at < edge;
                    assert!(!cuts(range.start) && !cuts(range.end), "{range:?}");
                    let mut edited = c.clone();
                    edited.type_over(range, 'k');
                    assert_sound(&edited, "after typing over a drag");
                }
            }
        }
        let layout = c.layout(80);
        let col = before.width() + "[Pasted text 1: 4 lines".len();
        assert_eq!(layout.source_at(Point { row: 0, col }), Some(edge));
        let end = Point { row: 0, col: 80 };
        assert_eq!(layout.source_at(end), Some(text.len()));
    }
}

#[test]
fn a_block_ending_in_a_carriage_return_stays_when_the_newline_after_it_goes() {
    let mut c = Composer::default();
    c.set("note ");
    assert!(c.paste_text("10%\r20%\r"));
    c.insert('\n');
    c.left();
    assert_eq!(c.cursor, "note 10%\r20%\r".len());
    c.right();
    c.backspace();
    assert_eq!(c.text(), "note 10%\r20%\r");
    assert_eq!(c.collapsed_pastes().len(), 1);
}

#[test]
fn a_selection_replaced_before_a_block_leaves_the_block_whole() {
    let mut c = Composer::default();
    c.paste_text("\r\n@@\r\n");
    c.insert('\u{301}');
    c.paste_text("\x1b[31m");
    c.paste_text("\u{301}🇺");
    c.type_over(4..13, 'k');
    assert_sound(&c, "after the replacement");
    c.insert('z');
    assert_sound(&c, "after typing on");
}

#[test]
fn yanked_text_remembers_that_it_was_pasted() {
    let mut c = Composer::default();
    let mut kills = KillRing::default();
    c.paste_text("x = 1  \n\t\n");
    for _ in 0..4 {
        kills.kill(&mut c, true, Composer::kill_line_start);
    }
    assert!(c.is_empty());
    let mut fresh = Composer::default();
    let _ = kills.yank(&mut fresh);
    assert_eq!(fresh.text(), "x = 1  \n\t\n");
    assert!(fresh.has_paste(), "so it is sent byte for byte");
    let mut typed = at("words", 5);
    kills.kill(&mut typed, true, Composer::delete_word);
    let mut fresh = Composer::default();
    let _ = kills.yank(&mut fresh);
    assert!(!fresh.has_paste());
}

/// Random edits of every kind on a draft with blocks.
fn generated_block_edits(seeds: std::ops::Range<u64>) {
    const PIECES: &[&str] = &[
        "a",
        "word ",
        " ",
        "\n",
        "\t",
        "\r\n",
        "\r",
        "é",
        "\u{301}",
        "\u{200d}",
        "\u{fe0f}",
        "👩",
        "🇺",
        "🇸",
        "\u{1f3fd}",
        "注",
        "\u{e33}",
        "\x1b[31m",
        "@@",
        "\u{600}",
    ];
    fn piece(seed: &mut u64, max: usize) -> String {
        (0..1 + roll(seed, max))
            .map(|_| PIECES[roll(seed, PIECES.len())])
            .collect()
    }
    for start in seeds {
        let mut seed = start.wrapping_mul(0x9e37_79b9_7f4a_7c15) + 1;
        let mut c = Composer::default();
        let mut kills = KillRing::default();
        let mut trace = Vec::new();
        for _ in 0..24 {
            let before = c.clone();
            let ids: Vec<usize> = c.pastes.iter().map(|paste| paste.id).collect();
            let any = (!ids.is_empty()).then(|| ids[roll(&mut seed, ids.len())]);
            let op = roll(&mut seed, 20);
            let text = piece(&mut seed, 5);
            trace.push((op, text.clone()));
            let context = format!("seed {start}: {trace:?}");
            // Blocks this step may change or bring back.
            let mut edited = None;
            let mut any_block = false;
            match op {
                0..=3 => {
                    let ch = text.chars().next().unwrap();
                    if ch.is_control() && ch != '\n' {
                        continue;
                    }
                    c.insert(ch);
                    let (left, right) = before.text.split_at(before.cursor);
                    assert_eq!(c.text, format!("{left}{ch}{right}"), "{context}");
                }
                4 | 5 => {
                    c.paste_text(&text);
                }
                6 => {
                    c.paste_collapsed(&text);
                    let (left, right) = before.text.split_at(before.cursor);
                    assert_eq!(c.text, format!("{left}{text}{right}"), "{context}");
                }
                7 => c.backspace(),
                8 => c.delete(),
                9 => {
                    for _ in 0..roll(&mut seed, 4) {
                        match roll(&mut seed, 8) {
                            0 => c.left(),
                            1 => c.right(),
                            2 => c.home(),
                            3 => c.end(),
                            4 => c.word_left(),
                            5 => c.word_right(),
                            6 => drop(c.up(7)),
                            _ => drop(c.down(7)),
                        }
                        assert_sound(&c, &context);
                    }
                    assert_eq!(c.text, before.text, "{context}");
                }
                10 => {
                    let width = 1 + roll(&mut seed, 30);
                    let layout = c.layout(width);
                    let mut point = || Point {
                        row: roll(&mut seed, layout.rows.len()),
                        col: roll(&mut seed, width + 1),
                    };
                    let (from, to) = (point(), point());
                    if let Some(at) = layout.source_at(from) {
                        c.place(at);
                        assert_sound(&c, &context);
                    }
                    if let Some(range) = layout.selection_range(from, to) {
                        c.type_over(range.source, 'k');
                    }
                }
                11 | 12 => {
                    let (backward, cut): (_, fn(&mut Composer) -> Killed) = match roll(&mut seed, 5)
                    {
                        0 => (true, Composer::delete_word),
                        1 => (true, Composer::delete_word_left),
                        2 => (false, Composer::delete_word_right),
                        3 => (true, Composer::kill_line_start),
                        _ => (false, Composer::kill_line_end),
                    };
                    kills.kill(&mut c, backward, cut);
                }
                13 => {
                    any_block = true;
                    let _ = kills.yank(&mut c);
                    if roll(&mut seed, 2) == 0 {
                        assert_sound(&c, &context);
                        let _ = kills.cycle(&mut c);
                    }
                }
                14 => {
                    if let Some(id) = any {
                        edited = Some(id);
                        assert!(c.replace_block(id, &text));
                        assert_eq!(c.block(id), Some(text.as_str()), "{context}");
                    }
                }
                15 => {
                    if let Some(id) = any
                        && c.expand_block(id)
                    {
                        assert_eq!(c.text, before.text, "{context}");
                    }
                }
                16 => {
                    any_block = true;
                    let at = c.cursor;
                    let new = format!("{}{text}{}", &c.text[..at], &c.text[at..]);
                    assert!(c.replace_edited(&new));
                    assert_eq!(c.text, new, "{context}");
                }
                17 => {
                    let mut other = Composer::default();
                    other.paste_collapsed(&text);
                    let at = c.cursor;
                    assert!(c.splice_recovered(at..at, &other, "", ""));
                }
                _ => {
                    any_block = true;
                    let now = c.clone();
                    if c.undo() {
                        assert_sound(&c, &context);
                        assert!(c.redo(), "{context}");
                        assert_eq!(c.text, now.text, "{context}");
                        assert_eq!(c.cursor, now.cursor, "{context}");
                        assert_eq!(c.collapsed, now.collapsed, "{context}");
                        assert_eq!(c.pastes, now.pastes, "{context}");
                        assert_eq!(c.has_paste, now.has_paste, "{context}");
                        c.undo();
                    }
                }
            }
            assert_sound(&c, &context);
            c.layout(1 + roll(&mut seed, 20));
            for paste in before.pastes.iter().filter(|_| !any_block) {
                if edited != Some(paste.id)
                    && let Some(text) = c.block(paste.id)
                {
                    assert_eq!(Some(text), before.block(paste.id), "{context}");
                }
            }
        }
    }
}

#[test]
fn generated_edits_keep_blocks_and_caret_sound() {
    generated_block_edits(0..3_000);
}

/// `cargo test --release generated_edits_at_length -- --ignored`
#[test]
#[ignore = "takes minutes in a debug build"]
fn generated_edits_at_length() {
    generated_block_edits(3_000..300_000);
}

#[test]
fn a_shell_word_is_what_the_shell_would_read() {
    for (typed, word) in [
        ("!cat src/ma", Some(("src/ma", 5))),
        ("!cat a\\ b", Some(("a b", 5))),
        ("!x 'it is' one", Some(("one", 11))),
        ("!make >ou", Some(("ou", 7))),
        ("!a|b", Some(("b", 3))),
        ("!x --file=re", Some(("re", 10))),
        ("!cat ", Some(("", 5))),
        ("!é", Some(("é", 1))),
        ("!cat 'a b", None),
        ("!cat \"a\"b", None),
        ("cat a", None),
    ] {
        let mut composer = Composer::default();
        composer.set(typed);
        let found = composer.shell_word();
        let found = found
            .as_ref()
            .map(|found| (found.query.as_str(), found.range.start));
        assert_eq!(found, word, "{typed}");
    }
}
