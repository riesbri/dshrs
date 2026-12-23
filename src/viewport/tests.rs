use super::*;

fn geometry(total: usize) -> Geometry {
    Geometry {
        width: 80,
        page: 20,
        total,
    }
}

/// A viewport drawn once at the tail of a 120-row transcript (bottom 100).
fn drawn(now: Instant) -> Viewport {
    let mut viewport = Viewport::default();
    assert_eq!(viewport.frame(geometry(120), now), 100);
    viewport
}

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

#[test]
fn wheel_continues_from_the_selection_edge_scroll_position() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.freeze();
    viewport.scroll_by(-10, Motion::Instant, now);
    assert_eq!(viewport.frame(geometry(120), now), 90);
    viewport.thaw();
    viewport.wheel(false, now);
    assert_eq!(viewport.frame(geometry(120), now), 89);
}

#[test]
fn pages_glide_with_an_ease_out_and_land_exactly() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.page(-1, now);
    assert_eq!(viewport.intent(), Intent::Row(81));
    assert_eq!(
        viewport.frame(geometry(120), now),
        100,
        "starts where it was"
    );
    let samples: Vec<_> = [20, 40, 60, 80, 100]
        .into_iter()
        .map(|at| viewport.frame(geometry(120), now + ms(at)))
        .collect();
    assert!(
        samples.windows(2).all(|pair| pair[0] >= pair[1]),
        "{samples:?}"
    );
    // Ease-out: the first step is the largest.
    assert!(100 - samples[0] > samples[3] - samples[4], "{samples:?}");
    assert!(viewport.animating());
    assert_eq!(viewport.frame(geometry(120), now + GLIDE), 81);
    assert!(!viewport.animating());
}

#[test]
fn rows_wheel_and_escape_move_at_once() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.scroll_by(-1, Motion::Instant, now);
    assert!(!viewport.animating());
    assert_eq!(viewport.frame(geometry(120), now), 99);
    viewport.wheel(false, now + ms(500));
    assert_eq!(viewport.frame(geometry(120), now + ms(500)), 98);
    assert!(viewport.escape(now + ms(600), false));
    assert_eq!(viewport.displayed_top(), 100, "drawn at the tail at once");
    assert!(!viewport.showing_history());
}

/// Draws every 8 ms from `at` until the wheel settles; the rows shown.
fn settle(viewport: &mut Viewport, at: Instant) -> Vec<usize> {
    let mut tops = vec![viewport.frame(geometry(120), at)];
    for step in 1..200 {
        if !viewport.animating() {
            return tops;
        }
        tops.push(viewport.frame(geometry(120), at + ms(8 * step)));
    }
    panic!("the wheel never settled: {tops:?}");
}

#[test]
fn every_wheel_report_moves_one_row_in_the_end_at_any_rate_and_direction() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    // A fast run (a trackpad flick or its momentum) does not accelerate:
    // thirty reports are thirty rows, the first at once.
    viewport.wheel(false, now);
    assert_eq!(viewport.frame(geometry(120), now), 99);
    for report in 1..30 {
        viewport.wheel(false, now + ms(report));
        viewport.frame(geometry(120), now + ms(report));
    }
    assert_eq!(settle(&mut viewport, now + ms(30)).last(), Some(&70));
    // Reversing moves back by exactly what was reported.
    for _ in 0..5 {
        viewport.wheel(true, now + ms(500));
    }
    assert_eq!(settle(&mut viewport, now + ms(500)).last(), Some(&75));
    // Slow, isolated reports move one row at once and ask for no frames.
    let later = now + Duration::from_secs(5);
    viewport.wheel(false, later);
    assert_eq!(viewport.frame(geometry(120), later), 74);
    assert!(!viewport.animating());
}

#[test]
fn reports_that_arrive_together_are_shown_over_frames_not_as_one_jump() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    for _ in 0..12 {
        viewport.wheel(false, now);
    }
    let tops = settle(&mut viewport, now);
    assert!(tops[0] < 100, "the first frame already moves");
    assert!(tops.windows(2).all(|pair| pair[1] < pair[0]), "{tops:?}");
    let steps: Vec<_> = tops.windows(2).map(|pair| pair[0] - pair[1]).collect();
    assert!(steps.iter().all(|step| *step <= 4), "{steps:?}");
    assert_eq!(tops.last(), Some(&88));
    assert!(tops.len() <= 8, "a burst settles within 60 ms: {tops:?}");
}

#[test]
fn wheel_speed_scales_rows_and_smoothing_can_be_turned_off() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.wheel_rows = 3;
    viewport.wheel(false, now);
    assert_eq!(settle(&mut viewport, now).last(), Some(&97));
    viewport.set_smooth(false);
    viewport.wheel(false, now + ms(500));
    assert_eq!(viewport.frame(geometry(120), now + ms(500)), 94);
    assert!(!viewport.animating());
}

#[test]
fn far_jumps_start_within_two_pages() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.top(now);
    assert_eq!(viewport.frame(geometry(120), now), 40);
    assert_eq!(viewport.frame(geometry(120), now + GLIDE), 0);
}

#[test]
fn output_while_returning_to_the_tail_snaps_to_it() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.scroll_by(-40, Motion::Instant, now);
    viewport.frame(geometry(120), now);
    viewport.end(now);
    assert!(viewport.frame(geometry(120), now + ms(30)) < 100);
    assert_eq!(viewport.frame(geometry(125), now + ms(40)), 105);
    assert!(!viewport.animating());
}

#[test]
fn output_below_a_fixed_row_keeps_the_glide_and_the_row() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.page(-1, now);
    viewport.frame(geometry(120), now);
    viewport.frame(geometry(130), now + ms(30));
    assert!(viewport.animating());
    assert_eq!(viewport.frame(geometry(140), now + GLIDE), 81);
    assert_eq!(viewport.hidden_below(), 120 - 81);
}

#[test]
fn resizes_cancel_glides_and_reflow_keeps_the_place() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.page(-1, now);
    viewport.frame(geometry(120), now);
    // Height only: same rows, new page.
    let taller = Geometry {
        page: 30,
        ..geometry(120)
    };
    assert_eq!(viewport.frame(taller, now + ms(10)), 81);
    assert!(!viewport.animating());
    // Width: rows reflow, so the row is rescaled to the new length.
    viewport.page(-1, now + ms(20));
    let narrow = Geometry {
        width: 40,
        page: 30,
        total: 240,
    };
    assert_eq!(viewport.frame(narrow, now + ms(30)), 104);
    assert!(!viewport.animating());
    assert_eq!(viewport.intent(), Intent::Row(104));
}

#[test]
fn a_shrinking_transcript_is_clamped_and_cancels_motion() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.page(-1, now);
    viewport.frame(geometry(120), now);
    assert_eq!(viewport.frame(geometry(30), now + ms(10)), 10);
    assert_eq!(viewport.intent(), Intent::Tail);
    assert!(!viewport.animating() && !viewport.showing_history());
    assert_eq!(viewport.frame(geometry(5), now + ms(20)), 0);
}

#[test]
fn clearing_and_tool_jumps_snap() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.page(-1, now);
    viewport.frame(geometry(120), now);
    viewport.jump_to(12, geometry(120));
    assert!(!viewport.animating());
    assert_eq!(viewport.frame(geometry(120), now), 12);
    viewport.page(1, now);
    viewport.follow_tail();
    assert!(!viewport.animating());
    assert_eq!(viewport.frame(geometry(120), now), 100);
    viewport.jump_to(500, geometry(120));
    assert_eq!(viewport.intent(), Intent::Tail);
}

#[test]
fn a_tool_jump_in_a_reflowed_frame_is_not_rescaled() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.scroll_by(-50, Motion::Instant, now);
    viewport.frame(geometry(120), now);
    // The tool row is counted at the new width, where the text is longer.
    let narrow = Geometry {
        width: 40,
        page: 20,
        total: 240,
    };
    viewport.jump_to(150, narrow);
    assert_eq!(viewport.frame(narrow, now), 150);
}

#[test]
fn indicators_follow_what_is_drawn() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.page(-1, now);
    // The intent moved, but nothing above the tail is drawn yet.
    viewport.frame(geometry(120), now);
    assert!(!viewport.showing_history() && viewport.away_from_tail());
    viewport.frame(geometry(120), now + ms(40));
    assert!(viewport.showing_history());
    // Gliding home: the intent is the tail, the screen is not yet.
    viewport.frame(geometry(120), now + GLIDE);
    viewport.end(now + GLIDE);
    viewport.frame(geometry(120), now + GLIDE + ms(20));
    assert_eq!(viewport.intent(), Intent::Tail);
    assert!(viewport.showing_history() && viewport.away_from_tail());
}

#[test]
fn escape_finishes_a_glide_home_and_absorbs_a_quick_repeat() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.scroll_by(-30, Motion::Instant, now);
    viewport.frame(geometry(120), now);
    viewport.end(now);
    viewport.frame(geometry(120), now + ms(20));
    assert!(
        viewport.escape(now + ms(30), false),
        "the glide home owns Escape"
    );
    assert!(!viewport.showing_history() && !viewport.animating());
    assert!(viewport.escape(now + ms(30) + ESCAPE_GUARD / 2, false));
    assert!(!viewport.escape(now + ms(30) + ESCAPE_GUARD, false));
    // At the tail with no recent return, Escape is not the viewport's.
    assert!(!drawn(now).escape(now, false));
}

/// Returns from history with a press at `now`, then holds the key with
/// the first auto-repeat after `delay` and 30 ms repeats for a second.
fn hold_escape(viewport: &mut Viewport, now: Instant, delay: u64) -> Vec<bool> {
    viewport.scroll_by(-30, Motion::Instant, now);
    viewport.frame(geometry(120), now);
    let mut used = vec![viewport.escape(now, false)];
    used.extend((0..34).map(|tick| viewport.escape(now + ms(delay + 30 * tick), true)));
    used
}

#[test]
fn a_consumed_press_owns_its_repeats_however_late_they_start() {
    for delay in [500, 1000] {
        let now = Instant::now();
        let mut viewport = drawn(now);
        let used = hold_escape(&mut viewport, now, delay);
        assert!(
            used.iter().all(|used| *used),
            "first repeat after {delay} ms"
        );
        // Released: the next press after the guard is the user's.
        viewport.escape_released();
        let later = now + ms(delay + 2000);
        assert!(!viewport.escape(later, false));
        // That press was not consumed, so its repeats are not either.
        assert!(!viewport.escape(later + ms(delay), true));
    }
}

#[test]
fn a_fresh_press_ends_ownership_even_without_a_release() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    hold_escape(&mut viewport, now, 500);
    // The release was lost (focus change, say); a fresh press after the
    // guard still acts, and owns nothing.
    let later = now + ms(3000);
    assert!(!viewport.escape(later, false));
    assert!(!viewport.escape(later + ms(600), true));
}

#[test]
fn legacy_terminals_keep_the_double_press_guard() {
    // Repeats reported as ordinary presses: absorbed only within the guard.
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.scroll_by(-30, Motion::Instant, now);
    viewport.frame(geometry(120), now);
    assert!(viewport.escape(now, false));
    assert!(viewport.escape(now + ms(100), false));
    assert!(!viewport.escape(now + ESCAPE_GUARD, false));
    // An unowned reported repeat follows the same window and owns nothing.
    let mut viewport = drawn(now);
    assert!(!viewport.escape(now, true));
}

#[test]
fn holding_escape_after_returning_never_falls_through() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.scroll_by(-30, Motion::Instant, now);
    viewport.frame(geometry(120), now);
    assert!(viewport.escape(now, false));
    // Auto-repeat every 30 ms for two seconds stays absorbed...
    for tick in 1..=66 {
        assert!(viewport.escape(now + ms(30 * tick), true), "repeat {tick}");
    }
    // ...and a fresh press once the key is released and the guard lapses
    // is the user's again.
    assert!(!viewport.escape(now + ms(30 * 66) + ESCAPE_GUARD, false));
    // A fresh press inside the guard does not extend it.
    let mut viewport = drawn(now);
    viewport.scroll_by(-30, Motion::Instant, now);
    viewport.frame(geometry(120), now);
    viewport.escape(now, false);
    assert!(viewport.escape(now + ms(200), false));
    assert!(!viewport.escape(now + ESCAPE_GUARD, false));
}

#[test]
fn eviction_keeps_a_fixed_row_on_its_content() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.scroll_by(-40, Motion::Instant, now);
    assert_eq!(viewport.frame(geometry(120), now), 60);
    // Ten rows evicted from the top, ten appended at the bottom.
    viewport.shift_up(10);
    assert_eq!(viewport.frame(geometry(120), now), 50);
    assert_eq!(viewport.intent(), Intent::Row(50));
    assert_eq!(viewport.hidden_below(), 50);
}

#[test]
fn eviction_during_a_glide_keeps_it_on_course() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.page(-1, now);
    viewport.frame(geometry(120), now);
    let midway = viewport.frame(geometry(120), now + ms(30));
    viewport.shift_up(5);
    assert!(
        viewport.animating(),
        "eviction is not a shrinking transcript"
    );
    let next = viewport.frame(geometry(120), now + ms(40));
    assert!(next < midway - 5 + 1 && next >= 76, "{midway} then {next}");
    assert_eq!(viewport.frame(geometry(120), now + GLIDE), 76);
}

#[test]
fn evicting_the_anchored_content_falls_back_to_the_oldest_row() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.top(now);
    viewport.frame(geometry(120), now + GLIDE);
    viewport.shift_up(30);
    assert_eq!(viewport.frame(geometry(120), now + GLIDE), 0);
    assert_eq!(viewport.intent(), Intent::Row(0));
}

#[test]
fn the_live_tail_is_unaffected_by_eviction() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.shift_up(25);
    assert_eq!(viewport.intent(), Intent::Tail);
    assert_eq!(viewport.frame(geometry(130), now), 110);
    viewport.shift_up(0);
    assert_eq!(viewport.frame(geometry(130), now), 110);
}

#[test]
fn disabled_smoothing_moves_pages_at_once() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.set_smooth(false);
    viewport.page(-1, now);
    assert!(!viewport.animating());
    assert_eq!(viewport.frame(geometry(120), now), 81);
    viewport.end(now);
    assert_eq!(viewport.frame(geometry(120), now), 100);
}

#[test]
fn smoothing_is_on_unless_explicitly_disabled() {
    assert!(smooth_from_env(None));
    assert!(smooth_from_env(Some("1")));
    assert!(smooth_from_env(Some("")));
    for off in ["0", "false", "OFF", " no "] {
        assert!(!smooth_from_env(Some(off)), "{off}");
    }
}

#[test]
fn a_find_pin_holds_the_last_page_through_output_and_releases_on_navigation() {
    let now = Instant::now();
    let mut viewport = Viewport::default();
    let short = Geometry {
        width: 80,
        page: 16,
        total: 6,
    };
    assert_eq!(viewport.frame(short, now), 0);
    viewport.pin_find(3, short);
    assert_eq!(viewport.frame(short, now), 0);
    assert_eq!(viewport.fixed_row(), Some(0));
    assert!(viewport.find_pinned() && !viewport.following_tail());
    // New output grows the transcript; the short page stays fixed.
    let grown = Geometry {
        width: 80,
        page: 16,
        total: 26,
    };
    assert_eq!(viewport.frame(grown, now), 0);
    assert_eq!(viewport.intent(), Intent::Row(0));
    assert!(viewport.find_pinned());
    // Explicit navigation releases the pin and resumes normal intent.
    viewport.scroll_by(1, Motion::Instant, now);
    assert!(!viewport.find_pinned());
    assert_eq!(viewport.intent(), Intent::Row(1));

    // A match in the last page pins that page top, not the tail.
    let long = Geometry {
        width: 80,
        page: 16,
        total: 40,
    };
    viewport.pin_find(30, long);
    assert_eq!(viewport.frame(long, now), 24);
    assert_eq!(viewport.intent(), Intent::Row(24));
    assert!(!viewport.following_tail());
    let more = Geometry {
        width: 80,
        page: 16,
        total: 50,
    };
    assert_eq!(viewport.frame(more, now), 24);
    assert_eq!(viewport.intent(), Intent::Row(24));
    // Escaping to the tail releases the pin.
    assert!(viewport.escape(now, false));
    assert!(!viewport.find_pinned() && viewport.following_tail());
    assert_eq!(viewport.frame(more, now), 34);
}

#[test]
fn selection_freeze_releases_find_pin_without_resurrecting_it() {
    let now = Instant::now();
    let mut viewport = Viewport::default();
    let long = Geometry {
        width: 80,
        page: 16,
        total: 40,
    };
    viewport.frame(long, now);
    viewport.pin_find(30, long);
    assert_eq!(viewport.frame(long, now), 24);
    assert!(viewport.find_pinned());
    viewport.freeze();
    assert!(!viewport.find_pinned(), "selection owns the viewport");
    viewport.thaw();
    assert!(
        !viewport.find_pinned(),
        "cancelling selection keeps the release"
    );
    let narrow = Geometry {
        width: 40,
        page: 16,
        total: 80,
    };
    let top = viewport.frame(narrow, now);
    assert!(!viewport.find_pinned());
    assert_eq!(
        top, 48,
        "relayout rescales the reading row instead of pinning find's match"
    );
}

#[test]
fn displayed_positions_stay_in_bounds() {
    let now = Instant::now();
    let mut viewport = Viewport::default();
    // Before any frame, and with a transcript shorter than the page.
    assert_eq!(viewport.hidden_below(), 0);
    viewport.scroll_by(-5, Motion::Glide, now);
    assert_eq!(viewport.frame(geometry(3), now), 0);
    viewport.scroll_by(isize::MIN, Motion::Instant, now);
    viewport.scroll_by(isize::MAX, Motion::Instant, now);
    assert_eq!(viewport.frame(geometry(120), now), 100);
    assert_eq!(viewport.hidden_below(), 0);
}
#[test]
fn claimed_escape_owns_its_repeats_and_release() {
    let now = Instant::now();
    let mut viewport = drawn(now);
    viewport.claim_escape(now);
    assert!(viewport.escape(now + ms(100), true));
    assert!(viewport.escape(now + ms(250), true));
    assert!(
        viewport.escape(now + ms(250), false),
        "guard still owns a quick press"
    );
    viewport.escape_released();
    assert!(!viewport.escape(now + ms(1000), true));
    assert!(!viewport.escape(now + ms(1000), false));
}
