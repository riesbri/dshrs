//! What a click can act on, and text selection inside dialogs.
//!
//! Drawing code reports its clickable areas while it lays out a frame, so a
//! target always matches the cells on screen. The areas are collected per
//! thread (drawing is single-threaded) rather than through every render
//! signature; [`begin`] and [`take`] bracket one frame. `App` turns a click
//! into the action its key already has, so the mouse adds no second path.
use crate::select::nearby_click;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    buffer::{Buffer, Cell},
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
};
use std::{
    cell::RefCell,
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

/// How long a permission, question or sign-in panel must have been in place
/// before a click can answer it: one aimed at what was there before cannot.
pub const GUARD: Duration = Duration::from_millis(200);

/// Which mouse input dshrs takes from the terminal (`/settings`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    On,
    /// Only the wheel.
    Scroll,
    /// Nothing: the terminal keeps its own selection and scrolling.
    Off,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::On, Self::Scroll, Self::Off];

    pub fn id(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Scroll => "scroll",
            Self::Off => "off",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.id() == id)
    }
}

/// A screen that a title or footer item opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Chip {
    Model,
    Reasoning,
    Permissions,
    Context,
    Cache,
    Usage,
    Work,
    Shortcuts,
    /// Back to the live end of the transcript.
    Latest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Choose a row of the list in front. `id` names its content, so a row
    /// replaced between press and release is a different target.
    Row {
        index: usize,
        id: u64,
    },
    /// Press the key a hint names.
    Key(KeyEvent),
    Open(Chip),
    /// Open a row of the subagent list under the prompt, by its Work key.
    Agent(String),
    Link(String),
}

/// Identifies a row's content for [`Target::Row`].
pub fn id(content: impl Hash) -> u64 {
    let mut hash = DefaultHasher::new();
    content.hash(&mut hash);
    hash.finish()
}

/// Screen row `y` continues on the next one: the space the wrap removed, and
/// how many cells of indent the wrap added there.
#[derive(Clone)]
struct Soft {
    y: u16,
    join: String,
    indent: usize,
}

/// One frame's clickable areas.
#[derive(Default)]
pub struct Areas {
    targets: Vec<(Rect, Target)>,
    /// Text areas of the dialogs, for drag selection.
    surfaces: Vec<Rect>,
    soft: Vec<Soft>,
    /// The decision panel in front: its request and what it asks about.
    guard: Option<u64>,
}

thread_local! {
    static FRAME: RefCell<Areas> = RefCell::default();
}

fn frame<T>(edit: impl FnOnce(&mut Areas) -> T) -> T {
    FRAME.with_borrow_mut(edit)
}

/// Starts a layer: nothing drawn before it can be clicked any more.
pub fn begin() {
    frame(|areas| *areas = Areas::default());
}

pub fn take() -> Areas {
    frame(std::mem::take)
}

pub fn target(area: Rect, target: Target) {
    if !area.is_empty() {
        frame(|areas| areas.targets.push((area, target)));
    }
}

/// List row `index`, whose content is `content`.
pub fn row(area: Rect, index: usize, content: impl Hash) {
    target(
        area,
        Target::Row {
            index,
            id: id(content),
        },
    );
}

pub fn surface(area: Rect) {
    if !area.is_empty() {
        frame(|areas| areas.surfaces.push(area));
    }
}

/// The text on screen row `y` continues on the next row, after `indent`.
pub fn soft_wrap(y: u16, join: String, indent: usize) {
    frame(|areas| areas.soft.push(Soft { y, join, indent }));
}

/// What was drawn decides something: see [`GUARD`]. `decision` identifies
/// the request and the text it is judged by.
pub fn guard(decision: impl Hash) {
    let decision = id(decision);
    frame(|areas| areas.guard = Some(decision));
}

/// Makes the keys of a drawn hint such as ` enter choose · esc close `
/// clickable. `line` starts at `x` and is cut at `right`.
pub fn hints(x: u16, y: u16, right: u16, line: &Line) {
    let text: String = line.spans.iter().map(|span| &*span.content).collect();
    let mut column = usize::from(x);
    for part in text.split(" · ") {
        let shown = part.trim();
        let start = column + (part.width() - part.trim_start().width());
        let end = (start + shown.width()).min(usize::from(right));
        if let Some(key) = hint_key(shown.split(' ').next().unwrap_or_default())
            && start < end
        {
            let area = Rect::new(start as u16, y, (end - start) as u16, 1);
            target(area, Target::Key(key));
        }
        column += part.width() + 3;
    }
}

/// The key a hint names, when pressing it once is all the hint means.
/// Pairs (`pgup/pgdn`) are ambiguous, and stopping a job (`k`) stays a
/// deliberate keypress.
fn hint_key(token: &str) -> Option<KeyEvent> {
    let token = token.to_ascii_lowercase();
    let token = match token.split_once('/') {
        Some(("esc", _)) => "esc",
        Some(_) => return None,
        None => &token,
    };
    let (modifiers, name) = if let Some(name) = token.strip_prefix("ctrl+") {
        (KeyModifiers::CONTROL, name)
    } else if token == "shift+tab" {
        return Some(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    } else {
        (KeyModifiers::NONE, token)
    };
    let mut chars = name.chars();
    let code = match (name, chars.next(), chars.next()) {
        ("enter", ..) => KeyCode::Enter,
        ("esc", ..) => KeyCode::Esc,
        ("tab", ..) => KeyCode::Tab,
        ("space", ..) => KeyCode::Char(' '),
        ("[" | "]", Some(ch), _) => KeyCode::Char(ch),
        (_, Some(ch), None) if modifiers == KeyModifiers::CONTROL => KeyCode::Char(ch),
        (_, Some('f'), Some(_)) => KeyCode::F(name[1..].parse().ok()?),
        _ => return None,
    };
    Some(KeyEvent::new(code, modifiers))
}

struct Press {
    at: (u16, u16),
    target: Target,
}

/// The pointer's state between frames.
#[derive(Default)]
pub struct Mouse {
    pub mode: Mode,
    areas: Areas,
    /// Where the pointer rests, until a key is pressed.
    pointer: Option<(u16, u16)>,
    press: Option<Press>,
    /// The last click that acted. The second press of a double-click must
    /// not reach whatever the first one opened.
    acted: Option<((u16, u16), Instant)>,
    /// The decision panel as last drawn, and since when the terminal shows
    /// it like that: `None` until [`Self::submitted`].
    guard: Option<(u64, Option<Instant>)>,
    pub text: TextSelection,
}

impl Mouse {
    /// Takes over the finished frame's areas, then draws the hover and the
    /// dialog selection on it.
    pub fn present(&mut self, areas: Areas, buffer: &mut Buffer) {
        self.guard = areas.guard.map(|decision| {
            // Any change to where or what the choices are starts the wait
            // again; so does the next request. The page behind may move.
            let choices: Vec<_> = areas
                .targets
                .iter()
                .filter_map(|(area, target)| match target {
                    Target::Row { index, id } => Some((*area, *index, *id)),
                    Target::Key(_) => Some((*area, usize::MAX, 0)),
                    Target::Open(_) | Target::Agent(_) | Target::Link(_) => None,
                })
                .collect();
            let look = id((decision, choices));
            match self.guard {
                Some((last, since)) if last == look => (look, since),
                _ => {
                    // A press on the previous request must not be released
                    // on this one: their rows can read the same. Nor may a
                    // held selection keep showing what it was about.
                    self.press = None;
                    self.text.cancel();
                    (look, None)
                }
            }
        });
        self.areas = areas;
        self.text
            .present(buffer, &self.areas, crate::theme::get().selected());
        if self.text.dragging() {
            return;
        }
        if let Some((area, target)) = self.pointer.and_then(|at| self.find(at)) {
            let t = crate::theme::get();
            let style = match target {
                Target::Row { .. } | Target::Agent(_) | Target::Link(_)
                    if !t.reverse_selection() =>
                {
                    t.band()
                }
                Target::Link(_) => Style::default().add_modifier(Modifier::BOLD),
                _ => Style::default().add_modifier(Modifier::UNDERLINED),
            };
            buffer.set_style(*area, style);
        }
    }

    /// The terminal has the frame last drawn. Only the first frame of a
    /// decision counts: a hover repaint leaves the panel the same.
    pub fn submitted(&mut self, at: Instant) {
        if let Some((_, since)) = &mut self.guard {
            since.get_or_insert(at);
        }
    }

    /// Since when the decision panel has been on screen as it is.
    pub fn decision_at(&self) -> Option<Instant> {
        self.guard.and_then(|(_, since)| since)
    }

    /// The frame never reached the terminal: nothing on it was seen.
    pub fn forget(&mut self) {
        self.areas = Areas::default();
        self.guard = None;
        self.press = None;
        self.text.cancel();
    }

    fn find(&self, (x, y): (u16, u16)) -> Option<&(Rect, Target)> {
        self.areas
            .targets
            .iter()
            .rev()
            .find(|(area, _)| area.contains((x, y).into()))
    }

    /// The pointer moved. True when what it highlights changed.
    pub fn moved(&mut self, x: u16, y: u16) -> bool {
        let before = self.pointer.and_then(|at| self.find(at));
        let changed = before != self.find((x, y));
        self.pointer = Some((x, y));
        changed
    }

    /// The keyboard took over; a resting pointer highlights nothing.
    pub fn rest(&mut self) {
        self.pointer = None;
        self.press = None;
        self.text.cancel();
    }

    /// Whether list rows of the layer in front lie under the pointer.
    pub fn over_surface(&self, x: u16, y: u16) -> bool {
        let at = (x, y).into();
        self.areas.surfaces.iter().any(|area| area.contains(at))
    }

    /// Records a press. False when the whole gesture must be ignored.
    pub fn down(&mut self, x: u16, y: u16, now: Instant) -> bool {
        self.pointer = Some((x, y));
        self.press = None;
        if self
            .acted
            .is_some_and(|acted| nearby_click(((x, y), now), acted))
        {
            return false;
        }
        let early = self
            .guard
            .is_some_and(|(_, since)| since.is_none_or(|since| now < since + GUARD));
        self.press = self
            .find((x, y))
            .filter(|_| !early)
            .map(|(_, target)| Press {
                at: (x, y),
                target: target.clone(),
            });
        true
    }

    /// The pointer moved with the button down. True while the gesture can
    /// still be a click: a hand rarely holds one exact cell.
    pub fn dragged(&mut self, x: u16, y: u16) -> bool {
        self.pointer = Some((x, y));
        let still = self
            .press
            .as_ref()
            .is_some_and(|press| press.at.1 == y && press.at.0.abs_diff(x) <= 1);
        if !still {
            self.press = None;
        }
        still
    }

    /// The button was released. Returns the target when press and release
    /// hit the same one and it is still there.
    pub fn up(&mut self, x: u16, y: u16, now: Instant) -> Option<Target> {
        self.dragged(x, y);
        let press = self.press.take()?;
        let (_, target) = self.find((x, y))?;
        if *target != press.target {
            return None;
        }
        self.acted = Some(((x, y), now));
        Some(press.target)
    }
}

/// Drag selection over a dialog's drawn text. The pressed area is redrawn
/// from its snapshot until release, so the text cannot change under it, and
/// the copy comes from that same snapshot.
#[derive(Default)]
pub struct TextSelection {
    held: Option<Held>,
}

struct Held {
    area: Rect,
    cells: Vec<Cell>,
    soft: Vec<Soft>,
    anchor: (u16, u16),
    end: (u16, u16),
    dragging: bool,
}

impl TextSelection {
    pub fn cancel(&mut self) {
        self.held = None;
    }

    pub fn dragging(&self) -> bool {
        self.held.as_ref().is_some_and(|held| held.dragging)
    }

    fn present(&mut self, buffer: &mut Buffer, areas: &Areas, style: Style) {
        let Some(held) = &mut self.held else {
            return;
        };
        if !areas.surfaces.contains(&held.area) {
            self.held = None;
            return;
        }
        if held.cells.is_empty() {
            held.cells = held.area.positions().map(|at| buffer[at].clone()).collect();
            held.soft.clone_from(&areas.soft);
        } else if held.dragging {
            for (at, cell) in held.area.positions().zip(&held.cells) {
                buffer[at] = cell.clone();
            }
        } else if held.rows().any(|row| {
            row.positions()
                .any(|at| buffer[at].symbol() != held.cell(at.x, at.y).symbol())
        }) {
            self.held = None;
            return;
        }
        for row in held.rows() {
            buffer.set_style(row, style);
        }
    }

    /// Starts a drag on the text area under the pointer. The snapshot is
    /// taken from the frame drawn for the press.
    pub fn down(&mut self, areas: &Areas, x: u16, y: u16) -> bool {
        let at = (x, y).into();
        self.held = areas
            .surfaces
            .iter()
            .rev()
            .find(|area| area.contains(at))
            .map(|area| Held {
                area: *area,
                cells: Vec::new(),
                soft: Vec::new(),
                anchor: (x, y),
                end: (x, y),
                dragging: true,
            });
        self.held.is_some()
    }

    pub fn extend(&mut self, x: u16, y: u16) {
        if let Some(held) = self.held.as_mut().filter(|held| held.dragging) {
            held.end = (
                x.clamp(held.area.x, held.area.right() - 1),
                y.clamp(held.area.y, held.area.bottom() - 1),
            );
        }
    }

    /// Ends the drag with the text to copy; a plain click copies nothing.
    pub fn up(&mut self, x: u16, y: u16) -> Option<String> {
        self.extend(x, y);
        let held = self.held.as_mut().filter(|held| held.dragging)?;
        held.dragging = false;
        let text = held.text();
        if text.is_none() {
            self.held = None;
        }
        text
    }
}

impl Mouse {
    pub fn select_text(&mut self, x: u16, y: u16) -> bool {
        self.text.down(&self.areas, x, y)
    }
}

impl TextSelection {
    /// The highlighted text, if any.
    pub fn text(&self) -> Option<String> {
        self.held.as_ref()?.text()
    }
}

impl Held {
    fn cell(&self, x: u16, y: u16) -> &Cell {
        let row = usize::from(y - self.area.y) * usize::from(self.area.width);
        &self.cells[row + usize::from(x - self.area.x)]
    }

    /// The selected cells, one rect per row, both ends included.
    fn rows(&self) -> impl Iterator<Item = Rect> + use<> {
        let area = self.area;
        let moved = self.anchor != self.end;
        let key = |(x, y): (u16, u16)| (y, x);
        let (from, to) = if key(self.anchor) <= key(self.end) {
            (self.anchor, self.end)
        } else {
            (self.end, self.anchor)
        };
        (from.1..=to.1).filter(move |_| moved).map(move |y| {
            let start = if y == from.1 { from.0 } else { area.x };
            let end = if y == to.1 { to.0 + 1 } else { area.right() };
            Rect::new(start, y, end - start, 1)
        })
    }

    fn text(&self) -> Option<String> {
        if self.cells.is_empty() {
            return None;
        }
        let mut out = String::new();
        let first = self.anchor.1.min(self.end.1);
        let mut wrapped: Option<&Soft> = None;
        for row in self.rows() {
            let mut line = String::new();
            let mut x = row.x;
            match wrapped {
                Some(soft) => {
                    out.push_str(&soft.join);
                    x += soft.indent as u16;
                }
                None if row.y > first => out.push('\n'),
                None => {}
            }
            while x < row.right() {
                let symbol = self.cell(x, row.y).symbol();
                line.push_str(symbol);
                x += symbol.width().max(1) as u16;
            }
            out.push_str(line.trim_end());
            wrapped = self.soft.iter().find(|soft| soft.y == row.y);
        }
        let out = out.trim_end().to_owned();
        (!out.trim().is_empty()).then_some(out)
    }
}

#[cfg(test)]
mod tests;
