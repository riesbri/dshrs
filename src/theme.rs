//! dshline's palettes (Tide, Ember, Paper, High contrast), ported from the
//! TypeScript frontend's role model: text, accent, tool, good, bad, warn,
//! chrome, muted and subdued. Everything else is derived from those roles,
//! so a palette swap restyles every surface at once, live.
use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};
use std::sync::atomic::{AtomicUsize, Ordering};

/// One phase of the running-dot pulse (bright, then dim): a 1.2 s cycle.
pub(crate) const PULSE_MS: u64 = 600;

pub struct Theme {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    /// Body text.
    pub text: Color,
    /// Brand: prompt mark, replies, focus, selection.
    pub accent: Color,
    /// Tool calls and their icons; also code keywords.
    pub tool: Color,
    pub good: Color,
    pub bad: Color,
    pub warn: Color,
    /// Borders and rails.
    pub chrome: Color,
    /// Hints and tertiary text.
    pub muted: Color,
    /// Secondary text: details, arguments, echoed metadata.
    pub subdued: Color,
    /// Background of the user's prompt band and selected rows.
    pub band: Color,
    /// Web links: blue in every colored palette.
    pub link: Color,
    /// Background tint of an added diff line; `Reset` draws it in `good`.
    pub added: Color,
    /// Background tint of a removed diff line; `Reset` draws it in `bad`.
    pub removed: Color,
}

pub const THEMES: [Theme; 4] = [
    Theme {
        id: "tide",
        name: "Tide",
        description: "Cool palette for a dark terminal",
        text: Color::Rgb(220, 230, 240),
        accent: Color::Rgb(122, 184, 245),
        tool: Color::Rgb(157, 140, 240),
        good: Color::Rgb(111, 208, 168),
        bad: Color::Rgb(242, 112, 110),
        warn: Color::Rgb(227, 196, 106),
        chrome: Color::Rgb(78, 91, 107),
        muted: Color::Rgb(107, 122, 140),
        subdued: Color::Rgb(143, 160, 178),
        band: Color::Rgb(30, 38, 50),
        link: Color::Rgb(86, 156, 255),
        added: Color::Rgb(24, 58, 44),
        removed: Color::Rgb(72, 30, 36),
    },
    Theme {
        id: "ember",
        name: "Ember",
        description: "Warm palette for a dark terminal",
        text: Color::Rgb(236, 224, 212),
        accent: Color::Rgb(240, 168, 104),
        tool: Color::Rgb(201, 162, 39),
        good: Color::Rgb(163, 199, 109),
        bad: Color::Rgb(229, 100, 107),
        warn: Color::Rgb(232, 163, 61),
        chrome: Color::Rgb(109, 93, 82),
        muted: Color::Rgb(138, 119, 103),
        subdued: Color::Rgb(169, 150, 134),
        band: Color::Rgb(44, 36, 31),
        link: Color::Rgb(110, 168, 254),
        added: Color::Rgb(40, 56, 30),
        removed: Color::Rgb(78, 34, 34),
    },
    Theme {
        id: "paper",
        name: "Paper",
        description: "For a light terminal",
        text: Color::Rgb(28, 28, 28),
        accent: Color::Rgb(11, 92, 173),
        tool: Color::Rgb(106, 63, 160),
        good: Color::Rgb(31, 122, 61),
        bad: Color::Rgb(179, 38, 30),
        warn: Color::Rgb(138, 90, 0),
        chrome: Color::Rgb(154, 154, 154),
        muted: Color::Rgb(110, 110, 110),
        subdued: Color::Rgb(74, 74, 74),
        band: Color::Rgb(232, 238, 246),
        link: Color::Rgb(9, 82, 204),
        added: Color::Rgb(218, 244, 224),
        removed: Color::Rgb(252, 226, 224),
    },
    Theme {
        id: "contrast",
        name: "High contrast",
        description: "Bright sixteen-colour palette that avoids dim and grey",
        text: Color::White,
        accent: Color::LightCyan,
        tool: Color::LightBlue,
        good: Color::LightGreen,
        bad: Color::LightRed,
        warn: Color::LightYellow,
        chrome: Color::Gray,
        muted: Color::Gray,
        subdued: Color::Gray,
        band: Color::Reset,
        link: Color::LightBlue,
        added: Color::Reset,
        removed: Color::Reset,
    },
];

/// Uncolored fallback for `NO_COLOR`; selection uses reverse video instead.
const PLAIN: Theme = Theme {
    id: "plain",
    name: "Plain",
    description: "No colors",
    text: Color::Reset,
    accent: Color::Reset,
    tool: Color::Reset,
    good: Color::Reset,
    bad: Color::Reset,
    warn: Color::Reset,
    chrome: Color::Reset,
    muted: Color::Reset,
    subdued: Color::Reset,
    band: Color::Reset,
    link: Color::Reset,
    added: Color::Reset,
    removed: Color::Reset,
};

/// Index into `THEMES`, or `usize::MAX` for `PLAIN`.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// Exact palette identity, including the Plain startup fallback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette(usize);

impl Palette {
    /// The uncolored fallback used for `NO_COLOR`.
    pub const PLAIN: Self = Self(usize::MAX);

    pub fn current() -> Self {
        Self(generation())
    }

    pub fn apply(self) {
        CURRENT.store(self.0, Ordering::Relaxed);
    }

    pub fn theme(self) -> &'static Theme {
        THEMES.get(self.0).unwrap_or(&PLAIN)
    }
}

/// Picks the startup palette: `NO_COLOR` wins, then `DSHRS_THEME`
/// (`tide`, `ember`, `paper`, `contrast`; `light` and `dark` are aliases),
/// then the theme saved from `/theme`.
pub fn init(saved: Option<&str>) {
    // Let the palette own NO_COLOR. Crossterm must emit live previews and
    // the color resets that repaint the screen when returning to Plain.
    crossterm::style::force_color_output(true);
    if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
        Palette::PLAIN.apply();
        return;
    }
    let wanted = std::env::var("DSHRS_THEME")
        .ok()
        .filter(|wanted| !wanted.is_empty());
    let wanted = match wanted.as_deref().or(saved).unwrap_or_default() {
        "light" => "paper",
        "dark" => "tide",
        other => other,
    };
    set(wanted);
}

/// Switches palettes by id; false when the id is unknown.
pub fn set(id: &str) -> bool {
    match THEMES.iter().position(|theme| theme.id == id) {
        Some(index) => {
            Palette(index).apply();
            true
        }
        None => false,
    }
}

/// Changes whenever the palette does; part of every render cache key.
pub fn generation() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

pub fn get() -> &'static Theme {
    Palette::current().theme()
}

impl Theme {
    pub fn fg(&self, color: Color) -> Style {
        Style::default().fg(color)
    }

    pub fn text(&self) -> Style {
        self.fg(self.text)
    }

    pub fn accent(&self) -> Style {
        self.fg(self.accent)
    }

    pub fn tool(&self) -> Style {
        self.fg(self.tool)
    }

    pub fn muted(&self) -> Style {
        self.fg(self.muted)
    }

    pub fn subdued(&self) -> Style {
        self.fg(self.subdued)
    }

    pub fn chrome(&self) -> Style {
        self.fg(self.chrome)
    }

    /// The border of the surface that has the keyboard: the ready composer or
    /// an open popup. Clearly brighter than `chrome`, which frames the rest.
    pub fn focus_border(&self) -> Style {
        self.fg(if self.id == "contrast" {
            self.text
        } else {
            self.subdued
        })
    }

    pub fn bold(&self) -> Style {
        Style::default().add_modifier(Modifier::BOLD)
    }

    /// An added or removed diff line's text: body text on its tint where the
    /// palette has one, else the `good` or `bad` colour (nothing under Plain,
    /// where the `+`/`-` marker carries the meaning).
    pub fn diff_line(&self, added: bool) -> Style {
        let (tint, color) = if added {
            (self.added, self.good)
        } else {
            (self.removed, self.bad)
        };
        if tint == Color::Reset {
            self.fg(color)
        } else {
            self.fg(self.text).bg(tint)
        }
    }

    /// The `+`/`-` marker of a diff line: its colour, on the line's tint.
    pub fn diff_marker(&self, added: bool) -> Style {
        let color = if added { self.good } else { self.bad };
        self.diff_line(added).fg(color).add_modifier(Modifier::BOLD)
    }

    /// The user's prompt band.
    pub fn band(&self) -> Style {
        Style::default().bg(self.band)
    }

    /// Whether selected rows use reverse video instead of a colored band.
    /// Plain has no color, and High contrast has no band color; both would
    /// otherwise lose the highlight against an unstyled background.
    pub fn reverse_selection(&self) -> bool {
        self.accent == Color::Reset || self.band == Color::Reset
    }

    /// The highlighted row of a complete list entry: a band with accent
    /// text, or reverse video where there is no color.
    pub fn selected(&self) -> Style {
        if self.reverse_selection() {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            self.band().fg(self.accent).add_modifier(Modifier::BOLD)
        }
    }

    /// The `▌` marker and its trailing cell of a selected list row.
    pub fn selection_marker(&self) -> Style {
        if self.reverse_selection() {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            self.band().fg(self.accent)
        }
    }

    /// The primary label of a selected list row.
    pub fn selection_primary(&self) -> Style {
        if self.reverse_selection() {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            self.band().fg(self.text).add_modifier(Modifier::BOLD)
        }
    }

    /// Secondary text (details, descriptions) on a selected list row.
    pub fn selection_secondary(&self) -> Style {
        if self.reverse_selection() {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            self.band().fg(self.subdued)
        }
    }

    /// Filler that carries the selection across the full row.
    pub fn selection_fill(&self) -> Style {
        if self.reverse_selection() {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            self.band()
        }
    }

    /// Puts an existing style (a badge tone, for example) on a selected row.
    pub fn selection_on(&self, style: Style) -> Style {
        if self.reverse_selection() {
            style.add_modifier(Modifier::REVERSED)
        } else {
            style.bg(self.band)
        }
    }

    /// `text` colored along a gradient from the accent to the tool color.
    pub fn gradient(&self, text: &str) -> Vec<Span<'static>> {
        let (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) = (self.accent, self.tool) else {
            return vec![Span::styled(text.to_owned(), self.accent())];
        };
        let count = text.chars().count().max(2) - 1;
        text.chars()
            .enumerate()
            .map(|(index, ch)| {
                let mix = |a: u8, b: u8| {
                    (f32::from(a) + (f32::from(b) - f32::from(a)) * index as f32 / count as f32)
                        as u8
                };
                Span::styled(
                    ch.to_string(),
                    self.fg(Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2)))
                        .add_modifier(Modifier::BOLD),
                )
            })
            .collect()
    }

    /// Neutral ink for the home whale. A short ramp keeps neighbouring
    /// cells the same colour, with more separation in the bright crest
    /// than the dim spray. Plain and High contrast omit the decoration.
    pub(crate) fn whale_ink(&self) -> Option<[Color; 9]> {
        let (Color::Rgb(r, g, b), Color::Rgb(red, green, blue)) = (self.band, self.subdued) else {
            return None;
        };
        Some(std::array::from_fn(|level| {
            let f = level as f32 / 8.0;
            let weight = f * (0.4 + 0.6 * f);
            let blend = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * weight) as u8;
            Color::Rgb(blend(r, red), blend(g, green), blend(b, blue))
        }))
    }

    /// Milliseconds per shimmer step: half a cell for RGB, a whole cell for ANSI.
    pub(crate) fn shimmer_step_ms(&self) -> Option<u64> {
        match (self.accent, self.text) {
            (Color::Reset, _) => None,
            (Color::Rgb(..), Color::Rgb(..)) => Some(60),
            _ => Some(120),
        }
    }

    /// Milliseconds per phase of the running-dot pulse, or `None` where the
    /// palette has no colour to pulse with. A multiple of both shimmer steps,
    /// so while the shimmer runs the pulse never adds a frame of its own.
    pub(crate) fn pulse_ms(&self) -> Option<u64> {
        self.shimmer_step_ms().map(|_| PULSE_MS)
    }

    /// A running status dot in its bright or dim phase. Only the colour
    /// changes, so the pulse never moves anything.
    pub(crate) fn pulse(&self, bright: bool) -> Style {
        if bright { self.text() } else { self.muted() }
    }

    /// Sweep a soft text-colored highlight across the accent-colored label.
    /// Activity labels are ASCII, so each character occupies one cell.
    pub(crate) fn shimmer(&self, text: &str, elapsed_ms: u128) -> Vec<Span<'static>> {
        let Some(step_ms) = self.shimmer_step_ms() else {
            return vec![Span::styled(text.to_owned(), self.text())];
        };
        let phase = elapsed_ms / u128::from(step_ms);
        let rgb = match (self.accent, self.text) {
            (Color::Rgb(ar, ag, ab), Color::Rgb(tr, tg, tb)) => Some(([ar, ag, ab], [tr, tg, tb])),
            _ => None,
        };
        let steps_per_cell = if rgb.is_some() { 2 } else { 1 };
        // One cell of run-in and run-out. Start with the leading edge already
        // visible, and wrap once only the trailing edge is left.
        let center = (phase % ((text.len() + 1) * steps_per_cell + 1) as u128) as usize;
        text.chars()
            .enumerate()
            .map(|(index, ch)| {
                let distance = ((index + 1) * steps_per_cell).abs_diff(center);
                let color = if let Some((base, peak)) = rgb {
                    let weight = 4 - distance.min(4) as u16;
                    let mix = |i: usize| {
                        ((u16::from(base[i]) * (4 - weight) + u16::from(peak[i]) * weight) / 4)
                            as u8
                    };
                    Color::Rgb(mix(0), mix(1), mix(2))
                } else if distance <= 1 {
                    self.text
                } else {
                    self.accent
                };
                Span::styled(ch.to_string(), self.fg(color))
            })
            .collect()
    }
}

/// Runs `f` with a specific palette and restores the previous one. Tests that
/// assert colors or modifiers share one lock so they cannot observe each
/// other's palette swap.
// NOTE: the palette is process-global (`CURRENT`) and tests run in parallel.
// Any test that asserts on rendered styles (colors, DIM, REVERSED, cell
// backgrounds), directly or through a helper, MUST run inside this lock,
// even if it expects the default palette: another test may hold a different
// one at that moment. The long-term fix is to pass the theme to
// rendering explicitly instead of reading a global.
#[cfg(test)]
pub fn with_test_palette<T>(id: &str, f: impl FnOnce() -> T) -> T {
    use std::sync::{Mutex, MutexGuard};

    static LOCK: Mutex<()> = Mutex::new(());
    let _lock: MutexGuard<'_, ()> = LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let previous = Palette::current();
    if id == "plain" {
        Palette::PLAIN.apply();
    } else {
        assert!(set(id), "unknown test palette {id}");
    }
    struct Restore(Palette);
    impl Drop for Restore {
        fn drop(&mut self) {
            self.0.apply();
        }
    }
    let _restore = Restore(previous);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reversed(style: Style) -> bool {
        style.add_modifier.contains(Modifier::REVERSED)
    }

    fn shimmer_colors(theme: &Theme, text: &str, elapsed_ms: u128) -> Vec<Color> {
        theme
            .shimmer(text, elapsed_ms)
            .iter()
            .filter(|span| !span.content.trim().is_empty())
            .map(|span| span.style.fg.unwrap())
            .collect()
    }

    #[test]
    fn rgb_shimmer_interpolates_without_dead_steps() {
        for theme in &THEMES[..3] {
            let label = "Connecting to Harness";
            let colors = |ms| shimmer_colors(theme, label, ms);
            assert_eq!(theme.shimmer_step_ms(), Some(60));
            let start = colors(0);
            assert_ne!(start[0], theme.accent);
            assert_ne!(start[0], theme.text);
            assert_eq!(start[1], theme.accent);
            assert_eq!(colors(59), start);
            assert_ne!(colors(60), start);
            assert_eq!(colors(119), colors(60));
            assert_eq!(colors(120)[0], theme.text);
            let steps = (label.len() as u128 + 1) * 2 + 1;
            for step in 0..steps {
                assert_ne!(
                    colors(step * 60),
                    colors((step + 1) * 60),
                    "{} step {step}",
                    theme.id
                );
            }
            assert_eq!(colors(steps * 60), start);
        }
    }

    #[test]
    fn ansi_shimmer_keeps_the_text_highlight_and_plain_stays_static() {
        let theme = &THEMES[3];
        let colors = |ms| shimmer_colors(theme, "A B", ms);
        assert_eq!(theme.shimmer_step_ms(), Some(120));
        assert_eq!(colors(0), vec![theme.text, theme.accent]);
        assert_eq!(colors(119), colors(0));
        assert_eq!(colors(120), colors(0));
        assert_eq!(colors(240), vec![theme.text, theme.text]);
        assert_eq!(PLAIN.shimmer_step_ms(), None);
        assert_eq!(shimmer_colors(&PLAIN, "A B", 0), vec![Color::Reset]);
        assert_eq!(PLAIN.shimmer("A B", 0), PLAIN.shimmer("A B", 120));
    }

    #[test]
    fn the_pulse_aligns_with_the_shimmer_and_changes_only_colour() {
        for theme in &THEMES {
            let step = theme.shimmer_step_ms().unwrap();
            assert_eq!(theme.pulse_ms().unwrap() % step, 0, "{}", theme.id);
            let (bright, dim) = (theme.pulse(true), theme.pulse(false));
            assert_ne!(bright.fg, dim.fg, "{}", theme.id);
            assert!(bright.add_modifier.is_empty() && dim.add_modifier.is_empty());
        }
        assert_eq!(PLAIN.pulse_ms(), None);
    }

    #[test]
    fn plain_and_contrast_selection_is_reverse_video() {
        for id in ["plain", "contrast"] {
            with_test_palette(id, || {
                let t = get();
                assert!(t.reverse_selection(), "{id}");
                for style in [
                    t.selected(),
                    t.selection_marker(),
                    t.selection_primary(),
                    t.selection_secondary(),
                    t.selection_fill(),
                    t.selection_on(t.fg(t.good)),
                ] {
                    assert!(reversed(style), "{id} {style:?}");
                }
            });
        }
    }

    #[test]
    fn colored_selection_uses_the_band_and_text_roles() {
        with_test_palette("tide", || {
            let t = get();
            assert!(!t.reverse_selection());
            assert_eq!(t.selection_primary().bg, Some(t.band));
            assert_eq!(t.selection_primary().fg, Some(t.text));
            assert!(t.selection_primary().add_modifier.contains(Modifier::BOLD));
            assert_eq!(t.selection_secondary().bg, Some(t.band));
            assert_eq!(t.selection_secondary().fg, Some(t.subdued));
            assert_eq!(t.selection_on(t.fg(t.good)).bg, Some(t.band));
            assert_eq!(t.selection_on(t.fg(t.good)).fg, Some(t.good));
        });
    }
}
