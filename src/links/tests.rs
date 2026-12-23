use super::*;

fn urls(text: &str) -> Vec<String> {
    find(&[RowCopy::text(text, 0)], |_, _| false)
        .into_iter()
        .map(|link| link.url)
        .collect()
}

#[test]
fn addresses_end_where_a_reader_would_end_them() {
    for (text, want) in [
        ("see https://a.dev/x.", vec!["https://a.dev/x"]),
        ("(https://a.dev/x)", vec!["https://a.dev/x"]),
        (
            "https://en.wikipedia.org/wiki/Rust_(language)!",
            vec!["https://en.wikipedia.org/wiki/Rust_(language)"],
        ),
        (
            "<http://a.dev>, `https://b.dev`",
            vec!["http://a.dev", "https://b.dev"],
        ),
        (
            "https://a.dev/?q=1&r=2#top;",
            vec!["https://a.dev/?q=1&r=2#top"],
        ),
        ("http://[::1]:8080/", vec!["http://[::1]:8080/"]),
        ("https://", vec![]),
        ("https://.", vec![]),
        ("xhttps://a.dev", vec![]),
        ("file:///etc/passwd javascript:alert(1) ftp://a.dev", vec![]),
        ("no links here", vec![]),
    ] {
        assert_eq!(urls(text), want, "{text}");
    }
}

#[test]
fn a_wrapped_address_is_one_link_on_every_row() {
    let row = |text: &str, soft| RowCopy {
        soft,
        ..RowCopy::text(text, 2)
    };
    let links = find(
        &[row("漢 https://a.dev/lo", true), row("ng/path end", false)],
        |_, _| false,
    );
    assert_eq!(
        links,
        vec![Link {
            // The wide character is two cells.
            runs: vec![(0, 5..21), (1, 2..9)],
            url: "https://a.dev/long/path".into(),
        }]
    );
    // Separate lines are separate text.
    let links = find(
        &[row("https://a.dev/lo", false), row("ng", false)],
        |_, _| false,
    );
    assert_eq!(links[0].url, "https://a.dev/lo");
}

#[test]
fn a_markdown_label_opens_the_address_after_it() {
    let links = find(
        &[RowCopy::text("see guide (https://a.dev)", 0)],
        |_, col| (4..9).contains(&col),
    );
    assert_eq!(links[0].runs, vec![(0, 4..9), (0, 11..24)]);
}

#[test]
fn an_address_wrapped_inside_its_scheme_is_marked_on_both_rows() {
    use crate::mouse::Mouse;
    use ratatui::{buffer::Buffer, layout::Rect};
    use std::time::{Duration, Instant};
    let area = Rect::new(0, 0, 20, 3);
    for parts in [
        ["see https", "://a.dev/x", ""],
        ["see https:", "//a.dev/x", ""],
        ["see https:/", "/a.dev/x", ""],
        ["https:", "/", "/a.dev/x"],
    ] {
        let rows: Vec<_> = parts
            .iter()
            .enumerate()
            .map(|(index, text)| RowCopy {
                soft: index < 2 && !parts[index + 1].is_empty(),
                ..RowCopy::text(*text, 0)
            })
            .collect();
        let mut page: Vec<_> = parts.iter().map(|text| Line::raw(*text)).collect();
        let now = Instant::now();
        let (mut mouse, mut buffer) = (Mouse::default(), Buffer::empty(area));
        mouse::begin();
        mark(&mut page, &rows, 0, area);
        mouse.present(mouse::take(), &mut buffer);
        for (y, text) in parts
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.is_empty())
        {
            let at = now + Duration::from_secs(y as u64 + 1);
            let x = text.len() as u16 - 1;
            mouse.down(x, y as u16, at);
            assert_eq!(
                mouse.up(x, y as u16, at),
                Some(Target::Link("https://a.dev/x".into())),
                "{parts:?} row {y}"
            );
        }
    }
}
