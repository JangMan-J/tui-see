//! Detection boundary assertions: the spy observes real Engine::frame calls.
use serde_json::{json, Value};
use std::path::PathBuf;
use jing_sight::screen::Screen;
use jing_sight::watch::engine::{Engine, Frame, Slots};
use jing_sight::watch::entrant::Entrant;

fn frame(seq: u64, ms: u64, text: &str) -> Frame {
    let screen = Screen::from_ansi_rows(text, 4, 1);
    let json = jing_sight::frames::frame(&screen, seq, ms * 1_000_000, None, false);
    Frame { seq, t: ms * 1_000_000, screen, json }
}
fn engine(case: &str, detector: &str) -> Engine {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reference");
    let scratch = dir.join("scratch").join(case);
    let detect = match detector {
        "external" => Entrant::load(&dir.join("detect"), &[], &scratch).unwrap(),
        "null" => Entrant::null("detect"),
        _ => Entrant::builtin("detect", "exact").unwrap(),
    };
    let slots = Slots { detect,
        separate: Entrant::load(&dir.join("separate"), &[], &scratch).unwrap(),
        decide: Entrant::null("decide"), refresh: Entrant::null("refresh"),
        compose: Entrant::null("compose"), rank: Entrant::null("rank") };
    let mut e = Engine::new(slots, "test", json!({"fg":"#cccccc","bg":"#1c1c1e"}), 1, "replay", 4, 1);
    e.start("cells").unwrap();
    e.reset(0, "start", 4, 1);
    e.prime(frame(0, 0, "A"));
    e
}
fn observed(e: &Engine) -> Vec<Value> {
    e.slots.separate.transcript.iter().filter_map(|s| {
        let v: Value = serde_json::from_str(s).unwrap();
        v.get("observed_changes").cloned()
    }).collect()
}
fn one(kind: &str) -> Value { json!([{"rect":[0,0,0,0],"kind":kind,"mag":null}]) }

#[test]
fn flash_without_followup_frame() {
    let mut e = engine("flash", "exact");
    e.frame(frame(1, 50, "B"));
    e.frame(frame(2, 100, "A"));
    e.finish(100_000_000, 1_000_000_000);
    let d = &e.deliveries[0];
    assert_eq!(d.pending.cells, 0);
    let got: Vec<_> = d.transients.iter().map(|x| (x.text.as_str(), x.rect, x.from_t, x.to_t)).collect();
    assert_eq!(got, vec![("B", [0,0,0,0], 50_000_000, 100_000_000)]);
}
#[test]
fn replacement_then_stable_expected_masks() {
    let mut e = engine("masks", "exact");
    // A___ -> B___ -> BC__ -> BC__: column 0, then column 1, then none.
    for f in [frame(1, 30, "B"), frame(2, 60, "BC"), frame(3, 90, "BC")] { e.frame(f); }
    assert_eq!(observed(&e), vec![one("glyph"), json!([{"rect":[0,1,0,1],"kind":"glyph","mag":null}]), json!([])]);
}
#[test]
fn external_exact_is_not_falsely_rejected() {
    let mut e = engine("external", "external");
    e.frame(frame(1, 50, "B"));
    e.frame(frame(2, 100, "A"));
    e.finish(100_000_000, 1_000_000_000);
    assert!(e.slots.detect.violations.is_empty(), "{:?}", e.slots.detect.violations);
    assert_eq!(observed(&e), vec![one("glyph"), one("glyph")]);
    assert_eq!(e.deliveries[0].transients[0].text, "B");
}
#[test]
fn style_only_and_palette_reindex_use_effective_style() {
    let mut e = engine("style", "exact");
    let red = frame(1, 30, "\x1b[31mA\x1b[0m");
    let mut reindexed = red.json.clone();
    reindexed["seq"] = json!(2);
    reindexed["t"] = json!(60_000_000);
    let count = reindexed["style_table"].as_array().unwrap().len();
    reindexed["style_table"].as_array_mut().unwrap().reverse();
    for row in reindexed["styles"].as_array_mut().unwrap() {
        for run in row.as_array_mut().unwrap() {
            run[2] = json!(count - 1 - run[2].as_u64().unwrap() as usize);
        }
    }
    let screen = Screen::from_frame_json(&reindexed).unwrap();
    e.frame(red);
    e.frame(Frame { seq: 2, t: 60_000_000, screen, json: reindexed });
    e.frame(frame(3, 90, "A"));
    assert_eq!(observed(&e), vec![one("style"), json!([]), one("style")]);
}
#[test]
fn first_prime_and_reset_replace_the_reference() {
    let mut e = engine("reset", "exact");
    e.frame(frame(1, 20, "A")); // first identical to prime
    e.frame(frame(2, 40, "B"));
    e.reset(60_000_000, "gap", 4, 1);
    e.prime(frame(3, 60, "X"));
    e.frame(frame(4, 80, "X"));
    e.frame(frame(5, 100, "Y"));
    e.frame(frame(6, 120, "X"));
    assert_eq!(observed(&e), vec![json!([]), one("glyph"), json!([]), one("glyph"), one("glyph")]);
}
#[test]
fn stable_frame_after_change_is_empty_for_exact_and_null() {
    for detector in ["exact", "null"] {
        let mut e = engine(&format!("stable-{detector}"), detector);
        e.frame(frame(1, 30, "A"));
        e.frame(frame(2, 60, "B"));
        e.frame(frame(3, 90, "B"));
        let expected_change = if detector == "exact" { one("glyph") }
            else { json!([{"rect":[0,0,0,3],"kind":"unknown","mag":null}]) };
        assert_eq!(observed(&e), vec![json!([]), expected_change, json!([])], "{detector}");
    }
}
#[test]
fn equal_time_frames_are_distinct_by_sequence_at_detection_boundary() {
    let mut e = engine("equal-time", "exact");
    for f in [frame(1, 50, "B"), frame(2, 50, "A"), frame(3, 50, "A")] { e.frame(f); }
    // Deliberately no assertion about history merging (separate known defect).
    assert_eq!(observed(&e), vec![one("glyph"), one("glyph"), json!([])]);
}
