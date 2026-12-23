use super::*;

fn plain(source: &str, width: usize) -> Vec<String> {
    render(source, width, &[Span::raw("● ")], &[Span::raw("  ")])
        .iter()
        .map(|line| line.to_string().trim_end().to_owned())
        .collect()
}

#[test]
fn paragraphs_lists_and_code() {
    let source =
        "# Title\n\nSome *text* here.\n\n- one\n- two\n  1. nested\n\n```rust\nfn main() {}\n```\n";
    assert_eq!(
        plain(source, 40),
        [
            "● Title",
            "",
            "  Some text here.",
            "",
            "  • one",
            "  • two",
            "    1. nested",
            "",
            "  rust",
            "  │ fn main() {}",
        ]
    );
}

#[test]
fn list_items_wrap_under_their_text() {
    assert_eq!(
        plain("- alpha beta gamma", 14),
        ["● • alpha beta", "    gamma"]
    );
}

#[test]
fn tables_align_when_they_fit() {
    assert_eq!(
        plain("| a | bb |\n|---|---:|\n| ccc | d |", 40),
        ["● a   │ bb", "  ────┼───", "  ccc │  d"]
    );
}

#[test]
fn links_show_their_target_and_quotes_get_a_bar() {
    assert_eq!(
        plain("[docs](https://x.y)\n\n> note", 40),
        ["● docs (https://x.y)", "", "  ▎ note"]
    );
}

/// Documents that stress block boundaries, constructs spanning blank
/// lines, link reference definitions and unfinished syntax.
pub(crate) fn streaming_corpus() -> Vec<String> {
    let mut docs: Vec<String> = [
            "# Title\n\nPara one with **bold**, *em*, ~~gone~~ and `code`.\n\nPara two.\n",
            "- a\n- b\n\n- c makes it loose\n\nAfter the list.\n\n1. one\n2. two\n\n   para in item\n\n3. three\n\nEnd.\n",
            "* x\n  * nested\n    * deeper\n\n  back in x\n\nOut.\n\n10. ten\n11. eleven\n\nok\n\n1. a\n\nb\n\n2. c starts again\n",
            "- item\n\n  ```\n  fenced in item\n\nleaves the item\n\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n\nafter\n",
            "```rust\nfn a() {}\n\n\nfn b() {}\n```\n\nText.\n\n~~~\ncode ```\n\n~~~\n\nMore.\n\n````\n```\ninner\n```\n````\n\n``` a`b\nnot a fence\n\nlast\n",
            "| a | b |\n|---|--:|\n| 1 | 2 |\n\nNext\n\n| x |\n|---|\n| y |\n\nh | i\n--|--\nj | k\n\nz\n",
            "See [the docs][d], [x] and [y][].\n\nMore text.\n\n[d]: https://example.com \"Title\"\n[x]: /x\n\nTail.\n",
            "Intro [ref].\n\n> quoted\n>\n> [ref]: /in-quote\n\nafter\n",
            "Intro [item].\n\n- one\n\n  [item]: /in-list\n\nafter\n",
            "Use [^1] here.\n\n[^1]: a footnote that is a reference definition here\n\nend\n",
            "Para\n\n[label\nsplit]: /url\n\n[label split]\n",
            "> quote one\n> line two\n\n> second quote\n\nplain\n\n> lazy\ncontinued\n\nend\n",
            "<div>\n\nhtml block\n\n</div>\n\n<!-- comment\n\nstill comment\n-->\n\n<script>\nlet x;\n\n</script>\n\ntext <b>inline</b>\n",
            "Setext\n===\n\nSub\n---\n\n---\n\n***\n\n___\n\nline  \nhard break\\\nagain\n\n- [ ] task\n- [x] done\n\nZ\n",
            "Tab\tinside\n\n\tindented code\n\n    more code\n\nwide 漢字 🧠 e\u{301} text that should wrap at narrow widths for sure, yes it should\n\nend\n",
            "Unclosed **bold and `code and [link](htt\n\n| half | table\n|---\n\n```\nnever closed\n\nstill code\n",
            "crlf line\r\n\r\nnext\r\n\r\n- item\r\n\r\nafter\r\n",
            "Para\n\n    code after a paragraph\n\n#hashtag\n\n## real\n\n2) paren list\n3) next\n\n(text)\n\n#\n\nafter an empty heading\n",
            "&amp; &copy; &#35; entities\n\n\\# escaped heading\n\n\\- escaped bullet\n\n[link](https://example.com) at the start\n\n![image](i.png) too\n",
            "> - quoted list\n>   continued\n\n- list\n  > with quote\n\n> ```\n> fenced in quote\n\nout\n",
        ]
        .into_iter()
        .map(String::from)
        .collect();
    let mut sections = String::new();
    for n in 0..5 {
        sections.push_str(&format!(
            "## Section {n}\n\nParagraph {n} explains the layout in enough words to wrap.\n\n\
                 - item one\n- item two with `inline code`\n  1. nested\n  2. nested\n\n\
                 | file | lines |\n|------|------:|\n| app.rs | {n} |\n\n\
                 ```rust\nfn h(input: &str) -> usize {{\n    input.len()\n}}\n```\n\n"
        ));
    }
    docs.push(sections);
    docs
}

#[derive(Clone, Debug, Default)]
struct StreamStats {
    resumed: usize,
    fence_steps: usize,
    fence_resumes: usize,
    restarts: usize,
}

/// A live reply part-way through streaming, laid out the way
/// `App::layout_live` does it. Cloning one branches the stream.
#[derive(Clone, Default)]
struct Streamed {
    lines: Vec<Line<'static>>,
    copy: Vec<RowCopy>,
    stable_len: usize,
    stable_rows: usize,
    after: Option<After>,
    whole: bool,
    /// Bytes delivered, in this many chunks.
    end: usize,
    delivered: usize,
    stats: StreamStats,
}

impl Streamed {
    /// Delivers whole chunks of `doc` while they end by `limit`, checking
    /// every step against a whole render.
    fn advance(&mut self, doc: &str, limit: usize, width: usize, chunks: &[usize]) {
        let first = [Span::raw("● ")];
        let rest = [Span::raw("  ")];
        while self.end < doc.len() {
            let mut end = (self.end + chunks[self.delivered % chunks.len()]).min(doc.len());
            while !doc.is_char_boundary(end) {
                end += 1;
            }
            if end > limit {
                return;
            }
            self.end = end;
            self.delivered += 1;
            let text = &doc[..end];
            self.lines.truncate(self.stable_rows);
            self.copy.truncate(self.stable_rows);
            if matches!(self.after, Some(After::Fence { .. })) {
                self.stats.fence_steps += 1;
            }
            let continued = render_continued(
                &text[self.stable_len..],
                width,
                &first,
                &rest,
                self.after.clone(),
                &mut self.lines,
                &mut self.copy,
            );
            if continued.restart {
                // A real closing fence invalidates the checkpoint: the app
                // rebuilds the whole live reply once.
                let full = self.rebuild(text, width, &first, &rest);
                self.whole = full.definitions;
                if !full.definitions
                    && let Some(resume) = full.resume
                {
                    self.stable_len = resume.offset;
                    self.stable_rows = resume.rows;
                    self.after = Some(resume.after);
                }
            } else if continued.definitions {
                if self.stable_len > 0 {
                    self.rebuild(text, width, &first, &rest);
                }
                (self.stable_len, self.stable_rows, self.after) = (0, 0, None);
                self.whole = true;
            } else if !self.whole
                && let Some(resume) = continued.resume
            {
                self.stable_len += resume.offset;
                self.stable_rows += resume.rows;
                self.after = Some(resume.after);
            }
            if self.stable_len > 0 {
                self.stats.resumed += 1;
            }
            if matches!(self.after, Some(After::Fence { .. })) {
                self.stats.fence_resumes += 1;
            }
            if continued.restart {
                self.stats.restarts += 1;
            }
            let (want_lines, want_copy) = render_with_copy(text, width, &first, &rest);
            assert!(
                self.lines == want_lines && self.copy == want_copy,
                "width {width}, chunks {chunks:?}, prefix {end} (stable {}):\n{text:?}",
                self.stable_len
            );
        }
    }

    fn rebuild(
        &mut self,
        text: &str,
        width: usize,
        first: &[Span<'static>],
        rest: &[Span<'static>],
    ) -> Continued {
        self.lines.clear();
        self.copy.clear();
        (self.stable_len, self.stable_rows, self.after) = (0, 0, None);
        render_continued(
            text,
            width,
            first,
            rest,
            None,
            &mut self.lines,
            &mut self.copy,
        )
    }
}

/// Streams `doc` in the given chunks and checks every step against a whole
/// render.
fn stream_and_compare(doc: &str, width: usize, chunks: &[usize]) -> StreamStats {
    let mut streamed = Streamed::default();
    streamed.advance(doc, doc.len(), width, chunks);
    streamed.stats
}

#[test]
fn continued_rendering_matches_whole_documents_at_every_prefix() {
    let mut steps = 0;
    let mut resumed = 0;
    // Styles are compared too: hold the palette still.
    theme::with_test_palette("tide", || {
        for doc in streaming_corpus() {
            for width in [8, 20, 47, 117] {
                steps += doc.len();
                let stats = stream_and_compare(&doc, width, &[1]);
                resumed += stats.resumed;
                assert!(stats.restarts <= stats.fence_steps + 1);
            }
        }
    });
    // Most steps must actually exercise the continuation, or this test
    // would only compare whole renders with themselves.
    assert!(resumed * 2 > steps, "{resumed} of {steps} steps resumed");
}

#[test]
fn continued_rendering_matches_whole_documents_in_uneven_chunks() {
    let mut seed = 0x2545_f491_u32;
    theme::with_test_palette("tide", || {
        for doc in streaming_corpus() {
            for _ in 0..6 {
                let chunks: Vec<usize> = (0..17)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        1 + (seed % 97) as usize
                    })
                    .collect();
                let _ = stream_and_compare(&doc, 30 + (seed % 90) as usize, &chunks);
            }
        }
    });
}

#[test]
fn fenced_continuations_are_exercised_and_close_is_exact() {
    theme::with_test_palette("tide", || {
        // An unclosed fence must use the fenced fast path and never restart.
        let open = format!("```rust\nfn a() {{\n{}\n", "    let x = 1;\n".repeat(40));
        let stats = stream_and_compare(&open, 40, &[1]);
        assert!(stats.fence_steps > 10, "{stats:?}");
        assert!(stats.fence_resumes > 0, "{stats:?}");
        assert_eq!(stats.restarts, 0, "{stats:?}");

        // A real close must restart once, then continue normally.
        let closed = format!(
            "```rust\nfn a() {{\n{}\n}}\n```\n\nafter\n",
            "    let x = 1;\n".repeat(40)
        );
        let stats = stream_and_compare(&closed, 40, &[1]);
        assert!(stats.fence_steps > 10, "{stats:?}");
        // The close delimiter appears for one prefix without its newline;
        // that prefix conservatively falls back instead of committing.
        assert!((1..=2).contains(&stats.restarts), "{stats:?}");

        for doc in [
            "```rust\nfn main() {}\n```\n\npara\n",
            "~~~python\nprint(1)\n~~~\n\n- item\n",
            "````\n```\ninner\n````\n\n```\nafter fence\n```\n",
            "```\n\n\n```\n\nend\n",
            "```\npartial\n``\nmore\n",
            "```\na\n\n\nb\n",
            "```rust\nfn x() {\n```\n\nnext\n",
            "```\nunclosed\n",
            "```rust\nlet x = 1;\n   ",
            "```rust\nlet x = 1;\n    ",
            "```rust\nlet x = 1;\n\n\n",
            "```rust\nlet x = 1;  \n\n",
            "```\n\tindent\n```\n",
            "```\n漢字🧠e\u{301}\n```\n",
            "Before\n\n```rust\nlet a=1;\n```\n\n[ref]: /url\n\nAfter\n",
            "```rust\nlet a=1;\n```\n[ref]: /url\n",
            "```rust\nlet a=1;\n```\nno blank\n",
            "```rust\nlet a=1;\n```\n```\nsecond\n```\n",
            "```rust\r\nlet a = 1;\r\n```\r\n\r\nafter\r\n",
            "```\n   \n```\n",
            "```\nabc\n    \n```\n",
        ] {
            for width in [8, 40, 117] {
                let _ = stream_and_compare(doc, width, &[1]);
            }
        }
    });
}

fn large_open_fence() -> String {
    let mut doc = String::from("```rust\n");
    for _ in 0..100 {
        doc.push_str("let value = compute();\n");
    }
    doc
}

fn fence_after(doc: &str) -> After {
    let (mut lines, mut copy) = (Vec::new(), Vec::new());
    let resume = render_continued(doc, 40, &[], &[], None, &mut lines, &mut copy)
        .resume
        .expect("fenced checkpoint");
    assert!(matches!(resume.after, After::Fence(_)));
    resume.after
}

#[test]
fn an_incomplete_closing_line_at_eof_is_not_committed() {
    let prefix = large_open_fence();
    let after = fence_after(&prefix);
    for tail in ["```", "```   ", "```\t", "````"] {
        let (mut lines, mut copy) = (Vec::new(), Vec::new());
        let continued = render_continued(
            tail,
            40,
            &[],
            &[],
            Some(after.clone()),
            &mut lines,
            &mut copy,
        );
        assert!(continued.restart, "{tail:?} must stay uncommitted");
    }
    for tail in ["```x", "``` x", "``x"] {
        let (mut lines, mut copy) = (Vec::new(), Vec::new());
        let continued = render_continued(
            tail,
            40,
            &[],
            &[],
            Some(after.clone()),
            &mut lines,
            &mut copy,
        );
        assert!(!continued.restart, "{tail:?} is code, not a close");
        assert!(!continued.definitions);
    }
}

#[test]
fn definitions_between_a_close_and_the_next_block_force_fallback() {
    let prefix = large_open_fence();
    let after = fence_after(&prefix);
    for tail in [
        "```\n[ref]: /url\n",
        "```\n\n[ref]: /url\n\nafter\n",
        "```\n\n[a]: /a\n[b]: /b\n\nafter\n",
        "```\n\n[ref]: /url",
    ] {
        let (mut lines, mut copy) = (Vec::new(), Vec::new());
        let continued = render_continued(
            tail,
            40,
            &[],
            &[],
            Some(after.clone()),
            &mut lines,
            &mut copy,
        );
        assert!(continued.definitions, "{tail:?}");
    }
    // A definition-looking line inside the code fence is literal code.
    let (mut lines, mut copy) = (Vec::new(), Vec::new());
    let continued = render_continued(
        "[ref]: /literal\n",
        40,
        &[],
        &[],
        Some(after),
        &mut lines,
        &mut copy,
    );
    assert!(!continued.definitions);
}

#[test]
fn fenced_fast_path_is_top_level_only_and_transitions_are_exact() {
    theme::with_test_palette("tide", || {
        // An indented opener does not preserve source offsets; it must use
        // the whole-document fallback and still match exactly.
        let indented = "  ```rust\n  fn a() {}\n  ```\n\n";
        let stats = stream_and_compare(indented, 40, &[1]);
        assert_eq!(stats.fence_steps, 0, "{stats:?}");

        let nested = "- item\n\n  ```\n  code\n\n";
        let stats = stream_and_compare(nested, 40, &[1]);
        assert_eq!(stats.fence_steps, 0, "{stats:?}");

        // Ordinary resume, fence, ordinary resume, fence, ordinary resume.
        let transitions = format!(
            "Intro\n\n```\n{}\n```\n\npara\n\n```\n{}\n```\n\nafter\n",
            "a\n".repeat(200),
            "b\n".repeat(200)
        );
        let stats = stream_and_compare(&transitions, 40, &[1]);
        assert!(stats.fence_steps > 5, "{stats:?}");
        // One ambiguous close per fence is allowed; neither is committed
        // until the following newline/block makes it permanent.
        assert!((2..=4).contains(&stats.restarts), "{stats:?}");
    });
}

#[test]
fn checkpoint_after_close_keeps_the_incomplete_following_line() {
    theme::with_test_palette("tide", || {
        let base = large_open_fence();
        for chunks in [&[1][..], &[3, 7, 2][..], &[11, 5][..]] {
            // Every tail shares the long open fence: stream it once, then
            // branch where the first chunk reaches the tail.
            let mut fence = Streamed::default();
            fence.advance(&base, base.len() - chunks.iter().max().unwrap(), 40, chunks);
            for tail in [
                "```\n    ",
                "```\n    \n",
                "```\n    code\n",
                "```\n\n\n   ",
                "```\n\n\n   x\n",
                "```\n    - item\n",
                "```\n\t> quote\n",
                "```\n  ```\nsecond\n  ```\n",
            ] {
                let doc = format!("{base}{tail}");
                fence.clone().advance(&doc, doc.len(), 40, chunks);
            }
        }
    });
}

#[test]
fn link_definitions_anywhere_disable_resuming() {
    for doc in [
        "[a]\n\ntext\n\n[a]: /u\n",
        "[a]\n\n> [a]: /u\n",
        "[a]\n\n- [a]: /u\n",
        "text\n\n[a]: /partial",
    ] {
        let (mut lines, mut copy) = (Vec::new(), Vec::new());
        let continued = render_continued(doc, 40, &[], &[], None, &mut lines, &mut copy);
        assert!(continued.definitions, "{doc:?}");
    }
}

#[test]
fn resume_points_need_a_blank_line_and_a_complete_line() {
    let resume = |doc: &str| {
        let (mut lines, mut copy) = (Vec::new(), Vec::new());
        render_continued(doc, 40, &[], &[], None, &mut lines, &mut copy)
            .resume
            .map(|resume| resume.offset)
    };
    assert_eq!(resume("one\n\ntwo\n"), Some(5));
    assert_eq!(resume("one\n\ntwo"), None, "the line may still change");
    assert_eq!(resume("one\n# two\n"), None, "no blank line before");
    assert_eq!(resume("- a\n\n  b\n"), None, "still inside the item");
    // An open fence gets a fenced checkpoint at the end of its stable
    // code lines, not the generic top-level resume.
    let mut doc = String::from("```\n");
    for _ in 0..200 {
        doc.push_str("a\n");
    }
    let (mut lines, mut copy) = (Vec::new(), Vec::new());
    let fenced = render_continued(&doc, 40, &[], &[], None, &mut lines, &mut copy)
        .resume
        .expect("fenced resume");
    assert!(matches!(fenced.after, After::Fence(_)));
}
