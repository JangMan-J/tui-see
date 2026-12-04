//! Protocol subprocess tests: the Cargo-built executable answers direct compose requests
//! built from the development recordings, twice, byte for byte. Keyframe responses are checked with
//! the harness's own `check_keyframe`. Outputs go to `reports/direct/`.
//!
//! This is compose-unit evidence (direct requests, harness-style transients from consecutive frames,
//! null separate), not live watch evidence.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tui_see::screen::{Cell, Screen};
use tui_trial::watch::engine::{check_keyframe, sig, Item};

/// Lanes: (label, directory relative to this crate). `original` is the missing-object
/// robustness lane; `enriched-v2` and `public-objects` are Team B's public object-complete copies
/// (manifests in their directories). Every `*.frames.ndjson` in each directory is used.
const LANES: [(&str, &str); 3] = [
    ("original", "../../../tests/data/corpus"),
    ("enriched-v2", "tests/data/enriched-v2"),
    ("public-objects", "tests/data/public-objects"),
];
/// (label, repair, group, missing, history)
const VARIANTS: [(&str, &str, &str, &str, &str); 6] = [
    ("rowgap-objects", "rowgap", "objects", "cells", "object"),
    ("cluster-objects", "cluster", "objects", "cells", "object"),
    ("rowgap-cells", "rowgap", "cells", "cells", "object"),
    ("rowgap-objects-supplied", "rowgap", "objects", "cells", "supplied"),
    ("none-objects", "none", "objects", "cells", "object"),
    ("rowgap-objects-missing-error", "rowgap", "objects", "error", "object"),
];
/// A delivery every STEP frames at most (fewer for short recordings).
const STEP: usize = 5;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_objects"))
}

/// The frame as an entrant requesting cells and objects sees it.
fn view(v: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for k in ["seq", "t", "cols", "rows", "cursor", "cells", "styles", "style_table", "objects"] {
        if let Some(x) = v.get(k) {
            out.insert(k.into(), x.clone());
        }
    }
    Value::Object(out)
}

enum Event {
    Frame(Value),
    Reset(Value),
}

fn load(path: &std::path::Path) -> (Value, Vec<Event>) {
    let text = std::fs::read_to_string(path).unwrap();
    let mut header = Value::Null;
    let mut events = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).unwrap();
        match v["type"].as_str() {
            Some("header") => header = v,
            Some("frame") => events.push(Event::Frame(v)),
            Some("reset") => events.push(Event::Reset(v)),
            other => panic!("{}: unknown line type {other:?}", path.display()),
        }
    }
    (header, events)
}

/// Harness-style pending history (spec section 5 step 3, every changed cell significant): the
/// significant rects and the merged transients between `frames[a]` and `frames[b]`.
fn history(screens: &[Screen], frames: &[Value], a: usize, b: usize) -> (Vec<[usize; 4]>, Vec<Value>) {
    let base = &screens[a];
    let mut states: BTreeMap<(usize, usize), Vec<(Cell, u64)>> = BTreeMap::new();
    for k in a + 1..=b {
        let s = &screens[k];
        let t = frames[k]["t"].as_u64().unwrap();
        for r in 0..s.rows {
            for c in 0..s.cols {
                let cur = sig(s.at(r, c));
                let base_c = sig(base.at(r, c));
                let e = states.entry((r, c)).or_default();
                let last = e.last().map(|x| x.0.clone()).unwrap_or(base_c);
                if cur != last {
                    e.push((cur, t));
                }
            }
        }
    }
    let cur = &screens[b];
    let mut sig_rects: Vec<[usize; 4]> = Vec::new();
    let mut runs: HashMap<(usize, u64, u64), Vec<(usize, String)>> = HashMap::new();
    for (&(r, c), st) in &states {
        if st.is_empty() {
            continue;
        }
        if sig(cur.at(r, c)) != sig(base.at(r, c)) {
            match sig_rects.last_mut() {
                Some(q) if q[0] == r && q[3] + 1 == c => q[3] = c,
                _ => sig_rects.push([r, c, r, c]),
            }
        }
        let now = &st.last().unwrap().0;
        for i in 0..st.len() - 1 {
            if &st[i].0 != now {
                runs.entry((r, st[i].1, st[i + 1].1)).or_default().push((c, if st[i].0.ch.is_empty() { " ".into() } else { st[i].0.ch.clone() }));
            }
        }
    }
    let mut out = Vec::new();
    for ((r, from, to), mut cols) in runs {
        cols.sort();
        let mut i = 0;
        while i < cols.len() {
            let mut j = i;
            let mut text = cols[i].1.clone();
            while j + 1 < cols.len() && cols[j + 1].0 == cols[j].0 + 1 {
                j += 1;
                text.push_str(&cols[j].1);
            }
            out.push(([r, cols[i].0, r, cols[j].0], text, from, to));
            i = j + 1;
        }
    }
    out.sort_by_key(|x| (x.2, x.3, x.0));
    (sig_rects, out.into_iter().map(|(rect, text, from, to)| json!({"rect": rect, "text": text, "from_t": from, "to_t": to})).collect())
}

fn budget(f: &Value, keyframe: bool) -> usize {
    let (cols, rows) = (f["cols"].as_u64().unwrap() as usize, f["rows"].as_u64().unwrap() as usize);
    if keyframe { 16_000.max(4 * cols * rows + 64 * rows) } else { 4000 }
}

/// Requests after `hello`: `reset start` and `prime`, then per epoch a keyframe and a diff request
/// per simulated delivery (every STEP frames); recorded resets become `reset` + `prime`, and the
/// prime frame is the next baseline with a forced keyframe, as in the engine. The very first
/// delivery uses a null baseline (spec 6.5). Two malformed lines end the stream.
fn requests(path: &std::path::Path) -> (Value, Vec<String>) {
    let (header, events) = load(path);
    let mut out = vec![json!({"type": "reset", "t": 0, "reason": "start", "cols": header["cols"], "rows": header["rows"]}).to_string()];
    // Split into epochs of frames.
    let mut epochs: Vec<(Option<Value>, Vec<Value>)> = vec![(None, Vec::new())];
    for e in events {
        match e {
            Event::Frame(f) => epochs.last_mut().unwrap().1.push(f),
            Event::Reset(r) => epochs.push((Some(r), Vec::new())),
        }
    }
    for (k, (reset, frames)) in epochs.into_iter().enumerate() {
        if let Some(r) = reset {
            out.push(json!({"type": "reset", "t": r["t"], "reason": r["reason"], "cols": r["cols"], "rows": r["rows"]}).to_string());
        }
        if frames.is_empty() {
            continue;
        }
        out.push(json!({"type": "prime", "frame": view(&frames[0])}).to_string());
        let screens: Vec<Screen> = frames.iter().map(|f| Screen::from_frame_json(f).unwrap()).collect();
        if k == 0 {
            // The first delivery of the run: no baseline, the whole first screen (spec 6.5).
            out.push(
                json!({"type": "compose", "t": frames[0]["t"], "keyframe": true, "budget_bytes": budget(&frames[0], true),
                    "baseline": null, "current": view(&frames[0]), "significant": [], "transients": [], "transients_dropped": 0,
                    "animations": [], "focus": null, "settled": true, "since_baseline_ns": 0, "frames_folded": 0})
                .to_string(),
            );
        }
        if frames.len() == 1 {
            continue;
        }
        // Later deliveries diff against the previous one; after a reset the prime frame is the
        // baseline and the first delivery is a forced keyframe, as in the engine.
        let step = ((frames.len() - 1) / 4).clamp(1, STEP);
        let mut base: Option<usize> = Some(0);
        let mut forced = k > 0;
        let mut b = step.min(frames.len() - 1);
        loop {
            let (sig_rects, transients) = match base {
                Some(a) => history(&screens, &frames, a, b),
                None => (Vec::new(), Vec::new()),
            };
            let t = frames[b]["t"].as_u64().unwrap();
            for keyframe in [true, false] {
                if forced && !keyframe {
                    continue;
                }
                out.push(
                    json!({"type": "compose", "t": t, "keyframe": keyframe, "budget_bytes": budget(&frames[b], keyframe),
                        "baseline": base.map(|a| view(&frames[a])), "current": view(&frames[b]),
                        "significant": sig_rects, "transients": transients, "transients_dropped": 0,
                        "animations": [], "focus": null, "settled": true,
                        "since_baseline_ns": t - base.map_or(0, |a| frames[a]["t"].as_u64().unwrap()), "frames_folded": b - base.unwrap_or(0)})
                    .to_string(),
                );
            }
            forced = false;
            base = Some(b);
            if b + 1 >= frames.len() {
                break;
            }
            b = (b + step).min(frames.len() - 1);
        }
        // Whole-epoch window: one diff and one keyframe from the epoch's first frame to its last,
        // so every intermediate state (replaced or reverted) reaches compose as a transient.
        let last = frames.len() - 1;
        if last >= 2 {
            let (sig_rects, transients) = history(&screens, &frames, 0, last);
            let t = frames[last]["t"].as_u64().unwrap();
            for keyframe in [false, true] {
                out.push(
                    json!({"type": "compose", "t": t, "keyframe": keyframe, "budget_bytes": budget(&frames[last], keyframe),
                        "baseline": view(&frames[0]), "current": view(&frames[last]),
                        "significant": sig_rects, "transients": transients, "transients_dropped": 0,
                        "animations": [], "focus": null, "settled": true,
                        "since_baseline_ns": t - frames[0]["t"].as_u64().unwrap(), "frames_folded": last})
                    .to_string(),
                );
            }
        }
    }
    out.push(json!({"type": "mystery"}).to_string());
    out.push("{not json".to_string());
    (header, out)
}

fn run_once(hello: &str, lines: &[String]) -> String {
    let mut child = Command::new(exe()).current_dir(root()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = format!("{hello}\n{}\n", lines.join("\n"));
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()).unwrap());
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn direct_requests_are_deterministic_valid_and_recorded() {
    let dir = root().join("reports/direct");
    std::fs::create_dir_all(&dir).unwrap();
    let mut summary = serde_json::Map::new();
    let ws = root();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for (lane, rel) in LANES {
        let mut names: Vec<PathBuf> = std::fs::read_dir(ws.join(rel)).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().ends_with(".frames.ndjson")).collect();
        names.sort();
        for p in names {
            let stem = p.file_name().unwrap().to_string_lossy().trim_end_matches(".frames.ndjson").to_string();
            files.push((format!("{lane}/{stem}"), p));
        }
    }
    assert_eq!(files.len(), 7 + 7 + 24);
    for (name, path) in &files {
        let (header, lines) = requests(path);
        let name = name.as_str();
        std::fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
        std::fs::write(dir.join(format!("{name}.requests.ndjson")), lines.join("\n") + "\n").unwrap();
        for (variant, repair, group, missing, history) in VARIANTS {
            let hello = json!({"type": "hello", "protocol": 2, "slot": "compose", "name": "objects",
                "params": {"repair": repair, "group": group, "missing": missing, "history": history}, "seed": 1, "mode": "replay",
                "source": "cells", "pane": "terminal_0", "cols": header["cols"], "rows": header["rows"], "theme": header["theme"],
                "scratch_dir": dir.join("scratch"), "limits": {"ready_ms": 60000, "call_ms": 2000, "budget_bytes": 4000, "keyframe_budget_bytes": 16000, "min_delivery_ms": 200}})
            .to_string();
            let first = run_once(&hello, &lines);
            let second = run_once(&hello, &lines);
            assert_eq!(first, second, "{name} {variant}: two runs differ");
            std::fs::write(dir.join(format!("{name}.{variant}.responses.ndjson")), &first).unwrap();
            let resp: Vec<Value> = first.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            assert_eq!(resp.len(), lines.len() + 1, "{name} {variant}: one response per request");
            assert_eq!(resp[0]["type"], "ready");
            assert_eq!(resp[resp.len() - 2]["type"], "error");
            assert_eq!(resp[resp.len() - 1]["type"], "error");
            let mut stats = BTreeMap::<String, u64>::new();
            for (req_line, r) in lines.iter().zip(&resp[1..]).take(lines.len() - 2) {
                let req: Value = serde_json::from_str(req_line).unwrap();
                if req["type"] != "compose" {
                    assert_eq!(r["type"], "ok", "{name} {variant}: {req_line:.80}");
                    *stats.entry(format!("{}_requests", req["type"].as_str().unwrap())).or_default() += 1;
                    continue;
                }
                let kf = req["keyframe"].as_bool().unwrap();
                let kind = if kf { "keyframe" } else { "diff" };
                *stats.entry(format!("{kind}_requests")).or_default() += 1;
                let has_objects = req["current"].get("objects").is_some();
                if r["type"] == "error" {
                    *stats.entry(format!("{kind}_errors")).or_default() += 1;
                    assert!(missing == "error" && !has_objects, "{name} {variant}: unexpected error {r}");
                    continue;
                }
                assert_eq!(r["type"], "composed", "{name} {variant}");
                let items: Vec<Item> = r["items"].as_array().unwrap().iter().map(|i| Item { text: i["text"].as_str().unwrap().into(), rect: serde_json::from_value(i["rect"].clone()).unwrap(), state: i["state"].as_str().unwrap().into() }).collect();
                let supplied = req["transients"].as_array().unwrap().len() as u64;
                let offered = items.iter().filter(|i| i.state == "transient").count() as u64;
                assert!(offered >= supplied, "{name} {variant}: {offered} transient items for {supplied} transients");
                *stats.entry(format!("{kind}_transients_supplied")).or_default() += supplied;
                *stats.entry(format!("{kind}_transient_items")).or_default() += offered;
                for i in &items {
                    assert!(i.text.len() <= 2000);
                    *stats.entry(format!("{kind}_items_{}", i.state)).or_default() += 1;
                    *stats.entry(format!("{kind}_bytes_{}", i.state)).or_default() += i.text.len() as u64;
                }
                *stats.entry(format!("{kind}_bytes_total")).or_default() += items.iter().map(|i| i.text.len() as u64 + 1).sum::<u64>().saturating_sub(1);
                if kf {
                    let screen = Screen::from_frame_json(&req["current"]).unwrap();
                    let ok = check_keyframe(&screen, &items);
                    if repair == "none" {
                        *stats.entry(format!("keyframe_check_failures{}", if ok.is_err() { "" } else { "_none" })).or_default() += 1;
                    } else {
                        ok.unwrap_or_else(|e| panic!("{name} {variant}: {e}"));
                    }
                    let cur: Vec<usize> = items.iter().filter(|i| i.state == "current").map(|i| i.text.len()).collect();
                    let total = cur.iter().sum::<usize>() + cur.len().saturating_sub(1);
                    assert!(total as u64 <= req["budget_bytes"].as_u64().unwrap());
                }
            }
            summary.insert(format!("{name}/{variant}"), json!(stats));
        }
    }
    std::fs::write(dir.join("summary.json"), serde_json::to_string_pretty(&summary).unwrap() + "\n").unwrap();
}

#[test]
fn infeasible_keyframe_answers_error_and_the_process_continues() {
    let mut g = String::from("a");
    g.extend(std::iter::repeat_n('\u{301}', 1050));
    let frame = json!({"seq": 1, "t": 5, "cols": 3, "rows": 1, "cursor": null, "cells": [[g, " ", "b"]], "styles": [[[0, 3, 0]]],
        "style_table": [{"fg": "#cccccc", "bg": "#1c1c1e", "bold": false, "dim": false, "underline": false}], "objects": []});
    let bad = json!({"type": "compose", "t": 5, "keyframe": true, "budget_bytes": 16000, "baseline": null, "current": frame, "significant": [], "transients": [], "transients_dropped": 0, "animations": []});
    let mut ok_frame = frame.clone();
    ok_frame["cells"] = json!([["a", " ", "b"]]);
    let good = json!({"type": "compose", "t": 6, "keyframe": true, "budget_bytes": 16000, "baseline": null, "current": ok_frame, "significant": [], "transients": [], "transients_dropped": 0, "animations": [], "unknown_future_field": 1});
    let hello = json!({"type": "hello", "protocol": 2, "params": {}, "theme": {"fg": "#cccccc", "bg": "#1c1c1e"}}).to_string();
    let out = run_once(&hello, &[bad.to_string(), good.to_string()]);
    let resp: Vec<Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(resp[1]["type"], "error");
    assert!(resp[1]["message"].as_str().unwrap().starts_with("contract infeasible: keyframe run r0 c0-0 is 2101 bytes"));
    assert_eq!(resp[2], json!({"type": "composed", "image": null, "items": [{"rect": [0, 0, 0, 2], "state": "current", "text": "current cells r0 c0-2 \"a b\""}]}));
}

/// Team B's public boundary probes (separate boundary lane): each first frame as a keyframe must
/// get an explicit contract-infeasibility error, never truncated items.
#[test]
fn public_boundary_probes_are_explicit_errors() {
    let dir = root().join("tests/data/boundary");
    let out_dir = root().join("reports/boundary");
    std::fs::create_dir_all(&out_dir).unwrap();
    for name in ["indivisible-run", "single-grapheme"] {
        let (_, events) = load(&dir.join(format!("{name}.frames.ndjson")));
        let Some(Event::Frame(f)) = events.into_iter().next() else { panic!("{name}: no frame") };
        let req = json!({"type": "compose", "t": f["t"], "keyframe": true, "budget_bytes": budget(&f, true), "baseline": null, "current": view(&f),
            "significant": [], "transients": [], "transients_dropped": 0, "animations": []});
        let hello = json!({"type": "hello", "protocol": 2, "params": {}, "theme": {"fg": "#cccccc", "bg": "#1c1c1e"}}).to_string();
        let out = run_once(&hello, &[req.to_string()]);
        assert_eq!(out, run_once(&hello, &[req.to_string()]));
        std::fs::write(out_dir.join(format!("{name}.responses.ndjson")), &out).unwrap();
        let resp: Value = serde_json::from_str(out.lines().nth(1).unwrap()).unwrap();
        assert_eq!(resp["type"], "error", "{name}: {resp}");
        assert!(resp["message"].as_str().unwrap().starts_with("contract infeasible: keyframe run r0 "), "{name}: {resp}");
    }
}
