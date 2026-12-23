//! One breach on a fresh page, then clear the page. The atlas is packed
//! offline by scripts/pack-whale.py (DeepSeek Harness, MIT; see NOTICE).

use crate::theme;
use ratatui::{Frame, layout::Rect};
use std::time::{Duration, Instant};

const ATLAS: &[u8] = include_bytes!("whale/breach.bin");
const WIDTH: usize = 192;
const HEIGHT: usize = 108;
const FRAMES: usize = 102;
const STEP: Duration = Duration::from_nanos(1_000_000_000 / 24);
const APEX: usize = 40;
const NATIVE_ROWS: u16 = 24;

pub(crate) enum Whale {
    Hidden,
    Still,
    /// Starts on the first frame that shows it, so nothing plays unseen
    /// behind a menu.
    Waiting,
    Playing(Instant),
}

impl Whale {
    pub(crate) fn start() -> Self {
        match std::env::var("DSHRS_WHALE").as_deref() {
            Ok("off" | "0") => Self::Hidden,
            Ok("static") => Self::Still,
            _ => Self::Waiting,
        }
    }

    /// Sample absolute frame boundaries. Resizing, closing a menu and late
    /// redraws pick up at the current pose rather than restarting playback.
    fn sample(&self, now: Instant) -> Option<(usize, Option<Instant>)> {
        let started = match self {
            Self::Hidden => return None,
            Self::Still => return Some((APEX, None)),
            Self::Waiting => now,
            Self::Playing(started) => *started,
        };
        let step = now.saturating_duration_since(started).as_nanos() / STEP.as_nanos();
        // The last pose schedules one clean redraw to remove the final spray.
        (step < FRAMES as u128).then(|| (step as usize, Some(started + STEP * (step as u32 + 1))))
    }

    pub(crate) fn render(
        &mut self,
        frame: &mut Frame,
        page: Rect,
        now: Instant,
    ) -> Option<Instant> {
        if matches!(self, Self::Waiting) {
            *self = Self::Playing(now);
        }
        // The header owns two lines. The last twelve dot rows in the atlas
        // are empty water; fit the remaining 192 × 96 into 2 × 4 dot cells.
        let room = page.height.saturating_sub(2);
        let (pose, next) = self.sample(now)?;
        let fit = room.min(page.width / 4);
        // Keep the native size in modest windows. In larger ones leave
        // about 10% margin at each edge of the limiting dimension.
        let height = fit.min(NATIVE_ROWS.max(fit * 4 / 5));
        if height < 12 {
            return None;
        }
        let ink = theme::get().whale_ink()?;
        let width = height * 4;
        let (inset, brightness) = if matches!(self, Self::Still) {
            // Centre the static pose without reserving space for landing.
            (height / 4, 7.0)
        } else {
            (0, 8.0)
        };
        let left = page.x + (page.width - width) / 2;
        let top = page.y + 2 + (room - height) / 2;
        let mut pixels = [0; WIDTH * HEIGHT];
        unpack(pose, &mut pixels);
        let buf = frame.buffer_mut();
        for y in 0..height {
            for x in inset..width {
                let (bits, level) = cell(&pixels, x, y, height);
                let shade = (level as f32 * brightness / 15.0).round() as usize;
                if bits != 0 && shade > 0 {
                    buf[(left + x - inset, top + y)]
                        .set_char(char::from_u32(0x2800 + u32::from(bits)).unwrap())
                        .set_fg(ink[shade]);
                }
            }
        }
        next
    }
}

/// Each frame is independent. A long pause never requires decoding earlier
/// frames. The output is a zeroed dot grid, not a terminal-sized allocation.
fn unpack(pose: usize, pixels: &mut [u8; WIDTH * HEIGHT]) {
    let (index, data) = ATLAS.split_at((FRAMES + 1) * 4);
    let offset = |n: usize| u32::from_le_bytes(index[n * 4..][..4].try_into().unwrap()) as usize;
    let mut at = 0;
    for &run in &data[offset(pose)..offset(pose + 1)] {
        if run < 128 {
            at += usize::from(run) + 1;
        } else {
            let end = at + usize::from((run >> 4) & 7) + 1;
            pixels[at..end].fill(run & 15);
            at = end;
        }
    }
    debug_assert_eq!(at, pixels.len());
}

/// Average each dot's footprint before thresholding. The mask carries the
/// outline and individual droplets; foreground intensity distinguishes the
/// bright back from the much fainter spray in the same eight-dot alphabet.
fn cell(pixels: &[u8], x: u16, y: u16, height: u16) -> (u8, u8) {
    const BITS: [u8; 8] = [1, 8, 2, 16, 4, 32, 64, 128];
    let mut dots = [0; 8];
    let mut peak = 0;
    // Bilinear sampling at dot centres, with 8 fractional bits. When
    // enlarging, clamp the outer half-pixels to the edge of the atlas.
    let scale = |p: u32, length: usize| {
        let centre = (2 * p + 1) * u32::from(NATIVE_ROWS) * 128 / u32::from(height);
        let pos = centre.saturating_sub(128).min((length as u32 - 1) * 256);
        ((pos / 256) as usize, pos % 256)
    };
    for (i, dot) in dots.iter_mut().enumerate() {
        let (u, fx) = scale(u32::from(x) * 2 + i as u32 % 2, WIDTH);
        let (v, fy) = scale(
            u32::from(y) * 4 + i as u32 / 2,
            usize::from(NATIVE_ROWS) * 4,
        );
        let at = v * WIDTH + u;
        let row = |a| u32::from(pixels[a]) * (256 - fx) + u32::from(pixels[a + 1]) * fx;
        let value = row(at) * (256 - fy) + row(at + WIDTH) * fy;
        *dot = ((value + 32768) >> 16) as u8;
        peak = peak.max(*dot);
    }
    let mut bits = 0u8;
    let mut total = 0;
    for (dot, bit) in dots.into_iter().zip(BITS) {
        if dot >= 3.max(peak / 3) {
            bits |= bit;
            total += dot;
        }
    }
    let mean = total / (bits.count_ones() as u8).max(1);
    (bits, (peak + mean) / 2)
}

#[cfg(test)]
mod tests;
