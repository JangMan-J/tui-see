use std::path::Path;

use serde_json::json;

use jing_sight::delta::{delta_state_path, ingest_from_eye, step_screen_delta};
use jing_sight::frames;
use jing_sight::screen::Screen;
use jing_sight::watch::combo;
use jing_sight::watch::engine::{Engine, Frame, Slots};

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
fn eye_ingest_captures_intermediate_bounce_between_5hz_delta_polls() {
    let session = format!("integ-eye-delta-{}", std::process::id());
    let pane = "terminal_77";
    let _ = std::fs::remove_file(delta_state_path(&session, pane).unwrap());

    let a = make_arena_frame(0, 0, 79, '|', true).screen;
    let b = make_arena_frame(1, 70, 80, '|', false).screen;
    let c = make_arena_frame(2, 200, 79, '|', false).screen;

    // 5 Hz poll #1 at t=0ms
    let r1 = step_screen_delta(&session, pane, &a, 0, 200, false).unwrap();
    assert_eq!(r1.kind, "keyframe");

    // Intermediate frame B at t=70ms observed via `ingest_from_eye` (returns to col 79 at C!)
    ingest_from_eye(&session, pane, &b, 70).unwrap();

    // 5 Hz poll #2 at t=200ms: even though A and C both have 'r' at col 79, B's bounce to 80 is captured!
    let r2 = step_screen_delta(&session, pane, &c, 200, 200, false).unwrap();
    assert_eq!(r2.kind, "delta");
    assert!(r2.delivered);
    assert!(!r2.png.is_empty());
    assert!(r2.png.len() < r1.png.len() / 2);
    assert_eq!(r2.json["subframe_motion"]["peak_displacement"], json!([0, 1]));
    assert_eq!(r2.json["subframe_motion"]["direction_reversals"], json!(1));
    assert_eq!(r2.json["subframe_motion"]["bounced"], json!(true));
    let vcs = r2.json["velocity_changes"].as_array().unwrap();
    assert_eq!(vcs.len(), 2);
    assert_eq!(vcs[0]["to_velocity"], json!([0, 1]));
    assert_eq!(vcs[1]["to_velocity"], json!([0, -1]));
    assert_eq!(vcs[1]["reversal"], json!(true));

    let _ = std::fs::remove_file(delta_state_path(&session, pane).unwrap());
}

#[test]
fn markers_blob_only_when_a_marker_is_tracked() {
    use jing_sight::delta::step_screen_delta_with;
    // Arena with a moving marker: markers are reported alongside the velocity output.
    let session = format!("integ-slim-arena-{}", std::process::id());
    let pane = "terminal_78";
    let _ = std::fs::remove_file(delta_state_path(&session, pane).unwrap());
    let a = make_arena_frame(0, 0, 79, '|', true).screen;
    let b = make_arena_frame(1, 70, 80, '|', false).screen;
    let c = make_arena_frame(2, 200, 79, '|', false).screen;
    step_screen_delta_with(&session, pane, &a, 0, 200, false, false).unwrap();
    ingest_from_eye(&session, pane, &b, 70).unwrap();
    let r = step_screen_delta_with(&session, pane, &c, 200, 200, false, false).unwrap();
    assert!(r.path.is_none(), "no artifact file without overlay");
    assert!(!r.json["subframe_motion"]["velocity"].as_array().unwrap().is_empty());
    assert!(r.json["subframe_motion"]["markers"].as_array().is_some_and(|m| !m.is_empty()));

    // Ordinary text pane: nothing moves, so no markers blob (only the summary fields).
    let session = format!("integ-slim-text-{}", std::process::id());
    let _ = std::fs::remove_file(delta_state_path(&session, pane).unwrap());
    let rows = |t: &str| Screen::from_ansi_rows(&format!("Progress: {t}\n\n\nstatus line"), 40, 4);
    step_screen_delta_with(&session, pane, &rows("46%"), 0, 200, false, false).unwrap();
    let r = step_screen_delta_with(&session, pane, &rows("47%"), 400, 200, false, false).unwrap();
    assert!(r.json["subframe_motion"].get("markers").is_none(), "{}", r.json["subframe_motion"]);
    assert!(r.json.to_string().len() < 4000);
}
