use std::path::Path;

use serde_json::json;

use tui_see::eye::SubWindowTracker;
use tui_see::screen::Screen;
use tui_trial::frames;
use tui_trial::watch::combo;
use tui_trial::watch::engine::{Engine, Frame, Slots};

fn make_arena_frame(seq: u64, ms: u64, col: usize, spinner_ch: char, food: bool) -> Frame {
    let mut rows = vec![vec![' '; 82]; 29];
    rows[0][0] = spinner_ch;
    rows[3][0] = '┌';
    rows[3][81] = '┐';
    rows[28][0] = '└';
    rows[28][81] = '┘';
    for c in 1..81 {
        rows[3][c] = '─';
        rows[28][c] = '─';
    }
    for r in 4..28 {
        rows[r][0] = '│';
        rows[r][81] = '│';
    }
    if food {
        rows[24][80] = '%';
    }
    rows[24][col] = 'r';
    let text = rows.into_iter().map(|r| r.into_iter().collect::<String>()).collect::<Vec<_>>().join("\n");
    let screen = Screen::from_ansi_rows(&text, 82, 29);
    let t = ms * 1_000_000;
    let json = frames::frame(&screen, seq, t, None, true);
    Frame { seq, t, screen, json }
}

#[test]
fn builtin_preset_slots_and_engine_subwindow_velocity_bounce() {
    let preset = Slots::preset();
    assert_eq!(preset.all().len(), 6);
    // Load preset combo with no external entrants directory on disk.
    let slots = combo::load("preset", Path::new("/nonexistent/entrants"), Path::new("/tmp")).unwrap();
    let mut engine = Engine::new(slots, "terminal_1", json!({"fg": "#cccccc", "bg": "#1c1c1e"}), 1, "replay", 82, 29);
    engine.start("cells").unwrap();
    engine.reset(0, "start", 82, 29);

    // Prime at t=0ms with 'r' at col 78 and '%' at col 80
    engine.prime(make_arena_frame(0, 0, 78, '|', true));

    // Frame 1 at t=10ms: spinner ticks so initial keyframe is delivered at t=210ms while 'r' stays at col 78
    engine.frame(make_arena_frame(1, 10, 78, '/', true));
    engine.run_wakes_before(250_000_000);
    assert_eq!(engine.deliveries.len(), 1);
    assert!(engine.deliveries[0].keyframe);

    // Now baseline is at t=210ms with 'r' stationary at col 78, '%' at col 80.
    // Intermediate frame A->B at t=250ms: 'r' moves right to col 80 (occluding '%')
    engine.frame(make_arena_frame(2, 250, 80, '-', false));
    // Intermediate frame B->C at t=300ms: 'r' bounces/reverses left to col 78 (returns to baseline col 78!)
    engine.frame(make_arena_frame(3, 300, 78, '\\', false));

    // Fire wake at t=550ms (after quiet_ms=200ms and min_delivery_ms=200ms)
    engine.run_wakes_before(600_000_000);
    assert_eq!(engine.deliveries.len(), 2);
    let d = &engine.deliveries[1];
    assert!(!d.keyframe);
    assert_eq!(d.frames_folded, 2);
    assert_eq!(d.velocity_changes.len(), 2);
    assert_eq!(d.velocity_changes[0].from_velocity, None);
    assert_eq!(d.velocity_changes[0].to_velocity, [0, 2]);
    assert_eq!(d.velocity_changes[1].from_velocity, Some([0, 2]));
    assert_eq!(d.velocity_changes[1].to_velocity, [0, -2]);
    assert!(d.velocity_changes[1].reversal);
    assert_eq!(d.subframe_motion["direction_reversals"], json!(1));
    assert_eq!(d.subframe_motion["bounced"], json!(true));
    assert_eq!(d.subframe_motion["peak_displacement"], json!([0, 2]));
    let occ = d.subframe_motion["occluded"].as_array().unwrap();
    assert!(occ.iter().any(|o| o["prev_glyph"] == "%" && o["cell"] == json!([24, 80])));
    assert_eq!(engine.slots.violations(), 0);
}

#[test]
fn intermediate_bounce_is_retained_when_final_position_matches_baseline() {
    let a = make_arena_frame(0, 0, 79, '|', true).screen;
    let b = make_arena_frame(1, 70, 80, '|', false).screen;
    let c = make_arena_frame(2, 200, 79, '|', false).screen;
    let mut tracker = SubWindowTracker::new(a, 0);
    tracker.step(&b, 70);
    tracker.step(&c, 200);
    assert_eq!(tracker.frames_folded, 2);
    assert_eq!(tracker.velocity_changes.len(), 2);
    assert_eq!(tracker.velocity_changes[0].to_velocity, [0, 1]);
    assert_eq!(tracker.velocity_changes[1].to_velocity, [0, -1]);
    assert!(tracker.velocity_changes[1].reversal);
    assert!(tracker.markers.values().any(|marker| marker.bounced && marker.peak_displacement == [0, 1]));
    assert!(tracker.occluded.iter().any(|cell| cell["prev_glyph"] == "%"));
}
