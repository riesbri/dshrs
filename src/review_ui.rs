//! Read-only Harness review dialogs. These snapshots never modify the live transcript.
use crate::{
    app::Tone,
    picker::{Choice, Item, Picker},
    theme,
    transcript::truncate,
    transport::{Control, HistoryPage, HistoryRead, SearchHit, TurnEntry, Update},
    wrap::wrap,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;

pub enum Action {
    Stay,
    Close,
    Read(Control),
    /// Reopen this session, then land on the matched event at `seq`.
    Resume {
        session: String,
        seq: u64,
    },
}

pub struct Review {
    screens: Vec<Screen>,
    pending: Option<u64>,
}

impl Review {
    pub fn turns() -> Self {
        Self::new(Screen::Turns {
            nav: Nav::new(None),
            picker: Picker::new("Turns · saved outline", "", "").filter_hint("Filter turns…"),
            entries: Vec::new(),
        })
    }

    pub fn older(anchor: Option<u64>) -> Self {
        Self::new(Screen::Older {
            nav: HistoryNav::new(anchor),
            pane: Pane::new("Saved transcript · /older".into()),
        })
    }

    /// Pager opened on a search match: the first page ends at `seq`
    /// (raw events `[seq+1-100, seq+1)`) and lands scrolled to its end,
    /// where the matched event sits.
    pub fn older_at_seq(seq: u64) -> Self {
        let mut pane = Pane::new("Saved transcript · /older".into());
        pane.land_bottom = true;
        Self::new(Screen::Older {
            nav: HistoryNav::at_seq(seq),
            pane,
        })
    }

    pub fn search(query: String) -> Self {
        let title = format!(
            "Session content matches · {}",
            truncate(&crate::display::review_flat(&query), 40)
        );
        Self::new(Screen::Search {
            nav: Nav::new(None),
            query,
            picker: Picker::new(&title, "", "").filter_hint("Filter this result page…"),
            hits: Vec::new(),
        })
    }

    fn new(screen: Screen) -> Self {
        Self {
            screens: vec![screen],
            pending: None,
        }
    }

    fn top(&mut self) -> &mut Screen {
        self.screens.last_mut().expect("review root screen")
    }

    /// The list on the front screen, unless it shows text.
    pub fn list(&mut self) -> Option<&mut Picker> {
        match self.top() {
            Screen::Turns { picker, .. }
            | Screen::Search { picker, .. }
            | Screen::Files { picker, .. } => Some(picker),
            Screen::Older { .. } | Screen::Turn { .. } | Screen::Diff { .. } => None,
        }
    }

    pub fn request(&mut self, id: u64, bridge: bool) -> Action {
        if !bridge {
            self.top()
                .status("Unavailable: the Harness bridge is disconnected.");
            return Action::Stay;
        }
        let control = match self.top() {
            Screen::Turns { nav, entries, .. } => {
                entries.clear();
                nav.next = None;
                Control::Turns {
                    request_id: id,
                    before_turn: nav.current,
                }
            }
            Screen::Older { nav, .. } => Control::OlderHistory {
                request_id: id,
                read: nav.current,
            },
            Screen::Search {
                nav, query, hits, ..
            } => {
                hits.clear();
                nav.next = None;
                Control::SessionSearch {
                    request_id: id,
                    query: query.clone(),
                    cursor: nav.current.clone(),
                }
            }
            Screen::Files { seq, .. } => Control::TurnChanges {
                request_id: id,
                seq: *seq,
            },
            Screen::Diff { seq, index, .. } => Control::TurnDiff {
                request_id: id,
                seq: *seq,
                index: *index,
            },
            Screen::Turn { .. } => return Action::Stay,
        };
        self.pending = Some(id);
        self.top().status("Loading from Harness…");
        Action::Read(control)
    }

    pub fn disconnect(&mut self) {
        if self.pending.take().is_some() {
            self.top()
                .status("Unavailable: the Harness bridge disconnected while loading.");
        }
    }

    pub fn key(&mut self, key: KeyEvent, id: u64, bridge: bool) -> Action {
        if key.code == KeyCode::Esc || key.code == KeyCode::Left && self.screens.len() > 1 {
            if self.screens.len() == 1 {
                return Action::Close;
            }
            self.pending = None;
            self.screens.pop();
            return Action::Stay;
        }
        if self.pending.is_some() {
            return Action::Stay;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let e = key.code;
        let mut next = None;
        let mut request = plain && e == KeyCode::F(5);
        match self.top() {
            Screen::Turns {
                nav,
                picker,
                entries,
            } => {
                if plain && nav.step(e) {
                    request = true;
                } else if !page_key(e)
                    && let Choice::Chose(value) = picker.key(key)
                    && let Some(turn) = entries.iter().find(|row| row.turn.to_string() == value)
                {
                    let mut pane = Pane::new(format!("Turn {} · Harness previews", turn.turn));
                    pane.set(vec![
                        Row::Heading("Prompt preview".into()),
                        Row::Text(
                            turn.prompt
                                .clone()
                                .unwrap_or_else(|| "No prompt preview recorded".into()),
                        ),
                        Row::Text(String::new()),
                        Row::Heading("Response preview".into()),
                        Row::Text(
                            turn.response
                                .clone()
                                .unwrap_or_else(|| "No response preview recorded".into()),
                        ),
                        Row::Text(String::new()),
                        Row::Heading(turn.changes.as_ref().map_or_else(
                            || "No changed-file summary recorded".into(),
                            |counts| {
                                format!(
                                    "Changes: {} files · +{} -{}",
                                    counts.total, counts.added, counts.deleted
                                )
                            },
                        )),
                    ]);
                    next = Some(Screen::Turn {
                        seq: turn.changes_seq,
                        pane,
                    });
                }
            }
            Screen::Older { nav, pane } => {
                request |= plain && nav.step(e);
                pane.key(e);
            }
            Screen::Search {
                nav, picker, hits, ..
            } => {
                if request {
                    // A changed search corpus invalidates later-page cursors.
                    *nav = Nav::new(None);
                } else if plain && nav.step(e) {
                    request = true;
                } else if !page_key(e)
                    && let Choice::Chose(value) = picker.key(key)
                    && let Some(hit) = value
                        .parse::<usize>()
                        .ok()
                        .and_then(|index| hits.get(index))
                {
                    return Action::Resume {
                        session: hit.session.id.clone(),
                        seq: hit.seq,
                    };
                }
            }
            Screen::Turn { seq, pane } => {
                if e == KeyCode::Enter
                    && let Some(seq) = *seq
                {
                    next = Some(Screen::Files {
                        seq,
                        picker: Picker::new("Changed files", "", "").filter_hint("Filter paths…"),
                    });
                    request = true;
                }
                pane.key(e);
            }
            Screen::Files { seq, picker } => {
                if let Choice::Chose(value) = picker.key(key)
                    && let Ok(index) = value.parse()
                {
                    let label = picker.current().map_or("File", |item| item.label.as_str());
                    next = Some(Screen::Diff {
                        seq: *seq,
                        index,
                        pane: Pane::new(format!("Diff · {label}")),
                    });
                    request = true;
                }
            }
            Screen::Diff { pane, .. } => pane.key(e),
        }
        if let Some(next) = next {
            self.screens.push(next);
        }
        if request {
            self.request(id, bridge)
        } else {
            Action::Stay
        }
    }

    pub fn paste(&mut self, text: &str) {
        if self.pending.is_none() {
            match self.top() {
                Screen::Turns { picker, .. }
                | Screen::Search { picker, .. }
                | Screen::Files { picker, .. } => picker.paste(text),
                _ => {}
            }
        }
    }

    /// A result applies only to the dialog request that still owns this screen.
    pub fn apply(&mut self, update: Update) {
        let request = match &update {
            Update::Turns { request_id, .. }
            | Update::OlderHistory { request_id, .. }
            | Update::SessionSearch { request_id, .. }
            | Update::TurnChanges { request_id, .. }
            | Update::TurnDiff { request_id, .. } => *request_id,
            _ => return,
        };
        if self.pending != Some(request) {
            return;
        }
        let result = match (self.top(), update) {
            (
                Screen::Turns {
                    nav,
                    picker,
                    entries,
                },
                Update::Turns {
                    before_turn,
                    result,
                    ..
                },
            ) if nav.current == before_turn => result.map(|page| {
                if page.has_more {
                    nav.next = page
                        .turns
                        .iter()
                        .map(|row| row.turn)
                        .min()
                        .filter(|next| nav.current.is_none_or(|bound| *next < bound))
                        .map(Some);
                }
                let items = page
                    .turns
                    .iter()
                    .map(|row| Item {
                        search: String::new(),
                        label: format!("Turn {}", row.turn),
                        badge: row
                            .changes
                            .as_ref()
                            .map(|changes| (format!("Δ {}", changes.total), Tone::Info)),
                        detail: row
                            .prompt
                            .as_deref()
                            .filter(|text| !text.is_empty())
                            .or(row.response.as_deref())
                            .map_or_else(
                                || "No preview recorded".into(),
                                crate::display::review_flat,
                            ),
                        value: row.turn.to_string(),
                    })
                    .collect();
                *entries = page.turns;
                picker.set_page_items(items);
                picker.empty = "No turns recorded on this page.".into();
            }),
            (Screen::Older { nav, pane }, Update::OlderHistory { read, result, .. })
                if nav.current == read =>
            {
                result.map(|page| {
                    nav.apply(&page);
                    // The focus applies to this first page only; paging
                    // and F5 afterwards are plain history browsing.
                    let focus = nav.focus.take();
                    let shown = focus.is_some_and(|seq| page.seqs.contains(&seq));
                    let mut rows = page.rows.into_iter().map(Row::Text).collect::<Vec<_>>();
                    if rows.is_empty() {
                        pane.message(if focus.is_some() {
                            "No transcript rows on this page — the matched event is not \
                             displayed here (it may have been compacted or filtered out)."
                        } else {
                            "No transcript rows on this page."
                        });
                    } else {
                        if focus.is_some() && !shown {
                            rows.push(Row::Text(
                                "The matched event is not displayed on this page (it may \
                                 have been compacted or filtered out); showing the \
                                 surrounding saved events."
                                    .into(),
                            ));
                        }
                        pane.set(rows);
                    }
                })
            }
            (
                Screen::Search {
                    nav,
                    query,
                    picker,
                    hits,
                },
                Update::SessionSearch {
                    query: response_query,
                    cursor,
                    result,
                    ..
                },
            ) if *query == response_query && nav.current == cursor => result.map(|page| {
                nav.next = page
                    .next_cursor
                    .filter(|next| Some(next) != nav.current.as_ref())
                    .map(Some);
                let items = page
                    .hits
                    .iter()
                    .enumerate()
                    .map(|(index, hit)| Item {
                        search: String::new(),
                        label: crate::display::review_flat(
                            hit.session
                                .title
                                .as_deref()
                                .filter(|title| !title.is_empty())
                                .unwrap_or(&hit.session.id),
                        ),
                        badge: hit
                            .session
                            .live
                            .then(|| ("open here".into(), Tone::Warning)),
                        detail: crate::display::review_flat(&hit.snippet),
                        value: index.to_string(),
                    })
                    .collect();
                *hits = page.hits;
                picker.set_page_items(items);
                picker.empty = "No matching session content on this page.".into();
            }),
            (
                Screen::Files { seq, picker },
                Update::TurnChanges {
                    seq: response_seq,
                    result,
                    ..
                },
            ) if *seq == response_seq => result.map(|changes| {
                picker.title = changes.as_ref().map_or_else(
                    || "Changed files".into(),
                    |changes| {
                        format!(
                            "Changed files · {}/{} listed · +{} -{}",
                            changes.files.len(),
                            changes.counts.total,
                            changes.counts.added,
                            changes.counts.deleted
                        )
                    },
                );
                let items = changes
                    .into_iter()
                    .flat_map(|changes| changes.files)
                    .enumerate()
                    .map(|(index, file)| Item {
                        search: String::new(),
                        label: crate::display::review_flat(&file.display),
                        badge: None,
                        detail: match (file.added, file.deleted) {
                            (Some(added), Some(deleted)) => format!("+{added} -{deleted}"),
                            _ => String::new(),
                        },
                        value: index.to_string(),
                    })
                    .collect();
                picker.set_page_items(items);
                picker.empty = "No changed-file entries are available for this turn.".into();
            }),
            (
                Screen::Diff { seq, index, pane },
                Update::TurnDiff {
                    seq: response_seq,
                    index: response_index,
                    result,
                    ..
                },
            ) if *seq == response_seq && *index == response_index => {
                result.map(|diff| match diff {
                    Some(diff) if !diff.lines.is_empty() => {
                        pane.set(diff.lines.into_iter().map(Row::Diff).collect())
                    }
                    _ => pane.message("Harness has no textual comparison for this file."),
                })
            }
            _ => return,
        };
        self.pending = None;
        if let Err(error) = result {
            self.top().status(&format!("Harness read failed: {error}"));
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        let fetching = self.pending.is_some();
        match self.top() {
            Screen::Turns { nav, picker, .. } => {
                picker.hint = nav.hint("Enter inspect · Esc close", fetching);
                picker.render(frame);
            }
            Screen::Older { nav, pane } => {
                let hint = if fetching {
                    "Esc live".into()
                } else {
                    let older = if nav.older.is_some() {
                        "[ older · "
                    } else {
                        ""
                    };
                    let newer = if nav.newer().is_some() {
                        "] newer · "
                    } else {
                        ""
                    };
                    format!("{older}{newer}L latest · Esc live · F5 refresh · ↑↓/pgup/pgdn")
                };
                pane.render(frame, &hint);
            }
            Screen::Search { nav, picker, .. } => {
                picker.hint = nav.hint("Enter reopen · Esc close", fetching);
                picker.render(frame);
            }
            Screen::Turn { seq, pane } => pane.render(
                frame,
                if seq.is_some() {
                    "Enter files · ↑↓/pgup/pgdn scroll · Esc back"
                } else {
                    "↑↓/pgup/pgdn scroll · Esc back"
                },
            ),
            Screen::Files { picker, .. } => {
                picker.hint = if fetching {
                    "Esc back"
                } else {
                    "Enter diff · F5 refresh · Esc back"
                }
                .into();
                picker.render(frame);
            }
            Screen::Diff { pane, .. } => pane.render(
                frame,
                if fetching {
                    "Esc back"
                } else {
                    "↑↓/pgup/pgdn scroll · F5 refresh · Esc back"
                },
            ),
        }
    }
}

fn page_key(code: KeyCode) -> bool {
    matches!(code, KeyCode::Char('[' | ']'))
}

const LATEST_HISTORY: u64 = 9_007_199_254_740_991; // JS MAX_SAFE_INTEGER
const HISTORY_PAGE_EVENTS: u64 = 100;

struct HistoryNav {
    current: HistoryRead,
    snapshot_end: Option<u64>,
    older: Option<u64>,
    /// Search-match seq the first applied page must contain; consumed by
    /// that page (paging away or refreshing plain pages clears it).
    focus: Option<u64>,
}

impl HistoryNav {
    fn new(anchor: Option<u64>) -> Self {
        Self {
            current: HistoryRead {
                before_seq: anchor.unwrap_or(LATEST_HISTORY),
                limit: HISTORY_PAGE_EVENTS,
            },
            snapshot_end: None,
            older: None,
            focus: None,
        }
    }

    /// Page ending at (and including) `seq`: the bridge slices raw
    /// `[before-limit, before)`, so `before = seq + 1` puts the match at
    /// the page end. `seq` came from the live log and the log is
    /// append-only, so this bound stays within the observed end.
    fn at_seq(seq: u64) -> Self {
        let mut nav = Self::new(Some(seq.saturating_add(1)));
        nav.focus = Some(seq);
        nav
    }

    fn apply(&mut self, page: &HistoryPage) {
        let end = *self.snapshot_end.get_or_insert(page.log_end);
        if self.current.before_seq == LATEST_HISTORY {
            // Resolve the moving shortcut once, so refresh and bracket round trips
            // never re-read a shifted tail after background activity.
            self.current.before_seq = end;
        }
        self.older = page
            .cursor
            .filter(|seq| page.has_more && *seq > 0 && *seq < self.current.before_seq);
    }

    fn newer(&self) -> Option<HistoryRead> {
        let start = self.current.before_seq;
        let remaining = self.snapshot_end?.checked_sub(start)?;
        // Use a shorter last page instead of overlapping the previous page.
        let limit = remaining.min(HISTORY_PAGE_EVENTS);
        (limit > 0).then_some(HistoryRead {
            before_seq: start + limit,
            limit,
        })
    }

    fn step(&mut self, code: KeyCode) -> bool {
        let read = match code {
            KeyCode::Char('[') => self.older.map(|before_seq| HistoryRead {
                before_seq,
                limit: HISTORY_PAGE_EVENTS,
            }),
            KeyCode::Char(']') => self.newer(),
            KeyCode::Char('l' | 'L') => {
                *self = Self::new(None);
                return true;
            }
            _ => None,
        };
        if let Some(read) = read {
            self.current = read;
            self.older = None;
        }
        read.is_some()
    }
}

struct Nav<C> {
    current: C,
    next: Option<C>,
    prior: VecDeque<C>,
}

impl<C> Nav<C> {
    fn new(current: C) -> Self {
        Self {
            current,
            next: None,
            prior: VecDeque::new(),
        }
    }

    fn step(&mut self, code: KeyCode) -> bool {
        let next = match code {
            KeyCode::Char('[') => self.next.take(),
            KeyCode::Char(']') => self.prior.pop_back(),
            _ => None,
        };
        if let Some(next) = next {
            let previous = std::mem::replace(&mut self.current, next);
            if code == KeyCode::Char('[') {
                if self.prior.len() == 128 {
                    self.prior.pop_front();
                }
                self.prior.push_back(previous);
            }
            return true;
        }
        false
    }

    fn hint(&self, base: &str, fetching: bool) -> String {
        if fetching {
            return "Esc close".into();
        }
        let older = if self.next.is_some() {
            " · [ next"
        } else {
            ""
        };
        let newer = if self.prior.is_empty() {
            ""
        } else {
            " · ] previous"
        };
        format!("{base}{older}{newer} · F5 refresh")
    }
}

enum Screen {
    Turns {
        nav: Nav<Option<u64>>,
        picker: Picker,
        entries: Vec<TurnEntry>,
    },
    Older {
        nav: HistoryNav,
        pane: Pane,
    },
    Search {
        nav: Nav<Option<String>>,
        query: String,
        picker: Picker,
        hits: Vec<SearchHit>,
    },
    Turn {
        seq: Option<u64>,
        pane: Pane,
    },
    Files {
        seq: u64,
        picker: Picker,
    },
    Diff {
        seq: u64,
        index: usize,
        pane: Pane,
    },
}

impl Screen {
    fn status(&mut self, message: &str) {
        match self {
            Self::Turns { picker, .. }
            | Self::Search { picker, .. }
            | Self::Files { picker, .. } => {
                picker.set_page_items(Vec::new());
                picker.empty = crate::display::safe_text(message);
            }
            Self::Older { pane, .. } | Self::Turn { pane, .. } | Self::Diff { pane, .. } => {
                pane.message(message)
            }
        }
    }
}

enum Row {
    Heading(String),
    Text(String),
    Diff(String),
}

/// Unlike prose, a diff must not lose whitespace when a line wraps.
fn wrap_diff(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    let trailing = text.trim_end_matches(' ').len().max(1); // Preserve the context prefix.
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut columns = 0;
    for (offset, ch) in text.char_indices() {
        let ch = match ch {
            ' ' if offset >= trailing => '·',
            ch => ch,
        };
        let cells = ch.width().unwrap_or_default();
        if columns > 0 && columns + cells > width {
            lines.push(Line::styled(std::mem::take(&mut line), style));
            columns = 0;
        }
        line.push(ch);
        columns += cells;
    }
    lines.push(Line::styled(line, style));
    lines
}

struct Pane {
    title: String,
    content: Vec<Row>,
    wrapped: Vec<Line<'static>>,
    layout: Option<(usize, usize)>,
    scroll: usize,
    bottom: usize,
    page: usize,
    /// Land at the end of each set page (search-match navigation opens
    /// on the page ending at the match). Render clamps to `bottom`.
    land_bottom: bool,
}

impl Pane {
    fn new(title: String) -> Self {
        Self {
            title,
            content: Vec::new(),
            wrapped: Vec::new(),
            layout: None,
            scroll: 0,
            bottom: 0,
            page: 1,
            land_bottom: false,
        }
    }

    fn set(&mut self, content: Vec<Row>) {
        self.content = content;
        self.layout = None;
        self.scroll = if self.land_bottom { usize::MAX } else { 0 };
        self.bottom = 0;
    }

    fn message(&mut self, message: &str) {
        self.set(vec![Row::Text(message.into())]);
    }

    fn key(&mut self, code: KeyCode) {
        let step = self.page.saturating_sub(1).max(1);
        self.scroll = match code {
            KeyCode::Up => self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll.saturating_sub(step),
            KeyCode::PageDown => self.scroll.saturating_add(step),
            KeyCode::Home => 0,
            KeyCode::End => self.bottom,
            _ => self.scroll,
        }
        .min(self.bottom);
    }

    fn render(&mut self, frame: &mut Frame, hint: &str) {
        let t = theme::get();
        let area = frame.area();
        let width = area.width.saturating_sub(2).min(110);
        let height = area.height.saturating_sub(2).min(35);
        if width < 5 || height < 4 {
            return;
        }
        let panel = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        crate::dialog::backdrop(frame);
        let title = crate::display::review_flat(&self.title);
        let inner = crate::dialog::frame(frame, panel, &title, None, hint);
        let width = usize::from(inner.width);
        let layout = (width, theme::generation());
        if self.layout != Some(layout) {
            self.wrapped.clear();
            for row in &self.content {
                let (text, style) = match row {
                    Row::Heading(text) => (text, t.accent().patch(t.bold())),
                    Row::Text(text) => (text, t.text()),
                    Row::Diff(text) => (
                        text,
                        if text.starts_with("@@") {
                            t.accent()
                        } else if text.starts_with('+') {
                            t.fg(t.good)
                        } else if text.starts_with('-') {
                            t.fg(t.bad)
                        } else {
                            t.text()
                        },
                    ),
                };
                let diff = matches!(row, Row::Diff(_));
                let text =
                    crate::display::safe_text(&text.replace('\t', if diff { "⇥" } else { "    " }));
                for line in text.split('\n') {
                    if diff {
                        self.wrapped.extend(wrap_diff(line, width, style));
                    } else {
                        self.wrapped.extend(wrap(
                            &[Span::styled(line.to_owned(), style)],
                            width,
                            &[],
                            &[],
                        ));
                    }
                }
            }
            self.layout = Some(layout);
        }
        self.page = usize::from(inner.height);
        self.bottom = self.wrapped.len().saturating_sub(self.page);
        self.scroll = self.scroll.min(self.bottom);
        let mut rows: Vec<_> = self
            .wrapped
            .iter()
            .skip(self.scroll)
            .take(self.page)
            .cloned()
            .collect();
        rows.resize(self.page, Line::default());
        frame.render_widget(Paragraph::new(rows), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn assert_clean(text: &str) {
        assert!(
            !text.chars().any(crate::display::is_terminal_control),
            "unsafe character reached the frame: {text:#?}"
        );
    }

    #[test]
    fn review_pane_sanitizes_raw_rows_and_expands_tabs() {
        let mut pane = Pane::new("Diff · file\u{202e}\u{2028}\x1b".into());
        pane.set(vec![
            Row::Heading("Head\u{202e}\x1b".into()),
            Row::Text("body\u{2028}\u{2029}\x1b\ttabbed\nnext".into()),
            Row::Diff("+add\t\u{202e}\u{2028}\x1b".into()),
        ]);
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        terminal
            .draw(|frame| pane.render(frame, "esc back"))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert_clean(&text);
        assert!(text.contains('\u{fffd}'), "{text:#?}");
        assert!(text.contains("⇥"), "diff tabs expand: {text:#?}");
        assert!(text.contains("body") && text.contains("next"), "{text:#?}");

        pane.message("failed\u{202e}\u{2028}\x1b");
        terminal
            .draw(|frame| pane.render(frame, "esc back"))
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert_clean(&text);
        assert!(text.contains("failed"), "{text:#?}");
    }

    #[test]
    fn review_picker_sanitizes_raw_query_and_central_fields() {
        let mut review = Review::search("q\u{202e}\u{2028}\x1b".into());
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        terminal.draw(|frame| review.render(frame)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert_clean(&text);
        assert!(text.contains("Session content matches"), "{text:#?}");
    }
}
