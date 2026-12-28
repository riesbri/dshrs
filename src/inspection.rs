//! Docked, read-only inspection panel for `/todos`, `/usage` and `/session`.
//!
//! The panel owns a small amount of transient presentation state: what was
//! asked, the loading/result/empty/unavailable/error state, and its scroll
//! offset. Harness remains the owner of every fact it displays.
use crate::{
    theme::{self, Theme},
    transcript::truncate,
    transport::{Todo, TodoStatus},
    wrap::wrap_rows,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

/// Largest panel including its frame and hint border.
pub const MAX_HEIGHT: u16 = 12;
const SCROLL_STEP: usize = 10;
const WHEEL_STEP: usize = 3;
const HINT: &str = "esc/ctrl+c close";
const SCROLL_HINT: &str = "↑↓ scroll · esc/ctrl+c close";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Todos,
    Usage,
    Session,
}

impl Kind {
    pub fn command(self) -> &'static str {
        match self {
            Self::Todos => "/todos",
            Self::Usage => "/usage",
            Self::Session => "/session",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Todos => "Todos",
            Self::Usage => "Usage",
            Self::Session => "Session",
        }
    }

    fn loading(self) -> &'static str {
        match self {
            Self::Todos => "Loading todos from Harness…",
            Self::Usage => "Loading usage from Harness…",
            Self::Session => "Loading session info from Harness…",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Loading,
    Todos { todos: Vec<Todo>, observed: bool },
    Lines(Vec<String>),
    Empty(String),
    Unavailable(String),
    Error(String),
}

/// Wrapped presentation of one snapshot at a width and palette generation.
/// The rows are reused across height queries and frames until one of those
/// inputs changes.
#[derive(Debug)]
struct Presentation {
    width: usize,
    theme: usize,
    rows: Vec<Line<'static>>,
}

#[cfg(test)]
#[derive(Debug, Default)]
struct LayoutMetrics {
    builds: usize,
    wrapped_rows: usize,
    rendered_rows: usize,
}

#[derive(Debug)]
pub struct Inspection {
    kind: Kind,
    state: State,
    scroll: usize,
    request: Option<u64>,
    /// About a subagent, and not the main agent.
    about_agent: bool,
    presentation: Option<Presentation>,
    #[cfg(test)]
    metrics: LayoutMetrics,
}

impl Inspection {
    pub fn loading(kind: Kind, request: u64) -> Self {
        Self {
            kind,
            state: State::Loading,
            scroll: 0,
            request: Some(request),
            about_agent: false,
            presentation: None,
            #[cfg(test)]
            metrics: LayoutMetrics::default(),
        }
    }

    /// No-bridge `/todos`: show the latest observed snapshot when one exists,
    /// otherwise the distinct empty/unavailable explanation.
    pub fn observed_todos(observed: Option<Vec<Todo>>) -> Self {
        let state = match observed {
            Some(todos) if !todos.is_empty() => State::Todos {
                todos,
                observed: true,
            },
            Some(_) => {
                State::Empty("Latest observed todo event was empty (no Harness bridge).".into())
            }
            None => State::Unavailable(
                "No todo snapshot observed for the latest turn (no Harness bridge).".into(),
            ),
        };
        Self {
            kind: Kind::Todos,
            state,
            scroll: 0,
            request: None,
            about_agent: false,
            presentation: None,
            #[cfg(test)]
            metrics: LayoutMetrics::default(),
        }
    }

    pub fn of_agent(self) -> Self {
        Self {
            about_agent: true,
            ..self
        }
    }

    pub fn about_agent(&self) -> bool {
        self.about_agent
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    #[cfg(test)]
    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn request(&self) -> Option<u64> {
        self.request
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, State::Loading)
    }

    pub fn clear_request(&mut self) {
        self.request = None;
    }

    fn set_state(&mut self, state: State) {
        self.state = state;
        self.presentation = None;
        self.scroll = 0;
    }

    pub fn set_todos(&mut self, todos: Vec<Todo>, observed: bool) {
        self.set_state(State::Todos { todos, observed });
    }

    pub fn set_lines(&mut self, lines: Vec<String>) {
        self.set_state(State::Lines(lines));
    }

    pub fn set_empty(&mut self, message: String) {
        self.set_state(State::Empty(message));
    }

    pub fn set_unavailable(&mut self, message: String) {
        self.set_state(State::Unavailable(message));
    }

    pub fn set_error(&mut self, message: String) {
        self.set_state(State::Error(message));
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta);
    }

    pub fn page(&mut self, up: bool) {
        self.scroll_by(if up {
            -(SCROLL_STEP as isize)
        } else {
            SCROLL_STEP as isize
        });
    }

    pub fn scroll_top(&mut self) {
        self.scroll = 0;
    }

    pub fn scroll_end(&mut self) {
        self.scroll = usize::MAX;
    }

    pub fn wheel(&mut self, down: bool) {
        self.scroll_by(if down {
            WHEEL_STEP as isize
        } else {
            -(WHEEL_STEP as isize)
        });
    }

    /// Desired panel height in rows, including the frame and hint border,
    /// bounded by [`MAX_HEIGHT`]. Prepares the wrapped presentation for
    /// `width` so a following [`Self::render`] at the same width reuses it.
    pub fn desired_height(&mut self, width: u16) -> u16 {
        let inner = usize::from(width.saturating_sub(4)).max(1);
        let rows = self.prepare(inner).rows.len();
        (rows.min(usize::from(MAX_HEIGHT - 2)) as u16) + 2
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        if area.height == 0 || area.width == 0 {
            return;
        }
        let title = self.title();
        if area.height == 1 {
            compact(frame, area, &title);
            return;
        }
        // The frame's borders and padding.
        let width = usize::from(area.width.saturating_sub(4)).max(1);
        let total = self.prepare(width).rows.len();
        let scrolls = total > usize::from(area.height.saturating_sub(2));
        let hint = if scrolls { SCROLL_HINT } else { HINT };
        let inner = crate::dialog::frame(frame, area, &title, None, hint);
        let visible = usize::from(inner.height);
        self.scroll = self.scroll.min(total.saturating_sub(visible.max(1)));
        if visible > 0 {
            let rows = &self
                .presentation
                .as_ref()
                .expect("presentation prepared above")
                .rows;
            let shown: Vec<_> = rows
                .iter()
                .skip(self.scroll)
                .take(visible)
                .cloned()
                .collect();
            #[cfg(test)]
            {
                self.metrics.rendered_rows += shown.len();
            }
            frame.render_widget(Paragraph::new(shown), inner);
        }
    }

    /// Returns the wrapped presentation for `width` and the active palette,
    /// rebuilding it only when the snapshot, width or palette generation
    /// changed. Mutating the snapshot clears it.
    fn prepare(&mut self, width: usize) -> &Presentation {
        let width = width.max(1);
        let generation = theme::generation();
        let stale = self.presentation.as_ref().is_none_or(|presentation| {
            presentation.width != width || presentation.theme != generation
        });
        if stale {
            let rows = self.rows(width, theme::get());
            #[cfg(test)]
            {
                self.metrics.builds += 1;
                self.metrics.wrapped_rows += rows.len();
            }
            self.presentation = Some(Presentation {
                width,
                theme: generation,
                rows,
            });
        }
        self.presentation
            .as_ref()
            .expect("presentation prepared above")
    }

    fn title(&self) -> String {
        match (&self.state, self.kind) {
            (State::Todos { todos, .. }, Kind::Todos) => {
                let done = todos
                    .iter()
                    .filter(|todo| todo.status == TodoStatus::Done)
                    .count();
                format!("Todos {done}/{}", todos.len())
            }
            _ => self.kind.title().to_owned(),
        }
    }

    fn rows(&self, width: usize, t: &Theme) -> Vec<Line<'static>> {
        let width = width.max(1);
        let mut rows = Vec::new();
        match &self.state {
            State::Loading => {
                let line = self.kind.loading();
                rows.extend(
                    wrap_rows(
                        &[Span::styled(line, t.muted())],
                        width,
                        &[],
                        &[Span::raw("  ")],
                    )
                    .into_iter()
                    .map(|row| row.line),
                );
            }
            State::Todos { todos, observed } => {
                if *observed {
                    rows.extend(
                        wrap_rows(
                            &[Span::styled(
                                "Latest observed todo event (no Harness bridge):",
                                t.subdued(),
                            )],
                            width,
                            &[Span::styled("· ", t.muted())],
                            &[Span::raw("  ")],
                        )
                        .into_iter()
                        .map(|row| row.line),
                    );
                }
                for todo in todos {
                    let (mark, marker_style, text_style) = match todo.status {
                        TodoStatus::Done => (
                            "✓ ",
                            t.fg(t.good).add_modifier(Modifier::DIM),
                            t.muted().add_modifier(Modifier::CROSSED_OUT),
                        ),
                        TodoStatus::Active => (
                            "▸ ",
                            t.accent().add_modifier(Modifier::BOLD),
                            t.text().add_modifier(Modifier::BOLD),
                        ),
                        TodoStatus::Pending => ("○ ", t.subdued(), t.subdued()),
                    };
                    rows.extend(
                        wrap_rows(
                            &[Span::styled(
                                crate::display::safe_text(&todo.text),
                                text_style,
                            )],
                            width,
                            &[Span::raw("  "), Span::styled(mark, marker_style)],
                            &[Span::raw("    ")],
                        )
                        .into_iter()
                        .map(|row| row.line),
                    );
                }
            }
            State::Lines(lines) => {
                for line in lines {
                    rows.extend(
                        wrap_rows(
                            &[Span::styled(crate::display::safe_text(line), t.text())],
                            width,
                            &[Span::raw("  ")],
                            &[Span::raw("  ")],
                        )
                        .into_iter()
                        .map(|row| row.line),
                    );
                }
            }
            State::Empty(text) => {
                message_rows(&mut rows, "· ", t.muted(), text, t.subdued(), width)
            }
            State::Unavailable(text) => {
                message_rows(&mut rows, "○ ", t.muted(), text, t.muted(), width);
            }
            State::Error(text) => message_rows(
                &mut rows,
                "✕ ",
                t.fg(t.bad).add_modifier(Modifier::BOLD),
                text,
                t.fg(t.bad),
                width,
            ),
        }
        rows
    }
}

fn message_rows(
    rows: &mut Vec<Line<'static>>,
    mark: &str,
    mark_style: ratatui::style::Style,
    text: &str,
    style: ratatui::style::Style,
    width: usize,
) {
    rows.extend(
        wrap_rows(
            &[Span::styled(crate::display::safe_text(text), style)],
            width,
            &[Span::styled(mark.to_owned(), mark_style)],
            &[Span::raw("  ")],
        )
        .into_iter()
        .map(|row| row.line),
    );
}

/// One-row fallback for terminals with no room for a frame. The close hint is
/// kept whenever it fits, even when the title has to give way.
fn compact(frame: &mut Frame, area: Rect, title: &str) {
    let t = theme::get();
    let width = usize::from(area.width);
    let hint = HINT;
    let line = if width >= title.width() + hint.width() + 5 {
        Line::from(vec![
            Span::styled(
                format!(" {title} "),
                t.accent().add_modifier(Modifier::BOLD),
            ),
            Span::styled("· ", t.chrome()),
            Span::styled(hint, t.muted()),
            Span::raw(" "),
        ])
    } else if width >= hint.width() + 2 {
        Line::from(Span::styled(format!(" {hint} "), t.muted()))
    } else {
        Line::from(Span::styled(truncate(hint, width), t.muted()))
    };
    frame.render_widget(Paragraph::new(line), area);
}

#[cfg(test)]
mod tests;
