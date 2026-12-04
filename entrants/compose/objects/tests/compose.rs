//! Compose-unit tests. Frames come from tuisee's own frame writer (real tui_look objects) or are
//! written by hand for geometry the detector would not produce; every keyframe is checked with the
//! harness's own `check_keyframe`.

use objects::{compose, Config};
use serde_json::{json, Value};
use tui_see::screen::Screen;
use tui_trial::watch::engine::{check_keyframe, sig, Item};

const THEME: &str = r##"{"fg": "#cccccc", "bg": "#1c1c1e"}"##;

fn cfg(repair: &str, group: &str, missing: &str) -> Config {
    let hello = json!({"type": "hello", "params": {"repair": repair, "group": group, "missing": missing}, "theme": serde_json::from_str::<Value>(THEME).unwrap()});
    Config::from_hello(&hello).0
}

fn cfg_h(history: &str) -> Config {
    let hello = json!({"type": "hello", "params": {"history": history}, "theme": serde_json::from_str::<Value>(THEME).unwrap()});
    Config::from_hello(&hello).0
}

fn frame(rows: &[&str], cols: usize) -> Value {
    let s = Screen::from_ansi_rows(&rows.join("\n"), cols, rows.len());
    tui_trial::frames::frame(&s, 0, 0, None, true)
}

/// A frame from literal cells (one default style); `objects` as given, or no field when `None`.
fn manual(cells: Vec<Vec<String>>, objects: Option<Value>) -> Value {
    let (rows, cols) = (cells.len(), cells[0].len());
    let mut v = json!({"seq": 0, "t": 0, "cols": cols, "rows": rows, "cursor": null, "cells": cells,
        "styles": (0..rows).map(|_| json!([[0, cols, 0]])).collect::<Vec<_>>(),
        "style_table": [{"fg": "#cccccc", "bg": "#1c1c1e", "bold": false, "dim": false, "underline": false}]});
    if let Some(o) = objects {
        v["objects"] = o;
    }
    v
}

fn row_cells(s: &str, cols: usize) -> Vec<String> {
    let mut v: Vec<String> = s.chars().map(|c| c.to_string()).collect();
    v.resize(cols, " ".into());
    v
}

fn significant(base: &Value, cur: &Value) -> Vec<[usize; 4]> {
    let (a, b) = (Screen::from_frame_json(base).unwrap(), Screen::from_frame_json(cur).unwrap());
    let mut out: Vec<[usize; 4]> = Vec::new();
    for r in 0..b.rows {
        for c in 0..b.cols {
            if r < a.rows && c < a.cols && sig(a.at(r, c)) == sig(b.at(r, c)) {
                continue;
            }
            match out.last_mut() {
                Some(q) if q[0] == r && q[3] + 1 == c => q[3] = c,
                _ => out.push([r, c, r, c]),
            }
        }
    }
    out
}

fn req(keyframe: bool, base: Option<&Value>, cur: &Value, extra: Value) -> Value {
    let sig = base.map(|b| significant(b, cur)).unwrap_or_default();
    let cols = cur["cols"].as_u64().unwrap() as usize;
    let rows = cur["rows"].as_u64().unwrap() as usize;
    let budget = if keyframe { 16_000.max(4 * cols * rows + 64 * rows) } else { 4000 };
    let mut r = json!({"type": "compose", "t": 1_000_000_000u64, "keyframe": keyframe, "budget_bytes": budget,
        "baseline": base, "current": cur, "significant": sig, "transients": [], "transients_dropped": 0,
        "animations": [], "focus": null, "settled": true, "since_baseline_ns": 0, "frames_folded": 1});
    if let Value::Object(m) = extra {
        for (k, v) in m {
            r[k] = v;
        }
    }
    r
}

fn items(resp: &Value) -> Vec<(String, Option<[usize; 4]>, String)> {
    resp["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["text"].as_str().unwrap().to_string(), serde_json::from_value(i["rect"].clone()).unwrap(), i["state"].as_str().unwrap().to_string()))
        .collect()
}

fn texts(resp: &Value, state: &str) -> Vec<String> {
    items(resp).into_iter().filter(|i| i.2 == state).map(|i| i.0).collect()
}

/// The harness's own keyframe check, plus the per-item limit and the keyframe budget for current items.
#[test]
fn compact_marker_move_overwrites_food_with_transient() {
    let base = frame(&["┌─────┐", "│\x1b[7mr\x1b[0m  % │", "└─────┘"],7);
    let cur = frame(&["┌─────┐", "│   \x1b[7mr\x1b[0m │", "└─────┘"],7);
    for transients in [json!([]), json!([{"rect":[1,2,1,2],"text":"r","from_t":100,"to_t":200}])] {
        let request = req(false,Some(&base),&cur,json!({"transients":transients}));
        let response = compose(&request,&cfg("rowgap","objects","cells"),&mut Vec::new()).unwrap();
        let current = texts(&response,"current").join("\n");
        assert!(current.contains("[1,1]->[1,4]"),"{current}");
        assert!(current.contains("delta [0,3]"));
        assert!(current.contains("occluded \"%\""));
        assert!(current.contains("wall_dist {up:0,down:0,left:3,right:1}"));
        assert!(!current.contains("style changed"));
        assert!(current.len()<300);
        if !transients.as_array().unwrap().is_empty() { assert!(current.contains("via [1,2]")); }
        assert!(items(&response).iter().all(|i| i.0.len()<=2000));
        let key = compose(&req(true,Some(&base),&cur,json!({})),&cfg("rowgap","objects","cells"),&mut Vec::new()).unwrap();
        harness_ok(&cur,&key,16000).unwrap();
    }
}

#[test]
fn colored_marker_trajectory_preserves_move() {
    let base = frame(&["┌─────┐", "│\x1b[33;7mr\x1b[0m  \x1b[34m%\x1b[0m │", "└─────┘"],7);
    let cur = frame(&["┌─────┐", "│   \x1b[34;7mr\x1b[0m │", "└─────┘"],7);
    let response = compose(&req(false,Some(&base),&cur,json!({})),&cfg("rowgap","objects","cells"),&mut Vec::new()).unwrap();
    let text = texts(&response,"current").join("\n");
    assert!(text.contains("[1,1]->[1,4]"),"{text}");
    assert!(text.contains("; appearance changed"),"{text}");
    assert!(text.contains("occluded \"%\""),"{text}");
}

fn harness_ok(cur: &Value, resp: &Value, budget: usize) -> Result<(), String> {
    let screen = Screen::from_frame_json(cur).unwrap();
    let list: Vec<Item> = items(resp).into_iter().map(|(text, rect, state)| Item { text, rect, state }).collect();
    for it in &list {
        if it.text.len() > 2000 {
            return Err(format!("item over 2000 bytes: {:?}", it.rect));
        }
    }
    let cur_bytes: Vec<usize> = list.iter().filter(|i| i.state == "current").map(|i| i.text.len()).collect();
    let total = cur_bytes.iter().sum::<usize>() + cur_bytes.len().saturating_sub(1);
    if total > budget {
        return Err(format!("current items {total} bytes over budget {budget}"));
    }
    check_keyframe(&screen, &list)
}

fn run(c: &Config, r: &Value) -> Result<Value, String> {
    compose(r, c, &mut Vec::new())
}

const REPAIRS: [&str; 2] = ["rowgap", "cluster"];

fn keyframe_all_repairs(cur: &Value) -> Vec<Value> {
    let r = req(true, None, cur, json!({}));
    let budget = r["budget_bytes"].as_u64().unwrap() as usize;
    REPAIRS
        .iter()
        .map(|rep| {
            let resp = run(&cfg(rep, "objects", "cells"), &r).unwrap_or_else(|e| panic!("{rep}: {e}"));
            harness_ok(cur, &resp, budget).unwrap_or_else(|e| panic!("{rep}: {e}"));
            resp
        })
        .collect()
}

#[test]
fn narrow_wide_character_keyframe_matches_spec_example() {
    // Spec 4.1 example: 4x2, a wide character with its continuation cell.
    let cur = frame(&["\x1b[1;30;43mRDY\x1b[0m", "界 x"], 4);
    assert_eq!(cur["cells"][1], json!(["界", "", " ", "x"]));
    for resp in keyframe_all_repairs(&cur) {
        let cur_items = texts(&resp, "current");
        assert!(cur_items.contains(&"current small fill r0 c0-2 bg #cdcd00 \"RDY\" [fg #000000 bold]".to_string()), "{cur_items:?}");
        // tui_look reports the fill and an equal-rect text object; the first in order carries the run.
        assert!(cur_items.contains(&"current text r0 c0-2".to_string()), "{cur_items:?}");
        // The continuation cell is blank for the keyframe rule; "界" and "x" are separate runs.
        assert!(cur_items.contains(&"current text r1 c0-3 \"界 x\"".to_string()), "{cur_items:?}");
    }
}

#[test]
fn nested_boxes_give_inner_text_to_the_smallest_item() {
    let rows = ["┌─ Outer ──────────────┐", "│ top line             │", "│ ┌─ Inner ──┐         │", "│ │ deep  ok │  side   │", "│ └──────────┘         │", "└──────────────────────┘"];
    let cur = frame(&rows, 30);
    let objs: Vec<String> = cur["objects"].as_array().unwrap().iter().map(|o| format!("{} {}", o["kind"], o["rect"])).collect();
    assert!(objs.iter().filter(|o| o.starts_with("\"box\"")).count() == 2, "{objs:?}");
    for resp in keyframe_all_repairs(&cur) {
        let cur_items = texts(&resp, "current");
        // Box items carry geometry only: their runs belong to the smaller text items inside them.
        assert!(cur_items.contains(&"current box r0-5 c0-23".to_string()), "{cur_items:?}");
        assert!(cur_items.contains(&"current box r2-4 c2-13".to_string()), "{cur_items:?}");
        assert!(cur_items.contains(&"current text r3 c4-7 \"deep\"".to_string()), "{cur_items:?}");
        assert!(cur_items.contains(&"current text r2 c5-9 \"Inner\"".to_string()), "{cur_items:?}");
    }
}

#[test]
fn equal_area_and_identical_rects_follow_the_first_in_order_rule() {
    // Hand-made geometry: two equal-area objects both containing the run "abc" at c1-3, and an
    // identical-rect pair of different kinds. The harness checks only the first in item order.
    let cells = vec![row_cells(" abc  xyz", 10), row_cells("", 10)];
    let objects = json!([
        {"id": 1, "kind": "text", "rect": [0, 0, 0, 3], "text": "abc", "parent": null},
        {"id": 2, "kind": "text", "rect": [0, 1, 0, 4], "text": "abc", "parent": null},
        {"id": 3, "kind": "chip", "rect": [0, 6, 0, 8], "text": "xyz", "parent": null},
        {"id": 4, "kind": "text", "rect": [0, 6, 0, 8], "text": "xyz", "parent": null}
    ]);
    let cur = manual(cells, Some(objects));
    for resp in keyframe_all_repairs(&cur) {
        let cur_items = texts(&resp, "current");
        assert_eq!(cur_items[0], "current text r0 c0-3 \"abc\" at c1-3");
        assert_eq!(cur_items[1], "current text r0 c1-4", "{cur_items:?}");
        // Identical rects: the chip comes first in order (stable sort) and carries the text.
        assert_eq!(cur_items[2], "current small fill r0 c6-8 bg #1c1c1e \"xyz\"");
        assert_eq!(cur_items[3], "current text r0 c6-8");
    }
}

#[test]
fn runs_cut_by_object_boundaries_are_repaired_and_the_ablation_fails() {
    // tui_look splits text where the background changes; the keyframe rule's run does not.
    let cur = frame(&["\x1b[41mab\x1b[0mcd ok"], 12);
    let objs = cur["objects"].as_array().unwrap();
    assert!(objs.iter().all(|o| o["rect"] != json!([0, 0, 0, 3])), "detector should split the run: {objs:?}");
    let r = req(true, None, &cur, json!({}));
    let resps = keyframe_all_repairs(&cur);
    assert!(texts(&resps[0], "current").contains(&"current cells r0 c0-3 \"abcd\"".to_string()), "{:?}", texts(&resps[0], "current"));
    let ablation = run(&cfg("none", "objects", "cells"), &r).unwrap();
    assert!(harness_ok(&cur, &ablation, 16000).unwrap_err().contains("\"abcd\""));
    assert!(texts(&ablation, "other").iter().any(|t| t.contains("repair=none ablation: 1 runs")));
}

#[test]
fn rowgap_and_cluster_repairs_differ_on_multi_row_gaps() {
    // No objects at all (an empty list): every run needs repair.
    let cells = vec![row_cells("ab cd", 8), row_cells(" ef", 8), row_cells("", 8), row_cells("      gh", 8)];
    let cur = manual(cells, Some(json!([])));
    let resps = keyframe_all_repairs(&cur);
    assert_eq!(texts(&resps[0], "current"), vec!["current cells r0 c0-4 \"ab cd\"", "current cells r1 c1-2 \"ef\"", "current cells r3 c6-7 \"gh\""]);
    // Cluster joins 8-connected pieces into one multi-row item with per-row segments.
    assert_eq!(texts(&resps[1], "current"), vec!["current cells r0-1 c0-4\nr0 c0-4 \"ab cd\"\nr1 c1-2 \"ef\"", "current cells r3 c6-7 \"gh\""]);
}

#[test]
fn equal_text_with_different_styles_is_distinguished() {
    let cur = frame(&["\x1b[31mOK\x1b[0m  \x1b[32mOK\x1b[0m"], 10);
    let resp = &keyframe_all_repairs(&cur)[0];
    let cur_items = texts(resp, "current");
    assert!(cur_items.iter().any(|t| t.contains("\"OK\" [fg #cd0000]")), "{cur_items:?}");
    assert!(cur_items.iter().any(|t| t.contains("\"OK\" [fg #00cd00]")), "{cur_items:?}");
}

#[test]
fn missing_objects_fall_back_or_error_explicitly() {
    let mut cur = frame(&["hello world", "  second"], 12);
    cur.as_object_mut().unwrap().remove("objects");
    let r = req(true, None, &cur, json!({}));
    let resp = run(&cfg("rowgap", "objects", "cells"), &r).unwrap();
    harness_ok(&cur, &resp, 16000).unwrap();
    assert!(texts(&resp, "other").iter().any(|t| t == "other: the current frame has no object geometry; grouped from cell runs instead (fallback)"));
    let err = run(&cfg("rowgap", "objects", "error"), &r).unwrap_err();
    assert!(err.contains("no objects field"), "{err}");
    // Diffs without objects group changes through cell runs joined across one blank.
    let mut base = frame(&["[01] step 1 ok", "x"], 16);
    let mut cur = frame(&["[05] step 5 ok", "x"], 16);
    base.as_object_mut().unwrap().remove("objects");
    cur.as_object_mut().unwrap().remove("objects");
    let resp = run(&cfg("rowgap", "objects", "cells"), &req(false, Some(&base), &cur, json!({}))).unwrap();
    assert_eq!(texts(&resp, "current"), vec!["current cells r0 c0-13 \"[05] step 5 ok\"; baseline \"[01] step 1 ok\""]);
    let resp = run(&cfg("rowgap", "cells", "cells"), &req(false, Some(&base), &cur, json!({}))).unwrap();
    assert_eq!(texts(&resp, "current"), vec!["current cells r0 c2 \"5\"; baseline \"1\"", "current cells r0 c10 \"5\"; baseline \"1\""]);
}

#[test]
fn oversized_indivisible_run_is_an_explicit_contract_error() {
    // One grapheme of 2101 bytes: "a" plus 1050 combining acute accents.
    let mut g = String::from("a");
    g.extend(std::iter::repeat_n('\u{301}', 1050));
    let mut row = row_cells("", 6);
    row[2] = g;
    let cur = manual(vec![row], Some(json!([])));
    let err = run(&cfg("rowgap", "objects", "cells"), &req(true, None, &cur, json!({}))).unwrap_err();
    assert!(err.starts_with("contract infeasible: keyframe run r0 c2-2 is 2101 bytes"), "{err}");
}

#[test]
fn run_that_fits_only_without_a_header_is_kept_whole_and_announced() {
    // 498 four-byte characters: 1992 bytes, which fits alone but not with "current cells r0 c0-497 ".
    let row: Vec<String> = (0..498).map(|_| "𝐀".to_string()).collect();
    let cur = manual(vec![row.clone()], Some(json!([{"id": 1, "kind": "text", "rect": [0, 0, 0, 497], "text": null, "parent": null}])));
    let r = req(true, None, &cur, json!({}));
    let resp = run(&cfg("rowgap", "objects", "cells"), &r).unwrap();
    harness_ok(&cur, &resp, r["budget_bytes"].as_u64().unwrap() as usize).unwrap();
    assert_eq!(texts(&resp, "current"), vec![row.concat()]);
    assert!(texts(&resp, "other").iter().any(|t| t.contains("carry content only") && t.contains("r0 c0-497")));
}

#[test]
fn keyframe_budget_ladder_and_infeasible_budget() {
    // 120x40 (budget 21760), an isolated glyph every third cell: 1600 glyph objects whose headers
    // exceed the budget; one item per row fits.
    let line: String = (0..120).map(|c| if c % 3 == 0 { 'x' } else { ' ' }).collect();
    let rows: Vec<&str> = (0..40).map(|_| line.as_str()).collect();
    let cur = frame(&rows, 120);
    let r = req(true, None, &cur, json!({}));
    assert_eq!(r["budget_bytes"], 21760);
    let resp = run(&cfg("rowgap", "objects", "cells"), &r).unwrap();
    harness_ok(&cur, &resp, 21760).unwrap();
    let notes = texts(&resp, "other");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("other: keyframe budget 21760 bytes: object items with styles needed ") && notes[0].ends_with("uses one item per row"), "{notes:?}");
    assert_eq!(texts(&resp, "current").len(), 40);

    // 40x40 of 11-byte graphemes: 17600 bytes of required text even without headers > 16000.
    let cells: Vec<Vec<String>> = (0..40).map(|_| (0..40).map(|_| "👩\u{200d}💻".to_string()).collect()).collect();
    let cur = manual(cells, Some(json!([])));
    let err = run(&cfg("rowgap", "objects", "cells"), &req(true, None, &cur, json!({}))).unwrap_err();
    assert!(err.starts_with("contract infeasible: the required current keyframe content needs 17639 bytes"), "{err}");
}

#[test]
fn large_dense_and_sparse_screens_fit_and_verify() {
    // 240x80 dense ASCII words, 240x80 dense wide characters, 240x80 sparse.
    let words = ["alpha", "beta", "gamma", "delta", "x", "épsilon", "ζ"];
    let dense: Vec<String> = (0..80).map(|r| (0..60).map(|k| words[(r * 7 + k) % words.len()]).collect::<Vec<_>>().join(" ").chars().take(240).collect()).collect();
    let wide: Vec<String> = (0..80).map(|r| if r % 3 == 0 { "界".repeat(120) } else { "表 ".repeat(80) }).collect();
    let sparse: Vec<String> = (0..80).map(|r| if r % 20 == 0 { format!("{}item {r}", " ".repeat(r)) } else { String::new() }).collect();
    for rows in [dense, wide, sparse] {
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let cur = frame(&refs, 240);
        let t0 = std::time::Instant::now();
        keyframe_all_repairs(&cur);
        assert!(t0.elapsed().as_millis() < 4000, "two repairs took {:?}", t0.elapsed());
    }
}

#[test]
fn control_characters_error_on_keyframes_and_are_escaped_in_diffs() {
    let mut row = row_cells("ab", 6);
    row[3] = "\u{1b}".into();
    let cur = manual(vec![row], Some(json!([])));
    let err = run(&cfg("rowgap", "objects", "cells"), &req(true, None, &cur, json!({}))).unwrap_err();
    assert!(err.contains("non-whitespace control character"), "{err}");
    let base = manual(vec![row_cells("ab", 6)], Some(json!([])));
    let resp = run(&cfg("rowgap", "cells", "cells"), &req(false, Some(&base), &cur, json!({}))).unwrap();
    assert_eq!(texts(&resp, "current"), vec!["current cells r0 c3 \"\\u{1b}\"; baseline blank"]);
}

// ---------- diffs ----------

fn diff(base_rows: &[&str], cur_rows: &[&str], cols: usize, group: &str, extra: Value) -> Value {
    let (b, c) = (frame(base_rows, cols), frame(cur_rows, cols));
    run(&cfg("rowgap", group, "cells"), &req(false, Some(&b), &c, extra)).unwrap()
}

#[test]
fn diff_replacement_partial_removal_and_new_text() {
    let base = ["Jobs", "kestrel  RUNNING", "marlin   RUN", "beacon  ...."];
    let cur = ["Jobs", "kestrel  OK", "marlin   RDY", "", "log: hello"];
    let b5: Vec<&str> = base.iter().copied().chain([""]).collect();
    let resp = diff(&b5, &cur, 20, "objects", json!({}));
    assert_eq!(
        items(&resp).into_iter().map(|i| (i.0, i.2)).collect::<Vec<_>>(),
        vec![
            ("current text r1 c9-15 \"OK\" at c9-10; baseline \"RUNNING\"".to_string(), "current".to_string()),
            ("current text r2 c9-11 \"RDY\"; baseline \"RUN\"".to_string(), "current".to_string()),
            // Two baseline objects with unchanged blank cells between them: two removals.
            ("gone text r3 c0-5 \"beacon\" (baseline, no longer shown); now blank".to_string(), "gone".to_string()),
            ("gone text r3 c8-11 \"....\" (baseline, no longer shown); now blank".to_string(), "gone".to_string()),
            ("current text r4 c0-9 \"log: hello\"; baseline blank".to_string(), "current".to_string()),
        ]
    );
    // The cells ablation describes only the changed cells, without widening to objects.
    let resp = diff(&b5, &cur, 20, "cells", json!({}));
    assert_eq!(texts(&resp, "current")[0], "current cells r1 c9-15 \"OK\" at c9-10; baseline \"RUNNING\"");
    assert_eq!(texts(&resp, "current")[1], "current cells r2 c10-11 \"DY\"; baseline \"UN\"");
}

#[test]
fn diff_style_only_changes_including_blank_cells() {
    let resp = diff(&["\x1b[44m          \x1b[0m", "ok"], &["", "\x1b[1mok\x1b[0m"], 10, "objects", json!({}));
    assert_eq!(
        texts(&resp, "current"),
        vec![
            "current cells r0 c0-9 blank; same characters as baseline; style changed on blank cells: c0-9 bg #0000ee→#1c1c1e",
            "current text r1 c0-1 \"ok\"; same characters as baseline; style changed: c0-1 bold off→on",
        ]
    );
}

#[test]
fn diff_wide_character_replacement() {
    let resp = diff(&["a界b"], &["axyb"], 6, "objects", json!({}));
    assert_eq!(texts(&resp, "current"), vec!["current text r0 c0-3 \"axyb\"; baseline \"a界b\""]);
}

#[test]
fn diff_context_names_the_containing_box() {
    let base = ["┌─ Jobs ─────┐", "│ kestrel RUN│", "└────────────┘"];
    let cur = ["┌─ Jobs ─────┐", "│ kestrel ERR│", "└────────────┘"];
    let resp = diff(&base, &cur, 16, "objects", json!({}));
    assert_eq!(texts(&resp, "current"), vec!["current text r1 c2-12 \"kestrel ERR\"; baseline \"kestrel RUN\"; inside box r0-2 c0-13"]);
}

#[test]
fn every_transient_is_offered_with_times_and_relation() {
    // RUN -> ERR -> RDY: ERR replaced; K7Q2 reverted; and a harness drop count.
    let transients = json!([
        {"rect": [0, 9, 0, 11], "text": "ERR", "from_t": 1_500_000_000u64, "to_t": 1_540_000_000u64},
        {"rect": [1, 8, 1, 11], "text": "K7Q2", "from_t": 1_600_000_000u64, "to_t": 1_640_500_000u64}
    ]);
    let resp = diff(&["kestrel  RUN", "beacon  ...."], &["kestrel  RDY", "beacon  ...."], 14, "objects", json!({"transients": transients, "transients_dropped": 3}));
    assert_eq!(
        texts(&resp, "transient"),
        vec![
            "transient r0 c9-11 \"ERR\" shown from 1500.000 ms to 1540.000 ms (40.000 ms); no longer shown; now \"RDY\"; replaced",
            "transient r1 c8-11 \"K7Q2\" shown from 1600.000 ms to 1640.500 ms (40.500 ms); no longer shown; now \"....\"; now back to the baseline",
        ]
    );
    assert!(texts(&resp, "other").iter().any(|t| t.contains("dropped 3 older intermediate states")));
    // A transient inside a larger one-row object names it for context.
    let t = json!([{"rect": [0, 1, 0, 1], "text": "5", "from_t": 0, "to_t": 100_000_000u64}]);
    let resp = diff(&["10%"], &["20%"], 6, "objects", json!({"transients": t}));
    assert_eq!(texts(&resp, "transient"), vec!["transient r0 c1 \"5\" shown from 0.000 ms to 100.000 ms (100.000 ms); no longer shown; now \"0\"; now back to the baseline; part of text r0 c0-2 now \"20%\""]);
    // Reconstruction: the other cells of the object are unchanged, or covered by a transient that
    // spans the interval; an overlapping but non-spanning transient leaves the state uncertain.
    let t = json!([
        {"rect": [0, 7, 0, 8], "text": "K7", "from_t": 100_000_000u64, "to_t": 200_000_000u64},
        {"rect": [0, 9, 0, 10], "text": "Q2", "from_t": 50_000_000u64, "to_t": 250_000_000u64}
    ]);
    let resp = diff(&["beacon ....", "x"], &["beacon ....", "y"], 12, "objects", json!({"transients": t}));
    assert_eq!(
        texts(&resp, "transient"),
        vec![
            "transient text r0 c0-10 \"beacon K7Q2\" shown from 100.000 ms to 200.000 ms (100.000 ms); no longer shown; now \"beacon ....\"; reconstructed from the supplied intermediate state r0 c7-8 \"K7\" (now back to the baseline) and the object's other cells, which had no significant change then",
            "transient r0 c9-10 \"Q2\" shown from 50.000 ms to 250.000 ms (200.000 ms); no longer shown; now \"..\"; now back to the baseline; part of text r0 c0-10 now \"beacon ....\"",
        ]
    );
    assert_eq!(items(&resp).iter().filter(|i| i.2 == "transient").map(|i| i.1.unwrap()).collect::<Vec<_>>(), vec![[0, 0, 0, 10], [0, 9, 0, 10]]);
    let ablation = run(&cfg_h("supplied"), &req(false, Some(&frame(&["beacon ....", "x"], 12)), &frame(&["beacon ....", "y"], 12), json!({"transients": t}))).unwrap();
    assert!(texts(&ablation, "transient")[0].starts_with("transient r0 c7-8 \"K7\""));
    // Many transients are all offered; composition does not apply the delivery budget.
    let many: Vec<Value> = (0..256u64).map(|i| json!({"rect": [0, 9, 0, 11], "text": format!("{i:03}"), "from_t": i * 1000, "to_t": i * 1000 + 500})).collect();
    let resp = diff(&["kestrel  RUN"], &["kestrel  RDY"], 14, "objects", json!({"transients": many}));
    assert_eq!(texts(&resp, "transient").len(), 256);
}

#[test]
fn motion_items_and_unchanged_geometry() {
    let anim = json!([{"rect": [0, 14, 0, 14], "rate_hz": 12.5, "since_t": 80_000_000u64}]);
    let resp = diff(&["kestrel  RUN  ⣾"], &["kestrel  RUN  ⣽"], 16, "objects", json!({"animations": anim, "significant": []}));
    assert_eq!(items(&resp).into_iter().map(|i| i.0).collect::<Vec<_>>(), vec!["motion r0 c14 ongoing animation at 12.5 changes/s since 80.000 ms; now \"⣽\""]);
    // Object ids and boundaries that change without a significant change produce nothing.
    let b = frame(&["kestrel RUN"], 12);
    let mut c = b.clone();
    c["objects"] = json!([{"id": 7, "kind": "text", "rect": [0, 0, 0, 11], "text": "kestrel RUN", "parent": null}]);
    let resp = run(&cfg("rowgap", "objects", "cells"), &req(false, Some(&b), &c, json!({}))).unwrap();
    assert!(items(&resp).is_empty(), "{resp}");
}

#[test]
fn long_diff_items_split_by_columns_within_the_limit() {
    let b = "𝐀".repeat(300);
    let c = "𝐁".repeat(300);
    let base = manual(vec![b.chars().map(|x| x.to_string()).collect()], Some(json!([])));
    let cur = manual(vec![c.chars().map(|x| x.to_string()).collect()], Some(json!([])));
    let resp = run(&cfg("rowgap", "objects", "cells"), &req(false, Some(&base), &cur, json!({}))).unwrap();
    let list = items(&resp);
    assert!(list.len() >= 2 && list.iter().all(|i| i.0.len() <= 2000), "{}", list.len());
    let mut next = 0;
    for (_, rect, _) in &list {
        let q = rect.unwrap();
        assert_eq!(q[1], next);
        next = q[3] + 1;
    }
    assert_eq!(next, 300);
}

#[test]
fn null_baseline_diff_and_keyframe_with_baseline_notes() {
    let cur = frame(&["kestrel  RDY", "", "new"], 14);
    let resp = run(&cfg("rowgap", "objects", "cells"), &req(false, None, &cur, json!({}))).unwrap();
    harness_ok(&cur, &resp, 16000).unwrap();
    assert!(texts(&resp, "other")[0].starts_with("other: no baseline was supplied"));
    let base = frame(&["kestrel  RUN", "\x1b[7mx\x1b[0m", ""], 14);
    let base_x = frame(&["kestrel  RUN", "", ""], 14);
    let resp = run(&cfg("rowgap", "objects", "cells"), &req(true, Some(&base_x), &cur, json!({}))).unwrap();
    harness_ok(&cur, &resp, 16000).unwrap();
    assert_eq!(texts(&resp, "gone"), vec!["gone text r0 c9-11 \"RUN\" (baseline, no longer shown); now \"RDY\""]);
    assert_eq!(texts(&resp, "other"), vec!["other: changed since previous delivery r2 c0-2 \"new\"; baseline blank"]);
    let _ = base;
    // A baseline of another size (resize without a fresh prime): outside cells count as blank.
    let small = frame(&["kestrel"], 8);
    let big = frame(&["kestrel  RDY", "two"], 14);
    let resp = run(&cfg("rowgap", "objects", "cells"), &req(false, Some(&small), &big, json!({"significant": [[0, 9, 0, 11], [1, 0, 1, 2]]}))).unwrap();
    assert_eq!(
        items(&resp).into_iter().map(|i| i.0).collect::<Vec<_>>(),
        vec![
            "current text r0 c9-11 \"RDY\"; baseline blank",
            "current text r1 c0-2 \"two\"; baseline blank",
            "other: the baseline grid is 8x1 and the current grid is 14x2; cells outside the baseline count as blank",
        ]
    );
}
