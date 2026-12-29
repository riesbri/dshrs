use crate::{
    app::{Accept, AgentView, App, Connection, PendingSteerState, Suggestion, Tone, Verb},
    chrome_selection::{Chrome, Target},
    display::{self, safe_text},
    mouse::Chip,
    select,
    stopwatch::format_duration,
    theme,
    tokens::{compact, millions},
    transcript::truncate,
    transport::ModelChange,
    viewport::Geometry,
    work::{conversation::Status, list::Stop, model::WorkCounts},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Modifier,
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Clear, Paragraph, Scrollbar, ScrollbarOrientation,
        ScrollbarState,
    },
};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

const CONNECTION_SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const CONNECTION_FRAME_MS: u64 = 120;
const VOICE_METER_SEGMENTS: usize = 12;
const VOICE_METER_MIN: usize = 8;
/// Detail cells kept visible when the meter must be shortened.
const VOICE_DETAIL_KEEP: usize = 5;
const COMPOSER_ROWS: usize = 8;
const POPUP_ROWS: usize = 8;
const QUEUE_ROWS: usize = 3;
/// Room left for steer text before the label switches to its short form.
const PENDING_STEER_MIN_TEXT: usize = 6;
/// The activity band keeps one row in every state so a turn starting or
/// ending never changes the transcript page. The status line owns the row
/// whenever it has something to show; the divider borrows it when free.
const ACTIVITY_ROWS: u16 = 1;
/// Transcript rows the subagent list leaves on a short terminal.
const AGENTS_MIN_TRANSCRIPT: u16 = 4;
/// Terminals at least this tall leave a blank row under the transcript.
const TRANSCRIPT_GAP_HEIGHT: u16 = 20;

/// The transcript's page within its area: all of it, less a blank last row
/// that sets the rows below apart. It depends on the terminal's height and
/// not on what those rows say, so a turn that starts or ends never moves
/// the transcript.
fn transcript_page(history: Rect, height: u16) -> Rect {
    let gap = u16::from(height >= TRANSCRIPT_GAP_HEIGHT && history.height > 4);
    Rect {
        height: history.height - gap,
        ..history
    }
}

#[cfg(test)]
pub fn render(app: &mut App, frame: &mut Frame) {
    render_at(app, frame, Instant::now());
}

/// Scheduling hints for the animations that were actually visible in a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ActivityFrames {
    pub next: Option<Instant>,
    /// The visible footer output counter can change on its next 16 ms frame.
    pub tokens: bool,
}

impl ActivityFrames {
    fn at(&mut self, next: Instant) {
        self.next = Some(self.next.map_or(next, |previous| previous.min(next)));
    }
}

/// The step `now` is in, counted from the activity clock's `started`, and
/// when the next step begins. Shared by every activity animation, so their
/// boundaries line up.
fn phase_step(started: Instant, now: Instant, step_ms: u64) -> (u128, Option<Instant>) {
    let step = u128::from(step_ms) * 1_000_000;
    let elapsed = now.saturating_duration_since(started).as_nanos();
    let next = now
        .max(started)
        .checked_add(Duration::from_nanos((step - elapsed % step) as u64));
    (elapsed / step, next)
}

/// The status-dot pulse at `now`: whether dots are in their bright phase,
/// and when the phase next changes. `None` when nothing may animate: no
/// running turn, the app not actively processing (waiting for a decision,
/// sign-in, replay or compaction), a palette without colour (Plain,
/// `NO_COLOR`; High contrast still pulses, by colour only), an open dialog,
/// or any panel waiting for the user's decision (approval, sign-in, plan
/// review or question), during which nothing runs. Like the shimmer, its
/// phase is measured from the activity clock, so the two stay aligned.
fn pulse_phase(app: &App, now: Instant) -> Option<(bool, Instant)> {
    if app.modal.is_some()
        || app.connection != Connection::Ready
        || !app.interactions.is_empty()
        || app.replaying()
        || app.sign_in_status().is_some()
    {
        return None;
    }
    let started = match app.agent_view() {
        Some(view) => (*view.status() == Status::Running).then_some(view.since),
        None => app
            .started
            .filter(|_| app.running && app.working_verb().is_some()),
    };
    pulse_since(started?, now)
}

/// Whether a pulse that began at `started` is bright, and until when.
fn pulse_since(started: Instant, now: Instant) -> Option<(bool, Instant)> {
    let (step, next) = phase_step(started, now, theme::get().pulse_ms()?);
    Some((step.is_multiple_of(2), next?))
}

/// The pulse of the subagents listed while the conversation on screen rests:
/// they go on beside it. Counted from when the list appeared.
fn idle_pulse(app: &App, now: Instant) -> Option<(bool, Instant)> {
    if app.modal.is_some() || app.connection != Connection::Ready {
        return None;
    }
    pulse_since(app.agent_list.since?, now)
}

/// Draws the screen and samples its animations at the same monotonic `now`.
pub(crate) fn render_at(app: &mut App, frame: &mut Frame, now: Instant) -> ActivityFrames {
    crate::mouse::begin();
    let activity = app.on_page(|app| render_screen(app, frame, now));
    app.mouse.present(crate::mouse::take(), frame.buffer_mut());
    activity
}

fn render_screen(app: &mut App, frame: &mut Frame, now: Instant) -> ActivityFrames {
    let area = frame.area();
    app.sync_find();
    app.steers
        .reconcile_selection(app.selection.active(), !app.viewport.away_from_tail());
    let pulse = pulse_phase(app, now);
    let text_width = usize::from(area.width.saturating_sub(6)).max(1);
    let layout = app.draft.layout(text_width);
    app.composer_width = text_width;
    let rows = layout.rows.len().clamp(1, COMPOSER_ROWS);
    let suggestions = app.suggestions();
    let plan_review = app.plan_review_active();
    let inspection = matches!(app.modal, Some(crate::modal::Modal::Inspection(_)));
    // The docked inspection panel keeps transcript scroll and selection
    // semantics: it only reserves rows from the viewport, so do not drop an
    // existing selection while it is open.
    if (app.modal.is_some() && !inspection)
        || (!plan_review && (!app.interactions.is_empty() || !suggestions.is_empty()))
    {
        app.cancel_page_selection();
    }
    let prompt_state = PromptState::from(&*app);
    let help = matches!(app.modal, Some(crate::modal::Modal::Help));
    if let Some(interaction) = app.interactions.front() {
        app.composer_selection.invalidate();
        app.agent_list.hide();
        let min_panel = if interaction.is_approval() { 5 } else { 3 };
        let height = interaction
            .height(area.width)
            .min(area.height.saturating_sub(3).max(min_panel))
            .min(area.height);
        let activity = ACTIVITY_ROWS.min(area.height.saturating_sub(height).saturating_sub(1));
        let room = area.height.saturating_sub(height).saturating_sub(activity);
        let steers = (pending_steer_count(app) as u16).min(room.saturating_sub(1));
        let mut constraints = vec![Constraint::Min(0)];
        if steers > 0 {
            constraints.push(Constraint::Length(steers));
        }
        constraints.push(Constraint::Length(activity));
        constraints.push(Constraint::Length(height));
        let areas = Layout::vertical(constraints).split(area);
        let (history, steer_area, activity, panel) = if steers > 0 {
            (areas[0], areas[1], areas[2], areas[3])
        } else {
            (
                areas[0],
                Rect::new(areas[1].x, areas[1].y, areas[1].width, 0),
                areas[1],
                areas[2],
            )
        };
        let page = transcript_page(history, area.height);
        let pulsing = transcript(app, frame, page, now, pulse);
        pending_steers(app, frame, steer_area);
        let mut activity_frames = activity_line(app, frame, activity, now).unwrap_or_else(|| {
            divider(app, frame, activity);
            ActivityFrames::default()
        });
        if let Some(next) = pulsing {
            activity_frames.at(next);
        }
        // The panel owns every click, also beside itself.
        crate::mouse::begin();
        if let Some(interaction) = app.interactions.front() {
            interaction.render(frame, panel);
        }
        app.chrome_selection
            .present(frame.buffer_mut(), &[], theme::get().selected());
        return activity_frames;
    }
    let queued = app.waiting().count().min(QUEUE_ROWS);
    let chips = u16::from(!app.staged.is_empty());
    let voice_rows =
        u16::from(app.voice_mode != crate::voice::Mode::Disabled || app.voice_error.is_some());
    let find_rows = u16::from(app.find.is_some());
    let fixed = (rows as u16 + 2)
        .saturating_add(1)
        .saturating_add(ACTIVITY_ROWS)
        .saturating_add(queued as u16)
        .saturating_add(chips)
        .saturating_add(voice_rows)
        .saturating_add(find_rows);
    let agents = app
        .agent_list
        .height(area.height.saturating_sub(fixed + AGENTS_MIN_TRANSCRIPT));
    let fixed = fixed.saturating_add(agents);
    // The inspection panel takes its rows from the transcript viewport, never
    // from the composer or footer; on very short terminals the transcript
    // yields first and the panel falls back to fewer framed/compact rows.
    let panel_height = if let Some(crate::modal::Modal::Inspection(panel)) = &mut app.modal {
        panel
            .desired_height(area.width)
            .min(area.height.saturating_sub(fixed))
    } else {
        0
    };
    // Never let pending rows crowd out the composer or the one transcript row.
    let steers = (pending_steer_count(app) as u16).min(
        area.height
            .saturating_sub(fixed.saturating_add(panel_height).saturating_add(1)),
    );
    let history_constraint = if inspection {
        Constraint::Length(
            area.height
                .saturating_sub(fixed)
                .saturating_sub(panel_height)
                .saturating_sub(steers),
        )
    } else {
        Constraint::Min(1)
    };
    // Optional rows join the layout only when they have height, so a short
    // terminal shares its rows exactly as it does without them.
    let mut constraints = vec![history_constraint];
    if panel_height > 0 {
        constraints.push(Constraint::Length(panel_height));
    }
    if steers > 0 {
        constraints.push(Constraint::Length(steers));
    }
    constraints.extend([
        Constraint::Length(ACTIVITY_ROWS),
        Constraint::Length(queued as u16),
        Constraint::Length(chips),
        Constraint::Length(voice_rows),
        Constraint::Length(find_rows),
        Constraint::Length(rows as u16 + 2),
        Constraint::Length(1),
    ]);
    if agents > 0 {
        constraints.push(Constraint::Length(agents));
    }
    let areas = Layout::vertical(constraints).split(area);
    let mut next = areas.iter().copied();
    let history = next.next().unwrap_or_default();
    let empty = Rect::new(history.x, history.bottom(), history.width, 0);
    let panel_area = if panel_height > 0 {
        next.next().unwrap_or(empty)
    } else {
        empty
    };
    let steer_area = if steers > 0 {
        next.next().unwrap_or(empty)
    } else {
        empty
    };
    let [activity, queue, staged, voice, find_area, composer, footer] =
        std::array::from_fn(|_| next.next().unwrap_or_default());
    let agents_area = if agents > 0 {
        next.next().unwrap_or(empty)
    } else {
        empty
    };
    let page = transcript_page(history, area.height);
    let pulsing = transcript(app, frame, page, now, pulse);
    pending_steers(app, frame, steer_area);
    // The status line owns the activity row; the divider only borrows it when
    // no status needs it, so the two can never overwrite each other.
    let mut activity_frames = activity_line(app, frame, activity, now).unwrap_or_else(|| {
        divider(app, frame, activity);
        ActivityFrames::default()
    });
    // A live dot on the page pulses; one scrolled out of view does not.
    if let Some(next) = pulsing {
        activity_frames.at(next);
    }
    // Decoration only: never a row in scroll, search, selection or copy.
    if app.whale_enabled
        && app.fresh_session()
        && !app.viewing()
        && app.modal.is_none()
        && app.find.is_none()
        && suggestions.is_empty()
        && app.sign_in_status().is_none()
        && let Some(next) = app.whale.render(frame, page, now)
    {
        activity_frames.at(next);
    }
    queue_rows(app, frame, queue);
    staged_row(app, frame, staged);
    voice_row(app, frame, voice);
    find_bar(app, frame, find_area);
    let title = composer_box(
        app,
        frame,
        composer,
        layout,
        rows,
        prompt_state,
        suggestions.is_empty(),
    );
    let agents_pulse = pulse.or_else(|| idle_pulse(app, now));
    if let Some(next) = app.agent_list.render(
        frame,
        agents_area,
        &app.work,
        app.running,
        agents_pulse,
        now,
    ) && app.modal.is_none()
    {
        activity_frames.at(next);
    }
    let mut footer_text = Default::default();
    let mut footer_tokens = footer_line(
        app,
        frame,
        footer,
        !suggestions.is_empty(),
        prompt_state,
        &mut footer_text,
    );
    let required_rows = if help {
        shortcut_layout(history.width.saturating_sub(4)).rows
    } else {
        suggestions.len().min(POPUP_ROWS)
    };
    // A menu, panel or dialog in front owns the mouse: nothing drawn so far
    // can be clicked, under it or beside it.
    if app.modal.is_some() || !suggestions.is_empty() {
        crate::mouse::begin();
    }
    if panel_height > 0
        && let Some(crate::modal::Modal::Inspection(panel)) = app.modal.as_mut()
    {
        panel.render(frame, panel_area);
    }
    // Framed, just above the composer and as wide as it.
    let overlay = crate::dialog::dock(history, required_rows as u16 + 2);
    if help {
        if overlay.height >= 3 && overlay.width >= 10 {
            shortcuts(frame, overlay);
        } else if overlay.height >= 1 && overlay.width >= 4 {
            compact_shortcuts(frame, overlay);
        }
    } else if !suggestions.is_empty() {
        if overlay.height >= 3 && overlay.width >= 10 {
            popup(app, frame, overlay, &suggestions);
        } else if overlay.height >= 1 && overlay.width >= 4 {
            compact_popup(app, frame, overlay, &suggestions);
        }
    }
    // A terminal this short has no transcript row left. Reuse the footer row
    // rather than leaving a live slash selection completely invisible.
    if overlay.height == 0 && footer.height > 0 && footer.width >= 4 {
        if help {
            compact_shortcuts(frame, footer);
            footer_tokens = false;
        } else if !suggestions.is_empty() {
            compact_popup(app, frame, footer, &suggestions);
            footer_tokens = false;
        }
    }
    // A dialog owns the foreground while it is open. Its backdrop only dims
    // the screen, and Plain and High Contrast leave it unchanged, so do not
    // infer occlusion from what was drawn: explicitly suspend background
    // animation until the ordinary composed view returns.
    if app.modal.is_some() {
        footer_tokens = false;
    }
    // Chrome text is read from the frame as finally drawn, with nothing
    // selectable while a menu or dialog owns the mouse.
    let chrome: Vec<Target> = if app.modal.is_some() || !suggestions.is_empty() {
        Vec::new()
    } else {
        title
            .into_iter()
            .chain([Target {
                kind: Chrome::Footer,
                area: footer,
                runs: footer_text.to_vec(),
            }])
            .collect()
    };
    app.chrome_selection
        .present(frame.buffer_mut(), &chrome, theme::get().selected());
    if let Some(modal) = app.modal.as_mut().filter(|_| !help) {
        if matches!(modal, crate::modal::Modal::PasteEditor) {
            if let Some(editor) = &mut app.paste_editor {
                editor.render(frame);
            }
        } else if let crate::modal::Modal::Work(work) = modal {
            work.render(frame, &app.work, now);
        } else if !matches!(modal, crate::modal::Modal::Inspection(_)) {
            modal.render_at(frame, history, &app.history);
        }
        if matches!(modal, crate::modal::Modal::Work(_)) {
            return ActivityFrames::default();
        }
    }
    activity_frames.tokens |= footer_tokens;
    activity_frames
}

/// Draws the transcript page. Returns when it changes by itself next: a live
/// dot on the page pulses or a time shown for running work moves on. `None`
/// when neither is in view.
fn transcript(
    app: &mut App,
    frame: &mut Frame,
    area: Rect,
    now: Instant,
    pulse: Option<(bool, Instant)>,
) -> Option<Instant> {
    let t = theme::get();
    let content = Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(3),
        ..area
    };
    let width = usize::from(content.width).max(1);
    app.sync_find();
    let view = app.transcript_view();
    // Selection owns the last layout. Keep using the committed cell caches
    // and the live row cache, even if Harness has since changed both.
    let evicted = app.transcript.take_evicted_rows();
    let page = usize::from(area.height);
    let mut held = app.selection.view().filter(|_| app.selection.active());
    if let Some(previous) = held {
        app.selection
            .shift_up(evicted, previous.total.saturating_sub(evicted));
        // Chrome (for example, an activity or queue row) can take space
        // from the bottom. Don't let a release on a covered endpoint clamp
        // onto different text and turn a stationary click into a copy.
        let covered_endpoint = page < previous.page
            && app.selection.range().is_some_and(|(start, end)| {
                let top = previous.top.saturating_sub(evicted);
                let covered = top + page..top + previous.page;
                covered.contains(&start.row) || covered.contains(&end.row)
            });
        if previous.width != width
            || page == 0
            || previous.top < evicted
            || !app.selection.active()
            || (app.selection.dragging() && covered_endpoint)
        {
            app.cancel_selection();
            held = None;
        }
    }
    if held.is_some() {
        // The held layout lost exactly the evicted rows at its top.
        app.viewport.shift_up(evicted);
        app.transcript.note_held_shift(evicted);
    }
    let committed = if let Some(previous) = held {
        previous.committed.saturating_sub(evicted)
    } else {
        app.layout_live(width, view, now);
        app.transcript.height(width, view)
    };
    let geometry = Geometry {
        width,
        page,
        total: committed + app.live_rows.lines.len(),
    };
    // Eviction can also refold the cells that remain (a run of six becomes
    // five and opens), so subtracting rows cannot keep the fixed row on its
    // content: relocate it by cell id in the new layout, from its row in the
    // old one (never a saturated difference, which would confuse a row of
    // the evicted cell with the row after it). A held selection keeps the
    // snapshot until the transcript is laid out again.
    if held.is_none() {
        match app.transcript.take_relocation() {
            Some(relocation) => {
                let transcript = &app.transcript;
                app.viewport.relocate(
                    |row| relocation.relocate(transcript, row, committed),
                    geometry,
                );
            }
            None => app.viewport.shift_up(evicted),
        }
    }
    let bottom = geometry.bottom();
    if let Some(id) = app.tool_jump.take()
        && let Some(row) = app.transcript.tool_row(&id)
    {
        app.anchor = None;
        app.viewport.jump_to(row, geometry);
    }
    if let Some(id) = app.run_jump.take()
        && let Some(row) = app.transcript.run_row(id)
    {
        app.anchor = None;
        app.viewport.jump_to(row, geometry);
    }
    // A display switch or an inline toggle keeps the reader's place. While a
    // selection holds the old layout, wait for it to release.
    if held.is_none()
        && let Some((id, offset)) = app.anchor.take()
        && let Some(row) = app.transcript.row_of(id, offset)
    {
        app.viewport.jump_anchor(row, geometry);
    }
    // The same for a page whose top row is inside the provisional reply (a
    // streaming thought expanded where it was clicked).
    if held.is_none()
        && let Some(offset) = app.live_anchor.take()
    {
        app.viewport.jump_anchor(committed + offset, geometry);
    }
    if held.is_none() {
        app.place_find(geometry);
    }
    let top = app.viewport.frame(geometry, now);
    // Following the tail means everything that arrived has been seen.
    if !app.viewport.away_from_tail() {
        app.seen = app.transcript.arrivals();
    }
    let (mut visible, _) = app.transcript.rows_with_copy(top, page);
    let shown = visible.len();
    let remaining = page.saturating_sub(shown);
    let skip = top.saturating_sub(committed);
    visible.extend(
        app.live_rows
            .lines
            .iter()
            .skip(skip)
            .take(remaining)
            .cloned(),
    );
    // Cached rows keep live dots in their static style. Pulse them here,
    // on the cloned page, so the phase never invalidates the render cache.
    // The provisional preparing row is laid out each frame but pulses the
    // same way, so the two sources share one pass.
    let mut pulsing = app
        .next_second(now, width, committed, top..top + page)
        .filter(|_| held.is_none());
    if let Some((bright, next)) = pulse {
        let style = t.pulse(bright);
        let live = app.live_rows.pulses.iter().filter_map(|pulse| {
            let row = pulse.row.checked_sub(skip)?;
            (row < remaining).then_some(crate::transcript::Pulse {
                row: shown + row,
                ..*pulse
            })
        });
        for pulse in app.transcript.pulses(top, shown).into_iter().chain(live) {
            if let Some(span) = visible
                .get_mut(pulse.row)
                .and_then(|line| line.spans.get_mut(pulse.span))
            {
                span.style = span.style.patch(style);
                pulsing = Some(pulsing.map_or(next, |at| at.min(next)));
            }
        }
    }
    app.selection.set_view(select::View {
        x: content.x,
        y: content.y,
        width,
        page,
        top,
        total: geometry.total,
        committed,
    });
    let before = top.min(crate::links::MARGIN);
    let rows = app.copy_rows(
        committed,
        top - before,
        before + visible.len() + crate::links::MARGIN,
    );
    crate::links::mark(&mut visible, &rows, before, content);
    if app.selection.active() {
        let style = theme::get().selected();
        for (index, line) in visible.iter_mut().enumerate() {
            if let Some((from, to)) = app.selection.columns(top + index)
                && let Some(copy) = rows.get(before + index)
            {
                select::highlight(line, copy, from, to, style);
            }
        }
    }
    frame.render_widget(Paragraph::new(visible), content);

    // History browsing gets a scrollbar and a way back; the live tail stays clean.
    if app.viewport.showing_history() && area.height > 0 {
        let mut state = ScrollbarState::new(bottom)
            .viewport_content_length(page)
            .position(top);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(t.chrome())
                .thumb_symbol("┃")
                .thumb_style(t.subdued()),
            area,
            &mut state,
        );
    }
    pulsing
}

/// Cumulative output for the footer. Exact digits keep every step of the
/// catch-up visible; below one million they are no wider than the compact
/// form, so the footer stays compact without hiding small increments.
///
/// The notation is chosen from the confirmed target, not the animated value,
/// so a catch-up never changes formats halfway through. The digits are then
/// right-aligned to the target's width so neighbouring footer parts stay put
/// while the number grows.
fn footer_output(shown: u64, target: u64) -> String {
    let (shown, target) = if target < 1_000_000 {
        (shown.to_string(), target.to_string())
    } else {
        (millions(shown), millions(target))
    };
    format!("{shown:>width$}", width = target.width())
}

/// The Escape cue the status line carries while it occupies the divider row.
/// Selection and history browsing take precedence over interrupting the turn;
/// the divider keeps its fuller cue whenever that row is free.
fn activity_nav(app: &App) -> Option<String> {
    if app.selection.active() {
        Some(
            if app.selection.dragging() {
                "Esc cancel selection"
            } else {
                "Esc to latest"
            }
            .into(),
        )
    } else {
        let below = app.viewport.hidden_below();
        (below > 0).then(|| match unseen_label(app) {
            Some((_, short)) => format!("{short} ↓ {below} · Esc"),
            None => format!("↓ {below} · Esc"),
        })
    }
}

/// What arrived since the user stopped following the live tail, long and
/// short. Counted in cells (prompts, replies, notices, errors; tool calls when
/// nothing else arrived), never in rows or redraws; a tool result or a todo
/// update changes an existing cell and is not new.
fn unseen_label(app: &App) -> Option<(String, String)> {
    let unseen = app.unseen();
    let plural = |count: u64, one: &str, many: &str| {
        format!("{count} new {}", if count == 1 { one } else { many })
    };
    if unseen.messages > 0 {
        Some((
            plural(unseen.messages, "message", "messages"),
            format!("{} new", unseen.messages),
        ))
    } else if unseen.tools > 0 {
        Some((
            plural(unseen.tools, "tool call", "tool calls"),
            format!("{} new", unseen.tools),
        ))
    } else {
        None
    }
}

/// While browsing history, the row above the composer says how far below
/// the live tail is and how to get back. At the tail it stays blank.
fn divider(app: &App, frame: &mut Frame, area: Rect) {
    let t = theme::get();
    let Some(area) = area.rows().next() else {
        return;
    };
    let below = app.viewport.hidden_below();
    let width = usize::from(area.width);
    // The last turn's summary sits on the left of this free row:
    // `✻ Thought for 2m 57s · done 3:29 PM`. A navigation cue on the right
    // takes precedence when both do not fit.
    let finished = app.finished.as_ref().map(|finished| {
        let t = theme::get();
        let mut spans = vec![
            Span::raw(" "),
            Span::styled("✻ ", t.muted()),
            Span::styled(
                format!(
                    "{} for {}",
                    finished.verb.past(),
                    format_duration(finished.elapsed.as_millis() as u64)
                ),
                t.subdued(),
            ),
        ];
        if !finished.at.is_empty() {
            spans.push(Span::styled(format!(" · done {}", finished.at), t.muted()));
        }
        spans
    });
    let finished_width = |spans: &Vec<Span<'static>>| spans.iter().map(Span::width).sum::<usize>();
    // (new-content part, history part): history browsing alone keeps its
    // plain cue; content that arrived meanwhile is named first and bold.
    let labels: Vec<(String, String)> = if app.selection.active() && !app.selection.dragging() {
        vec![
            (String::new(), " Selection · Esc to latest ".into()),
            (String::new(), " Esc ".into()),
        ]
    } else if below > 0 {
        let more = if below == 1 { "line" } else { "lines" };
        let mut labels = Vec::with_capacity(4);
        if let Some((long, short)) = unseen_label(app) {
            labels.push((
                format!(" {long}"),
                format!(" · ↓ {below} more {more} · Esc to latest "),
            ));
            labels.push((format!(" {short}"), format!(" · ↓ {below} · Esc ")));
        }
        labels.push((
            String::new(),
            format!(" ↓ {below} more {more} · Esc to latest "),
        ));
        labels.push((String::new(), format!(" ↓ {below} · Esc ")));
        labels
    } else {
        // Drop the clock before dropping the row.
        if let Some(mut spans) = finished {
            if finished_width(&spans) > width && spans.len() > 3 {
                spans.truncate(3);
            }
            if finished_width(&spans) <= width {
                frame.render_widget(Paragraph::new(Line::from(spans)), area);
            }
        }
        return;
    };
    let Some((fresh, label)) = labels
        .into_iter()
        .find(|(fresh, label)| fresh.width() + label.width() + 2 <= width)
    else {
        return;
    };
    let cue = fresh.width() + label.width() + 2;
    crate::mouse::target(
        Rect::new(area.right() - cue as u16, area.y, cue as u16, 1),
        crate::mouse::Target::Open(Chip::Latest),
    );
    let mut spans = finished
        .filter(|spans| finished_width(spans) + 1 + cue <= width)
        .unwrap_or_default();
    let pad = width.saturating_sub(finished_width(&spans) + cue);
    let style = t.accent().bg(t.band);
    spans.extend([
        Span::raw(" ".repeat(pad)),
        Span::styled(fresh, style.add_modifier(Modifier::BOLD)),
        Span::styled(label, style),
    ]);
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

const ACTIVITY_DETAIL_SEPARATOR: &str = " • ";
/// The activity verb while Harness compacts the context, and its narrow form.
const COMPACTING: &str = "Compacting context…";
const COMPACTING_SHORT: &str = "Compacting…";
/// Cells of the shortest elapsed label kept beside the verb: a sub-minute
/// `format_duration` such as `59s`.
const ELAPSED_MIN_WIDTH: usize = 3;

/// Whether `verb` fits on the activity row without clipping the elapsed time.
/// The leading 1 is the row's indent (`Span::raw(" ")`); `cue` is an Escape
/// cue with its own separator, or 0; the separator plus
/// `ELAPSED_MIN_WIDTH` cells keep the sub-minute elapsed label in view.
fn verb_fits(verb: &str, cue: usize, width: usize) -> bool {
    1 + verb.width() + cue + ACTIVITY_DETAIL_SEPARATOR.width() + ELAPSED_MIN_WIDTH <= width
}

/// The elapsed label changes each second below an hour, every minute above
/// it, and once at the end of the exact-hour second (e.g. `1h` → `1h 00m`).
fn activity_clock_step_ms(elapsed: Duration) -> u64 {
    let seconds = elapsed.as_secs();
    if seconds < 3600 || seconds.is_multiple_of(3600) {
        1000
    } else {
        60_000
    }
}

/// The key that stops what runs. In the subagent list, Esc only returns to
/// the prompt.
fn stop_key(app: &App) -> &'static str {
    if app.agent_list.focused() {
        "Ctrl+C"
    } else {
        "Esc"
    }
}

/// Draws the status line and returns its animation hints. `None` leaves the
/// row available for the divider.
fn activity_line(app: &App, frame: &mut Frame, area: Rect, now: Instant) -> Option<ActivityFrames> {
    let t = theme::get();
    let area = area.rows().next_back().filter(|area| area.width > 0)?;
    if app.connection == Connection::Ready
        && let Some(view) = app.agent_view()
    {
        return Some(agent_activity(app, view, frame, area, now));
    }
    let elapsed = app
        .started
        .map(|at| now.saturating_duration_since(at))
        .unwrap_or_default();
    let elapsed_ms = elapsed.as_millis();
    let width = usize::from(area.width);
    let mut frames = ActivityFrames::default();
    let mut schedule = |step_ms| {
        if let Some(next) = app
            .started
            .and_then(|started| phase_step(started, now, step_ms).1)
        {
            frames.at(next);
        }
    };
    let detail_start = |spans: &[Span<'_>]| {
        spans.iter().map(Span::width).sum::<usize>() + ACTIVITY_DETAIL_SEPARATOR.width()
    };
    let away = activity_nav(app).filter(|_| !app.selection.dragging());
    let detail = |spans: &mut Vec<Span<'static>>, part: String| {
        if away.as_ref() == Some(&part) {
            let cue = Rect {
                x: area.x + detail_start(spans).min(width) as u16,
                width: part.width() as u16,
                ..area
            };
            crate::mouse::target(
                cue.intersection(area),
                crate::mouse::Target::Open(Chip::Latest),
            );
        }
        spans.push(Span::styled(ACTIVITY_DETAIL_SEPARATOR, t.chrome()));
        spans.push(Span::styled(part, t.muted()));
    };
    let mut spans = vec![Span::raw(" ")];
    // The divider would have owned this row. Carry its Escape cue in every
    // status that takes the row instead.
    let mut nav = activity_nav(app);
    match app.connection {
        Connection::Lost => {
            spans.push(Span::styled("✕ ", t.fg(t.bad).add_modifier(Modifier::BOLD)));
            spans.push(Span::styled("Harness disconnected", t.fg(t.bad)));
            detail(&mut spans, "ctrl+d to quit".into());
        }
        Connection::Unattached => {
            spans.push(Span::styled(
                "✕ No session attached · /new or /resume",
                t.fg(t.bad),
            ));
        }
        Connection::Connecting | Connection::Resuming => {
            let phase = elapsed_ms / u128::from(CONNECTION_FRAME_MS);
            let index = (phase % CONNECTION_SPINNER.len() as u128) as usize;
            if width > 1 {
                schedule(CONNECTION_FRAME_MS);
            }
            spans.push(Span::styled(
                CONNECTION_SPINNER[index],
                t.accent().add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(" "));
            let label = if app.connection == Connection::Resuming {
                "Reopening session"
            } else {
                "Connecting to Harness"
            };
            if width > 3
                && let Some(step_ms) = t.shimmer_step_ms()
            {
                schedule(step_ms);
            }
            spans.extend(t.shimmer(label, elapsed_ms));
            if detail_start(&spans) < width {
                schedule(activity_clock_step_ms(elapsed));
            }
            detail(&mut spans, format_duration(elapsed_ms as u64));
        }
        Connection::Ready if app.cwd_pending => {
            spans.push(Span::styled("Changing working directory…", t.accent()));
        }
        Connection::Ready if let Some((full, short)) = app.awaiting_response() => {
            // A pending decision is not work in progress: no shimmer, timer
            // or interrupt hint, so the wait reads as static.
            let room = usize::from(area.width).saturating_sub(1);
            // Leave room for the cue, so a selection's Escape hint survives.
            let cue = nav.as_ref().map_or(0, |hint| " • ".width() + hint.width());
            spans.push(Span::styled(
                if full.width() + cue <= room {
                    full
                } else {
                    short
                },
                t.accent().add_modifier(Modifier::BOLD),
            ));
        }
        Connection::Ready if app.busy() || app.compacting.is_some() || app.shell_running() => {
            let working = app.working_verb();
            // The status row carries no status dot: live dots belong to
            // the transcript's runs only.
            // Keep room for the elapsed time and any Escape cue.
            let cue = nav
                .as_ref()
                .map_or(0, |hint| ACTIVITY_DETAIL_SEPARATOR.width() + hint.width());
            let verb = match working {
                _ if app.compacting.is_some() => {
                    if verb_fits(COMPACTING, cue, width) {
                        COMPACTING.into()
                    } else {
                        COMPACTING_SHORT.into()
                    }
                }
                _ if app.stopping => "Stopping…".into(),
                _ if app.shell_stopping() && !app.busy() => "Stopping…".into(),
                _ if app.shell_running() && !app.busy() => "Running".into(),
                _ if app.plugin_command_stopping() && !app.running => "Stopping…".into(),
                _ if app.plugin_command_running() && !app.running => "Running".into(),
                // Preparing a call reads as `Working` here: the transcript
                // names the call and its size, so the status row does not.
                _ => working.map_or("Working", Verb::label).to_owned(),
            };
            if width > 1
                && let Some(step_ms) = t.shimmer_step_ms()
            {
                schedule(step_ms);
            }
            spans.extend(t.shimmer(&verb, elapsed_ms));
            // Put the way out first so a narrow status row clips elapsed time,
            // never the cue to leave history or selection.
            let has_nav = nav.is_some();
            if let Some(hint) = nav.take() {
                detail(&mut spans, hint);
            }
            if detail_start(&spans) < width {
                schedule(activity_clock_step_ms(elapsed));
            }
            detail(&mut spans, format_duration(elapsed_ms as u64));
            if !has_nav && app.running && app.bridge && !app.stopping {
                detail(&mut spans, format!("{} interrupt", stop_key(app)));
            } else if !has_nav
                && (app.shell_running() && !app.shell_stopping()
                    || app.plugin_command_running() && !app.plugin_command_stopping())
            {
                detail(&mut spans, format!("{} stop", stop_key(app)));
            } else if !has_nav && app.cancellable_compaction().is_some() {
                detail(&mut spans, "Esc cancel".into());
            }
        }
        Connection::Ready => return None,
    }
    if let Some(hint) = nav {
        detail(&mut spans, hint);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    Some(frames)
}

/// The status line with a subagent on screen: what it is doing, and the way
/// back. The main agent keeps its row in the list below.
fn agent_activity(
    app: &App,
    view: &AgentView,
    frame: &mut Frame,
    area: Rect,
    now: Instant,
) -> ActivityFrames {
    let t = theme::get();
    let mut frames = ActivityFrames::default();
    let mut spans = vec![Span::raw(" ")];
    let mut parts = Vec::new();
    match view.status() {
        Status::Reading => spans.push(Span::styled("Reading the conversation…", t.muted())),
        Status::Failed(reason) => spans.push(Span::styled(
            format!(
                "Could not show the conversation: {}",
                display::single_line(reason)
            ),
            t.fg(t.bad),
        )),
        Status::Idle => spans.push(Span::styled("Finished", t.subdued())),
        Status::Running => {
            let run = app.work.run_of(&view.target().child_id);
            let doing = run
                .and_then(|run| run.activity.as_ref())
                .map_or("Working".into(), |activity| activity.line());
            let animated = now.saturating_duration_since(view.since).as_millis();
            if let Some(step) = t.shimmer_step_ms() {
                frames.next = phase_step(view.since, now, step).1;
            }
            // The way back stays in view beside a long title.
            let room = usize::from(area.width).saturating_sub(24);
            spans.extend(t.shimmer(&truncate(&doing, room.max(8)), animated));
            if let Some(run) = run {
                let elapsed = app.work.ms_at(now).saturating_sub(run.started_at_ms);
                parts.push(format_duration(elapsed));
                let step = activity_clock_step_ms(Duration::from_millis(elapsed));
                if let Some(next) = now.checked_add(Duration::from_millis(step - elapsed % step)) {
                    frames.at(next);
                }
            }
        }
    }
    let back = activity_nav(app);
    let latest = back.is_some() && !app.selection.dragging();
    parts.insert(0, back.unwrap_or_else(|| "Esc main agent".into()));
    for (index, part) in parts.into_iter().enumerate() {
        spans.push(Span::styled(ACTIVITY_DETAIL_SEPARATOR, t.chrome()));
        if index == 0 && latest {
            let used = spans.iter().map(Span::width).sum::<usize>();
            let cue = Rect {
                x: area.x + used.min(usize::from(area.width)) as u16,
                width: part.width() as u16,
                ..area
            };
            crate::mouse::target(
                cue.intersection(area),
                crate::mouse::Target::Open(Chip::Latest),
            );
        }
        spans.push(Span::styled(part, t.muted()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    frames
}

fn voice_row(app: &App, frame: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }
    let t = theme::get();
    let width = usize::from(area.width);
    let error = app.voice_error.as_deref().map(display::single_line);
    let partial = display::single_line(&app.voice_partial);
    let mut spans = vec![Span::raw(" ")];
    if let Some(err) = error.as_deref() {
        spans.push(Span::styled("! ", t.fg(t.bad)));
        spans.push(Span::styled(
            truncate(err, width.saturating_sub(3)),
            t.fg(t.bad),
        ));
    } else if app.voice_state == crate::voice::State::Recording {
        spans.push(Span::styled("● ", t.accent()));
        spans.push(Span::styled("Listening", t.subdued()));
        let reserved = if partial.is_empty() {
            0
        } else {
            3 + partial.width().min(VOICE_DETAIL_KEEP)
        };
        let prefix = spans.iter().map(|span| span.content.width()).sum::<usize>();
        let cells = voice_meter_width(width.saturating_sub(prefix + reserved + 1));
        if cells > 0 {
            spans.push(Span::raw(" "));
            let filled = (app.voice_level.clamp(0.0, 1.0) * cells as f32).round() as usize;
            let filled = filled.min(cells);
            spans.push(Span::styled("━".repeat(filled), t.accent()));
            spans.push(Span::styled("─".repeat(cells - filled), t.chrome()));
        }
        voice_detail(&mut spans, width, &partial, t.subdued());
    } else if app.voice_state == crate::voice::State::Finalizing {
        spans.push(Span::styled("◌ ", t.accent()));
        spans.push(Span::styled("Finalizing", t.subdued()));
        voice_detail(&mut spans, width, &partial, t.subdued());
    } else {
        spans.push(Span::styled("● ", t.fg(t.good)));
        spans.push(Span::styled("Voice ready", t.subdued()));
        let hint = if app.voice_mode == crate::voice::Mode::Tap {
            "tap Space to toggle"
        } else {
            "hold Space to talk"
        };
        voice_detail(&mut spans, width, hint, t.muted());
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Full meter when it fits, then a shortened one; hide it when the row is
/// too narrow to show enough segments to read.
fn voice_meter_width(available: usize) -> usize {
    let width = available.min(VOICE_METER_SEGMENTS);
    if width >= VOICE_METER_MIN { width } else { 0 }
}

/// Append ` · text`, truncating only the text to the space that remains.
fn voice_detail(
    spans: &mut Vec<Span<'static>>,
    width: usize,
    text: &str,
    style: ratatui::style::Style,
) {
    if text.is_empty() {
        return;
    }
    let used = spans.iter().map(|span| span.content.width()).sum::<usize>();
    if width <= used + 3 {
        return;
    }
    spans.push(Span::styled(" · ", theme::get().chrome()));
    spans.push(Span::styled(truncate(text, width - used - 3), style));
}

fn staged_row(app: &App, frame: &mut Frame, area: Rect) {
    if app.staged.is_empty() || area.height == 0 {
        return;
    }
    let t = theme::get();
    let width = usize::from(area.width);
    let summary = |remaining: usize, shown: bool| {
        if shown {
            format!("+{remaining} more")
        } else {
            format!("{remaining} staged")
        }
    };
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (index, image) in app.staged.iter().enumerate() {
        let chip = format!(
            " {} {} {} ",
            if image.is_file() { "▤" } else { "▣" },
            truncate(&display::single_line(&image.name), 24),
            crate::attachments::size(image.bytes)
        );
        let remaining = app.staged.len() - index - 1;
        let reserve = if remaining > 0 {
            1 + summary(remaining, true).width()
        } else {
            0
        };
        if used + chip.width() + reserve > width {
            let hidden = summary(remaining + 1, index > 0);
            if used + hidden.width() <= width {
                used += hidden.width();
                spans.push(Span::styled(hidden, t.subdued()));
            }
            break;
        }
        used += chip.width();
        spans.push(Span::styled(chip, t.band().fg(t.accent)));
        if remaining > 0 {
            used += 1;
            spans.push(Span::raw(" "));
        }
    }
    for hint in ["  ⌫ removes", " • /detach clears"] {
        if used + hint.width() > width {
            break;
        }
        used += hint.width();
        spans.push(Span::styled(hint, t.muted()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Pending steering rows follow the live tail only: reading history or
/// holding a selection hides them rather than changing the transcript page
/// under the reader.
fn pending_steers_visible(app: &App) -> bool {
    !app.steers.is_empty()
        && !app.viewport.away_from_tail()
        && !app.selection.active()
        && pending_steer_count(app) > 0
}

fn pending_steer_count(app: &App) -> usize {
    app.steers.pending_rows(!app.viewport.away_from_tail())
}

/// Draws pending steering rows between the transcript and the activity row.
/// Each entry is one line; long text is truncated and excess entries collapse
/// into a muted count while preserving order. Text labels carry the state in
/// Plain, without color, blink or animation.
fn pending_steers(app: &App, frame: &mut Frame, area: Rect) {
    if area.height == 0 || area.width == 0 || app.steers.is_empty() || !pending_steers_visible(app)
    {
        return;
    }
    let t = theme::get();
    let width = usize::from(area.width);
    let cap = usize::from(area.height);
    let total = app.steers.len();
    let mut entries = total.min(cap);
    let over = total > cap;
    if over && cap > 1 {
        entries -= 1;
    }
    let hidden = total.saturating_sub(entries);
    let mut lines = Vec::with_capacity(cap);
    for entry in app.steers.iter().take(entries) {
        let state = match entry.state {
            PendingSteerState::Submitting => "submitting",
            PendingSteerState::Pending => "pending",
            PendingSteerState::Claimed => "claimed",
        };
        let full = format!("  ↳ steer · {state}  ");
        let compact = format!(" ↳ {state}  ");
        let prefix = if full.width() + PENDING_STEER_MIN_TEXT <= width {
            full
        } else if compact.width() + PENDING_STEER_MIN_TEXT <= width {
            compact
        } else {
            truncate(&full, width)
        };
        let prefix_width = prefix.width();
        let body = safe_text(&entry.text).replace('\n', "; ");
        let text = truncate(&body, width.saturating_sub(prefix_width));
        lines.push(Line::from(vec![
            Span::styled(prefix, t.muted()),
            Span::styled(text, t.subdued()),
        ]));
    }
    if over && cap > 1 {
        lines.push(Line::styled(
            format!("  +{hidden} more steering"),
            t.muted(),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn queue_rows(app: &App, frame: &mut Frame, area: Rect) {
    let t = theme::get();
    let width = usize::from(area.width).saturating_sub(12);
    let total = app.waiting().count();
    let mut lines: Vec<_> = app
        .waiting()
        .take(QUEUE_ROWS)
        .map(|prompt| {
            Line::from(vec![
                Span::styled("  ⏵ ", t.accent()),
                Span::styled("queued  ", t.muted()),
                Span::styled(
                    truncate(&safe_text(prompt).replace('\n', "; "), width),
                    t.subdued(),
                ),
            ])
        })
        .collect();
    if total > QUEUE_ROWS {
        lines.pop();
        lines.push(Line::styled(
            format!("    +{} more queued", total - QUEUE_ROWS + 1),
            t.muted(),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

#[derive(Clone, Copy)]
enum PromptState {
    Connecting,
    Resuming,
    Unattached,
    Disconnected,
    Sending,
    SwitchingModel,
    UnconfirmedModel,
    Idle,
    Queue,
    Steer,
    /// A subagent is on screen: Enter sends it a message.
    Agent,
}

impl From<&App> for PromptState {
    fn from(app: &App) -> Self {
        match app.connection {
            Connection::Connecting => Self::Connecting,
            Connection::Resuming => Self::Resuming,
            Connection::Unattached => Self::Unattached,
            Connection::Lost => Self::Disconnected,
            Connection::Ready if app.viewing() => Self::Agent,
            Connection::Ready if app.model_change == ModelChange::Pending && !app.effort_change => {
                Self::SwitchingModel
            }
            Connection::Ready if app.model_change == ModelChange::Unconfirmed => {
                Self::UnconfirmedModel
            }
            Connection::Ready if app.admitting => Self::Sending,
            Connection::Ready if app.steering() => Self::Steer,
            Connection::Ready if app.running || app.holds_prompts() => Self::Queue,
            Connection::Ready => Self::Idle,
        }
    }
}

impl PromptState {
    fn placeholder(self, staged: bool) -> (&'static str, &'static str) {
        match self {
            Self::Connecting => ("Waiting for Harness…", ""),
            Self::Resuming => ("Reopening session…", ""),
            Self::Unattached => ("/new or /resume", ""),
            Self::Disconnected => ("Harness is not running", ""),
            Self::Sending => ("Sending…", ""),
            Self::SwitchingModel => ("Switching model…", ""),
            Self::UnconfirmedModel => ("Use /model to confirm the route", ""),
            Self::Idle if staged => ("Enter to send", " · / menu"),
            Self::Idle => ("Type a message", " · / menu"),
            // The footer says whether Enter queues or steers; the empty
            // prompt stays neutral, leaving room for the queued-edit hint.
            Self::Queue | Self::Steer | Self::Agent => ("Type a message", ""),
        }
    }

    fn enter_action(self) -> Option<&'static str> {
        match self {
            Self::Idle | Self::Agent => Some("send"),
            Self::Queue => Some("queue"),
            Self::Steer => Some("steer"),
            Self::Connecting
            | Self::Resuming
            | Self::Unattached
            | Self::Disconnected
            | Self::Sending
            | Self::SwitchingModel
            | Self::UnconfirmedModel => None,
        }
    }
}

/// The find bar above the composer: scope, query with caret, current/total,
/// no-hits and wrap cues. The draft composer stays visible but inactive.
fn find_bar(app: &App, frame: &mut Frame, area: Rect) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let Some(find) = &app.find else {
        return;
    };
    let t = theme::get();
    let width = usize::from(area.width);
    let query = find.query.text();
    let status_text = if query.is_empty() {
        "0/0".to_owned()
    } else if find.is_empty() {
        "no hits".to_owned()
    } else if let Some((current, total)) = find.position() {
        let mut status = format!("{current}/{total}");
        if find.wrapped {
            status.push_str(" · wrapped");
        }
        status
    } else {
        "0/0".to_owned()
    };
    let prefix = " ⌕ recent transcript: ";
    let full_hint = " · enter next · shift+enter prev · esc close";
    let compact_hint = " · esc close";
    let mut query_width = width.saturating_sub(prefix.width() + status_text.width() + 2);
    let mut hint = "";
    let min_query = if query.is_empty() { 14 } else { 8 };
    if !query.is_empty() && query_width >= 8 + full_hint.width() {
        hint = full_hint;
        query_width -= full_hint.width();
    } else if query_width >= min_query + compact_hint.width() {
        hint = compact_hint;
        query_width -= compact_hint.width();
    }
    let mut spans = vec![
        Span::styled(" ⌕ ", t.accent().add_modifier(Modifier::BOLD)),
        Span::styled("recent transcript", t.subdued()),
        Span::styled(": ", t.muted()),
    ];
    let prefix_width: usize = spans.iter().map(Span::width).sum();
    let query_width = query_width.min(width.saturating_sub(prefix_width));
    let mut cursor_column = None;
    if query_width > 0 {
        if query.is_empty() {
            let placeholder = truncate("type to search", query_width.max(1));
            let placeholder_width = placeholder.width();
            spans.push(Span::styled(placeholder, t.muted()));
            cursor_column = Some(prefix_width);
            // The caret starts at the query region, not after the placeholder.
            let _ = placeholder_width;
        } else {
            let (shown, column) = find.query.search_window(query_width);
            spans.push(Span::raw(shown.to_owned()));
            cursor_column = Some(prefix_width + column);
        }
    }
    let used: usize = spans.iter().map(Span::width).sum();
    let tail = format!("{status_text}{hint}");
    let status_style = if !query.is_empty() && find.is_empty() {
        t.fg(t.warn)
    } else {
        t.accent()
    };
    if used + tail.width() < width {
        let pad = width - used - tail.width();
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(status_text, status_style));
        if !hint.is_empty() {
            spans.push(Span::styled(hint, t.muted()));
        }
    } else if used < width {
        let room = width - used;
        if room >= status_text.width() {
            spans.push(Span::styled(status_text, status_style));
        } else {
            spans.push(Span::styled(truncate(&tail, room), t.muted()));
        }
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    if let Some(column) = cursor_column
        && app.modal.is_none()
        && app.interactions.is_empty()
    {
        let x = (area.x as usize + column).min(usize::from(area.right().saturating_sub(1)));
        frame.set_cursor_position((x as u16, area.y));
    }
}

/// What is special about the next prompt, for the composer's top left: the
/// subagent it goes to, or shell or plan mode. What Enter does stays in the
/// footer alone. `None` when there is nothing, or when the box is too narrow
/// to say so beside the model.
fn composer_label(app: &App, width: u16) -> Option<String> {
    const MODEL_ROOM: usize = 12;
    if let Some(view) = app.agent_view() {
        let room = usize::from(width).saturating_sub(4);
        let name = display::single_line(&view.target().name);
        // Too narrow for the whole way there, it says at least that there is one.
        let label = match app.agent_list.path() {
            [] => name,
            path => [path.join(" › "), format!("… › {name}")]
                .into_iter()
                .find(|label| label.width() <= room)
                .unwrap_or(name),
        };
        return (room > 0).then(|| truncate(&label, room));
    }
    let label = if app.shell_draft() {
        "Shell"
    } else {
        app.plan_mode.then_some("Plan")?
    };
    (label.width() + 3 + MODEL_ROOM + 4 <= usize::from(width)).then(|| label.to_owned())
}

fn composer_box(
    app: &mut App,
    frame: &mut Frame,
    area: Rect,
    layout: crate::composer::Layout,
    rows: usize,
    state: PromptState,
    no_suggestions: bool,
) -> Option<Target> {
    let t = theme::get();
    let ready = app.connection == Connection::Ready && app.modal.is_none();
    // Reading history: the composer recedes so the live tail reads as elsewhere.
    // High contrast avoids dim text by design.
    let recede = |style: ratatui::style::Style| {
        if app.viewport.showing_history() && t.id != "contrast" {
            style.add_modifier(Modifier::DIM)
        } else {
            style
        }
    };
    let shown = app.shown();
    let flashing = shown.flashing;
    let shown_effort = shown.effort.map(str::to_owned);
    // The composer has the keyboard: a bright border.
    let active =
        ready && app.find.is_none() && !app.agent_list.focused() && !app.viewport.showing_history();
    let label = composer_label(app, area.width);
    let shell = app.shell_draft();
    let route_title = match shown.effort {
        Some(effort) => format!("{} · {effort}", shown.model),
        None => shown.model.to_owned(),
    };
    // Half the box, or less where the Plan label needs the room.
    let label_width = label.as_ref().map_or(0, |text| text.width() + 3);
    let title = truncate(
        &display::single_line(&route_title),
        (usize::from(area.width) / 2).min(usize::from(area.width).saturating_sub(label_width + 4)),
    );
    // The right-aligned title's own cells: not the corner, the border or the
    // padding space on either side. A title the border clips is not offered.
    let drawn = title.width() as u16;
    let selectable = (area.height > 0 && drawn > 0 && drawn + 2 <= area.width.saturating_sub(2))
        .then(|| {
            let end = area.right() - 2;
            Target {
                kind: Chrome::Title,
                area: Rect { height: 1, ..area },
                runs: vec![std::ops::Range {
                    start: end - drawn,
                    end,
                }],
            }
        });
    // The effort stands apart from the model it applies to. A title cut
    // short of its effort is all model.
    let effort = shown_effort
        .as_ref()
        .map(|effort| display::single_line(&format!(" · {effort}")))
        .filter(|effort| title.ends_with(effort.as_str()))
        .map_or(0, |effort| effort.len());
    let (route, effort) = title.split_at(title.len() - effort);
    let (route_style, effort_style) = if flashing {
        let style = t.accent().add_modifier(Modifier::BOLD);
        (style, style)
    } else if active {
        (t.text(), t.accent())
    } else {
        (recede(t.muted()), recede(t.muted()))
    };
    if (!app.viewing() || app.work.summary.capabilities.select_model)
        && let Some(title) = &selectable
        && let Some(run) = title.runs.first()
    {
        let split = run.end - effort.width() as u16;
        for (from, to, chip) in [
            (run.start, split, Chip::Model),
            (split, run.end, Chip::Reasoning),
        ] {
            crate::mouse::target(
                Rect::new(from, area.y, to - from, 1),
                crate::mouse::Target::Open(chip),
            );
        }
    }
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(recede(if flashing {
            t.accent()
        } else if !active {
            t.chrome()
        } else if shell {
            // Red: Enter runs this on the user's machine.
            t.fg(t.bad)
        } else if app.viewing() {
            t.accent()
        } else if app.plan_mode {
            t.fg(t.warn)
        } else {
            t.focus_border()
        }));
    if !title.is_empty() {
        block = block.title_top(
            Line::from(vec![
                Span::raw(" "),
                Span::styled(route.to_owned(), route_style),
                Span::styled(effort.to_owned(), effort_style),
                Span::raw(" "),
            ])
            .right_aligned(),
        );
    }
    if let Some(label) = label {
        let style = if app.viewing() {
            t.accent()
        } else if shell {
            t.fg(t.bad)
        } else {
            t.fg(t.warn)
        };
        block = block.title_top(Line::styled(
            format!(" {label} "),
            recede(style.add_modifier(Modifier::BOLD)),
        ));
    }
    let inner = block.inner(area).inner(ratatui::layout::Margin::new(1, 0));
    frame.render_widget(block, area);
    let hint = if active { t.subdued() } else { t.muted() };
    let page = rows.min(usize::from(inner.height));
    let width = usize::from(inner.width.saturating_sub(2));
    let caret_top = (layout.cursor.0 + 1).saturating_sub(page);
    let total = layout.rows.len();
    let view = app.composer_selection.present(
        layout,
        app.draft.revision(),
        select::View {
            x: inner.x.saturating_add(2),
            y: inner.y,
            width,
            page: if app.draft.is_empty() || !no_suggestions || app.modal.is_some() || width == 0 {
                0
            } else {
                page
            },
            top: caret_top,
            total,
            committed: total,
        },
    );
    let start = view.top;
    let layout = app.composer_selection.layout();
    let selected = app.composer_selection.range();
    let prompt = Span::styled(
        "› ",
        if active {
            if shell { t.fg(t.bad) } else { t.accent() }.add_modifier(Modifier::BOLD)
        } else {
            recede(t.muted())
        },
    );
    let mut lines = Vec::new();
    if app.draft.is_empty() {
        let (primary, mut extra) = state.placeholder(!app.staged.is_empty());
        if extra.is_empty() && !app.viewing() && app.waiting().next().is_some() {
            extra = " · ↑ to edit queued";
        }
        let room = usize::from(inner.width.saturating_sub(2));
        let mut spans = vec![prompt];
        if primary.width() <= room {
            spans.push(Span::styled(primary, hint));
            if primary.width() + extra.width() <= room {
                spans.push(Span::styled(extra, hint));
            }
        }
        lines.push(Line::from(spans));
    } else {
        for (index, row) in layout.rows.iter().enumerate().skip(start).take(page) {
            let lead = if index == 0 {
                prompt.clone()
            } else {
                Span::raw("  ")
            };
            let line = if let Some(bytes) = selected
                .as_ref()
                .and_then(|r| layout.selected_row(index, r))
            {
                Line::from(vec![
                    lead,
                    Span::styled(&row[..bytes.start], t.text()),
                    Span::styled(&row[bytes.clone()], t.text().patch(t.selected())),
                    Span::styled(&row[bytes.end..], t.text()),
                ])
            } else {
                Line::from(vec![lead, Span::styled(row.as_str(), t.text())])
            };
            lines.push(line);
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
    if app.modal.is_none()
        && app.find.is_none()
        && !app.agent_list.focused()
        && inner.height > 0
        && (start == caret_top || (start..start + page).contains(&layout.cursor.0))
    {
        let (row, column) = layout.cursor;
        // The caret may sit one cell past the text, in the box's margin; it
        // never reaches the border, even on terminals too small for the box.
        let last_x = (area.x + area.width).saturating_sub(2).max(area.x);
        let x = (inner.x as usize + 2 + column).min(usize::from(last_x)) as u16;
        let y = (inner.y as usize + row.saturating_sub(start)).min(usize::from(inner.bottom() - 1))
            as u16;
        frame.set_cursor_position((x, y));
    }
    selectable
}

fn footer_line(
    app: &App,
    frame: &mut Frame,
    area: Rect,
    completing: bool,
    state: PromptState,
    selectable: &mut [std::ops::Range<u16>; 2],
) -> bool {
    let t = theme::get();
    let width = usize::from(area.width);
    if area.height == 0 || width == 0 {
        return false;
    }
    let mut left = Vec::new();
    // dshline's status dot first, then the toast or the key hints.
    match state {
        PromptState::Disconnected => {
            left.push(Span::styled("✕ ", t.fg(t.bad)));
            left.push(Span::styled("disconnected", t.subdued()));
        }
        PromptState::Connecting => {
            left.push(Span::styled("○ ", t.fg(t.warn)));
            left.push(Span::styled("connecting", t.subdued()));
        }
        PromptState::Resuming => left.push(Span::styled("reopening…", t.subdued())),
        PromptState::Unattached => left.push(Span::styled("no session", t.subdued())),
        PromptState::Sending => left.push(Span::styled("sending…", t.accent())),
        PromptState::SwitchingModel => left.push(Span::styled("switching model…", t.accent())),
        PromptState::UnconfirmedModel => {
            left.push(Span::styled("model not confirmed", t.fg(t.warn)))
        }
        // The activity row is the only running-turn indicator.
        PromptState::Queue | PromptState::Steer | PromptState::Agent => {}
        PromptState::Idle => {
            left.push(Span::styled("● ", t.fg(t.good)));
            left.push(Span::styled("ready", t.subdued()));
        }
    }
    // The composer names plan mode; the footer does only where that box is
    // too narrow for its label.
    if app.plan_mode
        && !app.viewing()
        && !app.shell_draft()
        && composer_label(app, area.width).is_none()
    {
        if !left.is_empty() {
            left.push(Span::styled(" • ", t.chrome()));
        }
        left.push(Span::styled("Plan", t.fg(t.warn)));
    }
    // Authoritative counts, not a row model: the footer costs no extra read
    // and is updated by the same bridge watch that feeds `/work`. Any live
    // roster entry (an open workflow, a loose subagent epoch, even one idle
    // between tasks, a running/stopping job, or a schedule) is active Work: the `◆`
    // marker takes the separator's place in the accent and the counts turn
    // bold, so the segment stands out without a color too. Zero counts, a
    // session change and a disconnect reset the summary, so no highlight
    // can outlive its roster.
    let work_style = t.accent().add_modifier(Modifier::BOLD);
    let mut compact_work = None;
    // What the list below shows is named once, by the hint that enters it.
    let mut counts = app.work.summary.counts;
    let mut listed = None;
    if app.agent_list.visible() {
        let unlisted = WorkCounts {
            subagents: 0,
            workflows: 0,
            ..counts
        };
        listed = WorkCounts {
            jobs: 0,
            schedules: 0,
            ..std::mem::replace(&mut counts, unlisted)
        }
        .label();
    }
    if let Some(label) = counts.label() {
        let marker = if left.is_empty() { "◆ " } else { " ◆ " };
        let shown = 2
            + left.iter().map(|span| span.content.width()).sum::<usize>()
            + marker.width()
            + label.width();
        if width >= 56 && shown <= width {
            left.push(Span::styled(marker, t.accent()));
            left.push(Span::styled(label, work_style));
            if width >= 78 && shown + " · /work".width() <= width {
                left.push(Span::styled(" · /work", t.subdued()));
            }
        } else {
            // Placed after the right side is fitted, so it can never
            // displace connection state, context, permission, cwd or tokens.
            let total = counts.total();
            compact_work = Some((left.len(), marker, total.to_string()));
        }
    }
    let separator = if left.is_empty() { "" } else { " • " };
    let prefix = 2 + left.iter().map(|span| span.content.width()).sum::<usize>();
    let shown = app.shown();
    let usage = shown.usage;
    let output_shown = if app.viewing() {
        usage.1
    } else {
        app.output_tokens_shown()
    };
    let tokens = if usage == (0, 0) {
        String::new()
    } else {
        format!(
            "↑{} ↓{}",
            compact(usage.0),
            footer_output(output_shown, usage.1)
        )
    };
    let auth = app
        .sign_in_status()
        .filter(|_| app.modal.is_none() && !app.viewport.showing_history() && !completing);
    // Where the key hints start; a toast or sign-in status leaves none.
    let mut hints = usize::MAX;
    // Toast and sign-in text is one footer line: a line break reads as a
    // space rather than a replacement mark.
    match (&app.toast, auth) {
        (None, Some(status)) => {
            let room = width.saturating_sub(prefix + separator.width());
            if room > 0 {
                left.push(Span::styled(separator, t.chrome()));
                left.push(Span::styled(
                    truncate(&display::review_flat(status), room),
                    t.accent(),
                ));
            }
        }
        (Some((text, tone, _)), _) => {
            let style = match tone {
                Tone::Info => t.accent(),
                Tone::Warning => t.fg(t.warn),
                Tone::Error => t.fg(t.bad),
            };
            let room = width.saturating_sub(prefix + separator.width());
            if room > 0 {
                left.push(Span::styled(separator, t.chrome()));
                left.push(Span::styled(
                    truncate(&display::review_flat(text), room),
                    style,
                ));
            }
        }
        (None, None) => {
            hints = left.len();
            let enter = if completing && app.shell_draft() {
                Some("insert")
            } else if completing || app.shell_draft() {
                Some("run")
            } else {
                state.enter_action()
            };
            let mut used = prefix;
            let mut gap = separator;
            let focused = app.agent_list.focused() && !completing;
            let stop = app.agent_list.selected_stop();
            let stop = stop.and_then(|(.., stop)| stop.as_ref().ok());
            let stop = stop.map(|stop| match stop {
                Stop::Dismiss => "remove",
                _ => "stop",
            });
            let back = if app.viewing() {
                "main agent"
            } else {
                "prompt"
            };
            let listed = listed.as_deref().filter(|_| !focused && !completing);
            for (key, action) in [
                ("↑↓", focused.then_some("select")),
                ("Enter", if focused { Some("open") } else { enter }),
                ("x", stop.filter(|_| focused)),
                ("Esc", focused.then_some(back)),
                ("↓", listed),
                ("?", (!focused).then_some("shortcuts")),
                (
                    "Ctrl+P",
                    (!focused && !app.draft.collapsed_pastes().is_empty()).then_some("edit paste"),
                ),
            ] {
                let Some(action) = action else { continue };
                let length = gap.width() + key.width() + action.width() + 1;
                if used + length > width {
                    continue;
                }
                left.push(Span::styled(gap, t.chrome()));
                left.push(Span::styled(key, t.subdued()));
                left.push(Span::styled(format!(" {action}"), t.muted()));
                used += length;
                gap = "  ";
            }
        }
    }
    let used: usize = 2 + left.iter().map(|span| span.content.width()).sum::<usize>();
    let meters = app.context_footer_forms(width);
    let cache = app.cache_footer().unwrap_or_default();
    // The bool marks the cumulative output counter, whose visibility decides
    // whether the catch-up may request another frame.
    let mut parts: Vec<(String, ratatui::style::Style, bool)> = vec![
        (display::single_line(shown.permission), t.muted(), false),
        (display::single_line(shown.cwd), t.muted(), false),
        (cache, t.subdued(), false),
        (tokens, t.subdued(), true),
    ];
    parts.retain(|(text, _, _)| !text.is_empty());
    // What a click on each part opens, by position; the meter comes last.
    let mut chips: Vec<Option<Chip>> = Vec::new();
    for (text, chip) in [
        (shown.permission, Some(Chip::Permissions)),
        (shown.cwd, None),
    ] {
        if !display::single_line(text).is_empty() {
            chips.push(chip);
        }
    }
    chips.extend(app.cache_footer().map(|_| Some(Chip::Cache)));
    chips.resize(parts.len(), Some(Chip::Usage));
    let widths: Vec<usize> = parts.iter().map(|(text, _, _)| text.width()).collect();
    let meter_widths: Vec<usize> = meters.iter().map(|meter| meter.width()).collect();
    let fitted = width
        .checked_sub(used + 4)
        .map(|room| fit_right(&widths, &meter_widths, room));
    let mut right = Vec::new();
    // Clickable spans: index, on the right side or not, and what they open.
    let mut placed: Vec<(usize, bool, Chip)> = Vec::new();
    let mut token_visible = false;
    if let Some((mut keep, meter)) = fitted {
        if let Some(index) = meter {
            parts.push((meters[index].clone(), t.accent(), false));
            chips.push(Some(Chip::Context));
            keep.push(true);
        }
        for (((text, style, token), _), chip) in parts
            .iter()
            .zip(&keep)
            .zip(&chips)
            .filter(|((_, kept), _)| **kept)
        {
            if !right.is_empty() {
                right.push(Span::styled(" • ", t.chrome()));
            }
            if let Some(chip) = chip {
                placed.push((right.len(), true, *chip));
            }
            right.push(Span::styled(text.clone(), *style));
            token_visible |= *token;
        }
    }
    let right_width: usize = right.iter().map(|span| span.content.width()).sum();
    // Below the full-count widths, live Work keeps a compact `◆ N`. It
    // outranks the static key hints, dropping them from the end, but only
    // takes columns the fitted right side leaves free; a toast or sign-in
    // status keeps the row until it clears.
    let mut used = used;
    if let Some((at, marker, total)) = compact_work {
        // Leading the row, it needs its own separator before what follows.
        let tail = if at == 0 { " • " } else { "" };
        let need = marker.width() + total.width() + tail.width();
        let reserve = if right.is_empty() { 0 } else { right_width + 4 };
        let mut keep_hints = left.len();
        let mut free = width.saturating_sub(used + reserve);
        while free < need && keep_hints >= hints.saturating_add(3) {
            keep_hints -= 3;
            free += left[keep_hints..keep_hints + 3]
                .iter()
                .map(|span| span.content.width())
                .sum::<usize>();
        }
        if free >= need {
            left.truncate(keep_hints);
            if at == 0 && !left.is_empty() {
                left.insert(at, Span::styled(tail, t.chrome()));
            }
            left.insert(at, Span::styled(marker, t.accent()));
            left.insert(at + 1, Span::styled(total, work_style));
            used = 2 + left.iter().map(|span| span.content.width()).sum::<usize>();
        }
    }
    placed.extend(left.iter().enumerate().filter_map(|(index, span)| {
        let chip = match &*span.content {
            _ if span.style == work_style => Chip::Work,
            " shortcuts" => Chip::Shortcuts,
            text if listed
                .as_deref()
                .is_some_and(|label| text.trim_start() == label) =>
            {
                Chip::Work
            }
            _ => return None,
        };
        Some((index, false, chip))
    }));
    for (index, on_right, chip) in placed {
        let (spans, start) = if on_right {
            (&right, width.saturating_sub(right_width + 2).max(used))
        } else {
            (&left, 2)
        };
        let x = start + spans[..index].iter().map(Span::width).sum::<usize>();
        let end = (x + spans[index].width()).min(width);
        crate::mouse::target(
            Rect::new(
                area.x + x.min(end) as u16,
                area.y,
                (end - x.min(end)) as u16,
                1,
            ),
            crate::mouse::Target::Open(chip),
        );
    }
    let mut spans = vec![Span::raw("  ")];
    spans.extend(left);
    spans.push(Span::raw(
        " ".repeat(width.saturating_sub(used + right_width + 2)),
    ));
    spans.extend(right);
    // Selectable text: both clusters, not the padding or the fill.
    let right_start = width.saturating_sub(right_width + 2).max(used);
    *selectable = [2..used, right_start..right_start + right_width]
        .map(|run| area.x + run.start.min(width) as u16..area.x + run.end.min(width) as u16);
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    token_visible
        && app.token_animating()
        && footer_output(output_shown, usage.1) != footer_output(usage.1, usage.1)
}

/// Fits the footer's right side into `room` cells. Parts drop in order
/// (permission, cwd, cache rate when shown, then tokens) and context goes
/// last; before each drop the context forms are tried widest first, so a
/// shorter meter replaces a wider one rather than costing a neighbour.
/// Returns which parts stay and which context form shows, if any.
fn fit_right(parts: &[usize], forms: &[usize], room: usize) -> (Vec<bool>, Option<usize>) {
    let length = |keep: &[bool], form: Option<usize>| {
        let shown: Vec<usize> = parts
            .iter()
            .zip(keep)
            .filter(|(_, kept)| **kept)
            .map(|(width, _)| *width)
            .chain(form.map(|form| forms[form]))
            .collect();
        shown.iter().sum::<usize>() + shown.len().saturating_sub(1) * 3
    };
    let candidates: Vec<Option<usize>> = if forms.is_empty() {
        vec![None]
    } else {
        (0..forms.len()).map(Some).collect()
    };
    let mut keep = vec![true; parts.len()];
    for dropped in 0..=parts.len() {
        if dropped > 0 {
            keep[dropped - 1] = false;
        }
        if let Some(form) = candidates.iter().find(|form| length(&keep, **form) <= room) {
            return (keep, *form);
        }
    }
    (keep, None)
}

/// What Enter does in this menu; one menu never mixes files and commands.
fn popup_action(suggestions: &[Suggestion]) -> &'static str {
    match suggestions.first() {
        Some(Suggestion {
            accept: Accept::File(_),
            ..
        }) => "insert",
        _ => "run",
    }
}

/// Selection and scrolled-window start shared by both completion menus.
fn popup_window(app: &App, suggestions: &[Suggestion], rows: usize) -> (usize, usize) {
    let selected = app.popup.min(suggestions.len() - 1);
    (selected, (selected + 1).saturating_sub(rows))
}

/// Widest command name and the name-column width for a slash menu.
fn popup_name_columns(suggestions: &[Suggestion], width: usize) -> (usize, usize) {
    let names = suggestions
        .iter()
        .map(|row| row.label.width())
        .max()
        .unwrap_or(0);
    (names, names.min(width.saturating_sub(2)).max(1))
}

#[derive(Clone, Copy)]
struct PopupRowLayout {
    width: usize,
    name_width: usize,
    description_width: usize,
}

/// One slash-menu row. The compact menu appends its counter/close hint after
/// the description; the framed menu has none.
fn popup_row(
    name: &str,
    description: &str,
    layout: PopupRowLayout,
    suffix: Option<&str>,
    selected: bool,
    t: &theme::Theme,
) -> Line<'static> {
    let name = truncate(name, layout.name_width);
    let description = truncate(description, layout.description_width);
    let padded = format!(
        "{name}{}",
        " ".repeat(layout.name_width.saturating_sub(name.width()))
    );
    if selected {
        let used = 2 + layout.name_width + 2 + description.width();
        let suffix_width = suffix.map_or(0, |suffix| suffix.width());
        let mut spans = vec![
            Span::styled("▌ ", t.selection_marker()),
            Span::styled(padded, t.selection_primary()),
            Span::styled("  ", t.selection_fill()),
            Span::styled(description, t.selection_secondary()),
        ];
        if let Some(suffix) = suffix {
            spans.push(Span::styled(suffix.to_owned(), t.selection_secondary()));
        }
        spans.push(Span::styled(
            " ".repeat(layout.width.saturating_sub(used + suffix_width)),
            t.selection_fill(),
        ));
        Line::from(spans)
    } else {
        Line::from(vec![
            Span::raw("  "),
            Span::styled(padded, t.text()),
            Span::styled("  ", t.muted()),
            Span::styled(description, t.muted()),
        ])
    }
}

fn popup(app: &App, frame: &mut Frame, area: Rect, suggestions: &[Suggestion]) {
    let t = theme::get();
    let rows = usize::from(area.height.saturating_sub(2)).min(POPUP_ROWS);
    let (selected, start) = popup_window(app, suggestions, rows);
    let counter =
        (suggestions.len() > rows).then(|| format!("{}/{}", selected + 1, suggestions.len()));
    let inner = crate::dialog::frame(
        frame,
        area,
        if popup_action(suggestions) == "insert" {
            "Files"
        } else {
            "Commands"
        },
        counter.as_deref(),
        &format!("enter {} · esc close", popup_action(suggestions)),
    );
    let width = usize::from(inner.width);
    let (_, name_width) = popup_name_columns(suggestions, width);
    let layout = PopupRowLayout {
        width,
        name_width,
        description_width: width.saturating_sub(name_width + 4),
    };
    let lines: Vec<_> = suggestions
        .iter()
        .enumerate()
        .skip(start)
        .take(rows)
        .map(|(index, row)| {
            popup_target(inner, index - start, index, row);
            popup_row(&row.label, &row.detail, layout, None, index == selected, t)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn popup_target(area: Rect, line: usize, index: usize, row: &Suggestion) {
    let area = Rect {
        y: area.y + line as u16,
        height: 1,
        ..area
    };
    crate::mouse::row(area, index, &row.label);
}

/// The no-frame slash menu used when the terminal is too short or narrow for
/// the framed list. It always shows the selected suggestion, so navigation
/// cannot move through choices the user cannot see.
fn compact_popup(app: &App, frame: &mut Frame, area: Rect, suggestions: &[Suggestion]) {
    let t = theme::get();
    let width = usize::from(area.width);
    if width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(Clear, area);
    let rows = usize::from(area.height);
    let list_rows = if rows > 1 { rows - 1 } else { 1 };
    let (selected, start) = popup_window(app, suggestions, list_rows);
    let (names, name_width) = popup_name_columns(suggestions, width);
    // The name column comes first: descriptions, counters and the close hint
    // only get room that is left after full command names.
    let suffix = if rows == 1 && name_width >= names {
        let room = width.saturating_sub(2 + name_width + 2);
        let full = format!(" · {}/{} · esc close", selected + 1, suggestions.len());
        if full.width() <= room {
            full
        } else if " · esc close".width() <= room {
            " · esc close".to_owned()
        } else if " · esc".width() <= room {
            " · esc".to_owned()
        } else if " esc".width() <= room {
            " esc".to_owned()
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let layout = PopupRowLayout {
        width,
        name_width,
        description_width: width.saturating_sub(name_width + 4 + suffix.width()),
    };
    let mut lines = Vec::new();
    crate::mouse::surface(area);
    for (index, row) in suggestions.iter().enumerate().skip(start).take(list_rows) {
        popup_target(area, index - start, index, row);
        lines.push(popup_row(
            &row.label,
            &row.detail,
            layout,
            Some(&suffix),
            index == selected,
            t,
        ));
    }
    if rows > 1 {
        let hint = format!(
            "{}/{} · enter {} · esc close",
            selected + 1,
            suggestions.len(),
            popup_action(suggestions)
        );
        lines.push(crate::dialog::hint_line(&hint, width));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// Columns of the inline shortcut grid at the available content `width`.
fn shortcut_columns(width: u16) -> usize {
    if width >= 110 {
        3
    } else if width >= 70 {
        2
    } else {
        1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShortcutLayout {
    columns: usize,
    rows: usize,
    cell: usize,
    extra: usize,
}

impl ShortcutLayout {
    fn cell_width(self, column: usize) -> usize {
        self.cell + usize::from(column + 1 == self.columns) * self.extra
    }
}

/// The sheet's rows and columns both depend on the padded width inside the
/// frame, not the outer overlay width.
fn shortcut_layout(content_width: u16) -> ShortcutLayout {
    let columns = shortcut_columns(content_width);
    let width = usize::from(content_width);
    ShortcutLayout {
        columns,
        rows: crate::modal::SHORTCUTS.len().div_ceil(columns),
        cell: width / columns,
        extra: width % columns,
    }
}

/// `?` shows the shortcuts in place of the footer, like a cheat sheet.
fn shortcuts(frame: &mut Frame, area: Rect) {
    let t = theme::get();
    let inner = crate::dialog::frame(frame, area, "Shortcuts", None, "esc close");
    let layout = shortcut_layout(inner.width);
    let available = usize::from(inner.height);
    let visible = if layout.rows > available {
        available.saturating_sub(1)
    } else {
        layout.rows
    };
    let hidden: usize = (visible..layout.rows)
        .map(|row| {
            (0..layout.columns)
                .filter(|column| column * layout.rows + row < crate::modal::SHORTCUTS.len())
                .count()
        })
        .sum();
    let mut lines = Vec::new();
    for row in 0..visible {
        let mut spans = Vec::new();
        for column in 0..layout.columns {
            let Some((key, description)) = crate::modal::SHORTCUTS.get(column * layout.rows + row)
            else {
                continue;
            };
            let cell = layout.cell_width(column);
            let key = truncate(key, cell.saturating_sub(2));
            let description = truncate(description, cell.saturating_sub(key.width() + 3));
            let used = key.width() + 1 + description.width();
            spans.push(Span::styled(key, t.accent()));
            spans.push(Span::styled(format!(" {description}"), t.subdued()));
            spans.push(Span::raw(" ".repeat(cell.saturating_sub(used))));
        }
        lines.push(Line::from(spans));
    }
    if hidden > 0 && available > 0 {
        lines.push(Line::styled(
            truncate(
                &format!("… {hidden} more shortcuts · enlarge terminal"),
                usize::from(inner.width),
            ),
            t.muted(),
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// A one-line (or two-line) shortcut notice for terminals where even the
/// framed sheet's borders do not fit. It says what is hidden instead of
/// clipping the grid without explanation.
fn compact_shortcuts(frame: &mut Frame, area: Rect) {
    let t = theme::get();
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(Clear, area);
    let width = usize::from(area.width);
    let total = crate::modal::SHORTCUTS.len();
    let mut lines = Vec::new();
    if area.height >= 2 {
        lines.push(Line::styled(
            truncate(
                &format!(" {total} shortcuts · enlarge terminal for the sheet"),
                width,
            ),
            t.muted(),
        ));
        lines.push(crate::dialog::hint_line("esc close", width));
    } else {
        lines.push(crate::dialog::hint_line(
            &format!("{total} shortcuts · esc close"),
            width,
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

#[cfg(test)]
mod tests;
