//! Canonical display sanitization for Harness-provided text.
//!
//! Protocol payloads, models and history stay raw; only final presentation
//! passes through these surface presets (ADR 0016). Width truncation
//! (`transcript::truncate`) and storage bounds (4096 work text, 512 output
//! tail, 2000 diff lines) stay separate from character safety.

/// Replacement for an unsafe display character in ordinary text.
const REPLACEMENT: char = '\u{fffd}';

/// Characters that must never reach the terminal as-is: C0/DEL/C1 controls,
/// bidi controls, zero-width space, BOM and line/paragraph separators.
/// ZWNJ and ZWJ (U+200C/U+200D) are preserved so joined emoji and scripts
/// render as intended.
pub fn is_unsafe(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061c}'
                | '\u{200b}'
                | '\u{200e}'..='\u{200f}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// The narrower set for [`safe_text`]: C0/DEL/C1 controls and bidi
/// embedding/override/isolate controls, as before ADR 0016. Invisible marks
/// that cannot move the cursor (LRM/RLM, ALM, zero-width space, BOM,
/// line/paragraph separators) stay as written, so model and tool text renders
/// and copies unchanged.
pub fn is_terminal_control(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn ascii_multiline(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte == b'\n' || (0x20..=0x7e).contains(&byte))
}

fn ascii_printable(text: &str) -> bool {
    text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

/// App and transcript multiline preset: LF stays, every other terminal
/// control (tab/CR included) becomes U+FFFD.
pub fn safe_text(text: &str) -> String {
    if ascii_multiline(text) {
        return text.to_owned();
    }
    text.chars()
        .map(|ch| {
            if ch != '\n' && is_terminal_control(ch) {
                REPLACEMENT
            } else {
                ch
            }
        })
        .collect()
}

/// [`safe_text`] for an owned string, avoiding a copy for ordinary printable
/// ASCII (the common path for Harness transcripts and provisional deltas).
pub fn safe_text_owned(text: String) -> String {
    if ascii_multiline(&text) {
        return text;
    }
    safe_text(&text)
}

/// Modal multiline preset: LF stays, tab becomes a space, other unsafe
/// characters become U+FFFD.
pub fn modal(text: &str) -> String {
    if ascii_multiline(text) {
        return text.to_owned();
    }
    text.chars()
        .map(|ch| match ch {
            '\n' => '\n',
            '\t' => ' ',
            ch if is_unsafe(ch) => REPLACEMENT,
            ch => ch,
        })
        .collect()
}

/// Work dashboard flat preset: LF, CR, tab and line/paragraph separators
/// become spaces, other unsafe characters become U+FFFD, and at most `limit`
/// characters are kept. Callers pass 4096 for work text and 512 for the
/// bounded output tail; those bounds stay separate parameters.
pub fn work_flat(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if text.len() <= limit && ascii_printable(text) {
        return text.to_owned();
    }
    text.chars()
        .take(limit)
        .map(|ch| match ch {
            '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}' => ' ',
            ch if is_unsafe(ch) => REPLACEMENT,
            ch => ch,
        })
        .collect()
}

/// Find query preset: every unsafe character (line breaks, tabs, other
/// controls, bidi/format controls and line/paragraph separators) becomes a
/// space so the query stays literal single-line text.
pub fn find_query(text: &str) -> String {
    if ascii_printable(text) {
        return text.to_owned();
    }
    text.chars()
        .map(|ch| if is_unsafe(ch) { ' ' } else { ch })
        .collect()
}

/// Single-line preset: every unsafe character becomes U+FFFD. Used for diff
/// paths and the terminal title/OSC boundary so controls, bidi marks and line
/// separators cannot move the cursor or split a line.
pub fn single_line(text: &str) -> String {
    if ascii_printable(text) {
        return text.to_owned();
    }
    text.chars()
        .map(|ch| if is_unsafe(ch) { REPLACEMENT } else { ch })
        .collect()
}

/// Review and picker flat preset: LF becomes a space; tabs and every other
/// unsafe character become U+FFFD.
pub fn review_flat(text: &str) -> String {
    review_flat_cow(text).into_owned()
}

/// [`review_flat`] that borrows ordinary printable ASCII, for per-frame paths
/// that measure or draw many rows.
pub fn review_flat_cow(text: &str) -> std::borrow::Cow<'_, str> {
    if ascii_printable(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    text.chars()
        .map(|ch| match ch {
            '\n' => ' ',
            ch if is_unsafe(ch) => REPLACEMENT,
            ch => ch,
        })
        .collect::<String>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNSAFE_SAMPLES: [char; 18] = [
        '\0', '\t', '\n', '\r', '\x1b', '\x7f', '\u{85}', '\u{061c}', '\u{200b}', '\u{200e}',
        '\u{200f}', '\u{2028}', '\u{2029}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
        '\u{feff}',
    ];

    #[test]
    fn classifier_covers_controls_format_and_separators() {
        for code in (0..=0x1f_u32).chain(0x7f..=0x9f) {
            let ch = char::from_u32(code).unwrap();
            assert!(is_unsafe(ch), "expected unsafe: U+{code:04X}");
        }
        for ch in UNSAFE_SAMPLES {
            assert!(is_unsafe(ch), "expected unsafe: U+{:04X}", ch as u32);
        }
        for ch in [
            ' ', 'a', '~', '\u{e9}', '—', '🧠', '\u{200a}', '\u{200c}', '\u{200d}',
        ] {
            assert!(!is_unsafe(ch), "expected safe: U+{:04X}", ch as u32);
        }
    }

    /// Transcript text keeps its pre-ADR set: invisible marks in model or
    /// tool text (RTL marks, BOM, zero-width space) render and copy unchanged.
    #[test]
    fn safe_text_keeps_invisible_marks() {
        for text in [
            "שלום\u{200e} v2",
            "\u{feff}fn main() {}",
            "zero\u{200b}width",
            "a\u{2028}b",
        ] {
            assert_eq!(safe_text(text), text);
            assert_eq!(safe_text_owned(text.to_owned()), text);
        }
        assert_eq!(safe_text("x\u{202e}y\u{2066}z"), "x\u{fffd}y\u{fffd}z");
    }

    #[test]
    fn join_controls_are_preserved() {
        for text in ["👩‍👩‍👧‍👦", "می‌خواهم", "a\u{200c}b\u{200d}c"] {
            assert_eq!(safe_text(text), text);
            assert_eq!(safe_text_owned(text.to_owned()), text);
            assert_eq!(modal(text), text);
            assert_eq!(single_line(text), text);
            assert_eq!(review_flat(text), text);
            assert_eq!(find_query(text), text);
            assert_eq!(work_flat(text, 4096), text);
        }
    }

    #[test]
    fn surface_presets_map_unsafe_characters_per_surface() {
        let sample = "a\tb\nc\rd\x1be\u{061c}\u{200b}\u{202e}\u{2066}\u{feff}\u{2028}\u{2029}é🧠";
        assert_eq!(
            safe_text(sample),
            "a\u{fffd}b\nc\u{fffd}d\u{fffd}e\u{061c}\u{200b}\u{fffd}\u{fffd}\u{feff}\u{2028}\u{2029}é🧠"
        );
        assert_eq!(
            modal(sample),
            "a b\nc\u{fffd}d\u{fffd}e\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}é🧠"
        );
        assert_eq!(
            work_flat(sample, 4096),
            "a b c d\u{fffd}e\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}  é🧠"
        );
        assert_eq!(find_query(sample), "a b c d e       é🧠");
        assert_eq!(
            single_line(sample),
            "a\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd}e\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}é🧠"
        );
        assert_eq!(
            review_flat(sample),
            "a\u{fffd}b c\u{fffd}d\u{fffd}e\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}é🧠"
        );
        assert_eq!(review_flat("a\tb\nc"), "a\u{fffd}b c");
    }

    #[test]
    fn ascii_fast_paths_match_the_character_filter() {
        let samples = [
            "plain ASCII\n",
            "tab\tand\x1b[31m red",
            "caf\u{e9} \u{1F600}",
            "bidi \u{202e} override\u{2066}",
            "line\r\nnext",
            "left\u{202e}right\u{200e}\u{feff}\u{2028}tail",
        ];
        let expected = |text: &str| -> String {
            text.chars()
                .map(|ch| {
                    if ch != '\n' && is_terminal_control(ch) {
                        '\u{fffd}'
                    } else {
                        ch
                    }
                })
                .collect()
        };
        for sample in samples {
            assert_eq!(safe_text(sample), expected(sample), "{sample:?}");
            assert_eq!(
                safe_text_owned(sample.to_owned()),
                expected(sample),
                "{sample:?}"
            );
        }
        // The ordinary printable ASCII path returns the same text and preserves
        // the owned allocation for the owned helper.
        let owned = "plain ASCII\nwith lines".to_owned();
        let ptr = owned.as_ptr();
        let unchanged = safe_text_owned(owned);
        assert_eq!(unchanged, "plain ASCII\nwith lines");
        assert_eq!(unchanged.as_ptr(), ptr);
        assert_eq!(single_line("plain ASCII text"), "plain ASCII text");
        assert_eq!(find_query("plain ASCII text"), "plain ASCII text");
        assert_eq!(work_flat("plain ASCII text", 4096), "plain ASCII text");
        assert_eq!(review_flat("plain ASCII text"), "plain ASCII text");
        assert_eq!(modal("plain ASCII text"), "plain ASCII text");
        assert_eq!(single_line("tab\tand\x1b"), "tab\u{fffd}and\u{fffd}");
        assert_eq!(find_query("tab\tand\x1b"), "tab and ");
        assert_eq!(work_flat("tab\tand\x1b", 4096), "tab and\u{fffd}");
        assert_eq!(review_flat("tab\tand\x1b"), "tab\u{fffd}and\u{fffd}");
        assert_eq!(modal("tab\tand\x1b"), "tab and\u{fffd}");
    }

    #[test]
    fn work_flat_honors_the_caller_limit_without_merging_bounds() {
        let long = "x".repeat(5_000);
        assert_eq!(work_flat(&long, 4096).chars().count(), 4096);
        assert_eq!(work_flat(&long, 512).chars().count(), 512);
        assert_eq!(work_flat("abc", 2), "ab");
        assert_eq!(work_flat("a\u{2028}b", 4096), "a b");
        assert_eq!(work_flat("a\u{2028}b", 2), "a ");
        assert_eq!(work_flat("abc", 0), "");
    }
}
