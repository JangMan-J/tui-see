//! Replay a frames file (the 002 NDJSON format) through an engine under a virtual clock.

use std::io::BufRead;
use std::path::Path;

use serde_json::Value;

use tui_see::screen::Screen;
use crate::watch::engine::{Engine, Frame, Slots};

pub struct Recording {
    pub header: Value,
    pub name: String,
    pub cols: usize,
    pub rows: usize,
    pub theme: Value,
    /// Frames and resets in file order.
    pub events: Vec<Event>,
}

pub enum Event {
    Frame(Frame),
    Reset { t: u64, reason: String, cols: usize, rows: usize },
}

impl Recording {
    pub fn load(path: &Path) -> Result<Recording, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut header = None;
        let mut events = Vec::new();
        for (i, line) in std::io::BufReader::new(file).lines().enumerate() {
            let line = line.map_err(|e| e.to_string())?;
            if line.trim().is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(&line).map_err(|e| format!("{}:{}: {e}", path.display(), i + 1))?;
            match v.get("type").and_then(Value::as_str) {
                Some("header") => header = Some(v),
                Some("reset") => events.push(Event::Reset {
                    t: v["t"].as_u64().unwrap_or(0),
                    reason: v["reason"].as_str().unwrap_or("gap").to_string(),
                    cols: v["cols"].as_u64().unwrap_or(0) as usize,
                    rows: v["rows"].as_u64().unwrap_or(0) as usize,
                }),
                Some("frame") => {
                    let screen = Screen::from_frame_json(&v).map_err(|e| format!("{}:{}: {e}", path.display(), i + 1))?;
                    events.push(Event::Frame(Frame { seq: v["seq"].as_u64().unwrap_or(0), t: v["t"].as_u64().unwrap_or(0), screen, json: v }));
                }
                other => return Err(format!("{}:{}: unknown line type {other:?}", path.display(), i + 1)),
            }
        }
        let header = header.ok_or_else(|| format!("{}: no header line", path.display()))?;
        Ok(Recording {
            name: header["name"].as_str().unwrap_or("recording").to_string(),
            cols: header["cols"].as_u64().unwrap_or(0) as usize,
            rows: header["rows"].as_u64().unwrap_or(0) as usize,
            theme: header.get("theme").cloned().unwrap_or(serde_json::json!({"fg": "#cccccc", "bg": "#1c1c1e"})),
            events,
            header,
        })
    }

    pub fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.events.iter().filter_map(|e| if let Event::Frame(f) = e { Some(f) } else { None })
    }
}

/// Wakes keep firing this long after the last frame.
pub const HORIZON_NS: u64 = 10_000_000_000;

/// Run one recording through one combination. Returns the engine with its deliveries and entrants.
pub fn run(rec: &Recording, slots: Slots, seed: u64) -> Result<Engine, String> {
    let mut engine = Engine::new(slots, "terminal_0", rec.theme.clone(), seed, "replay", rec.cols, rec.rows);
    engine.start("cells")?;
    let mut t_end = 0;
    let mut need_prime = true;
    let mut first = true;
    for ev in &rec.events {
        match ev {
            Event::Reset { t, reason, cols, rows } => {
                engine.run_wakes_before(*t);
                engine.reset(*t, reason, *cols, *rows);
                need_prime = true;
                first = false;
            }
            Event::Frame(f) => {
                if first {
                    engine.reset(f.t, "start", f.screen.cols, f.screen.rows);
                    first = false;
                }
                if need_prime {
                    engine.prime(f.clone());
                    need_prime = false;
                } else {
                    engine.frame(f.clone());
                }
                t_end = f.t;
            }
        }
    }
    engine.finish(t_end, HORIZON_NS);
    Ok(engine)
}

/// Per-run facts, before any oracle scoring.
pub fn report(rec: &Recording, engine: &Engine) -> Value {
    let ds = &engine.deliveries;
    let ts: Vec<u64> = ds.iter().map(|d| d.t).collect();
    let peak = ts.iter().map(|&t0| ts.iter().filter(|&&u| t0 <= u && u < t0 + 1_000_000_000).count()).max().unwrap_or(0);
    let entrants: Vec<Value> = engine.slots.all().iter().map(|e| {
        let (p50, max) = e.response_stats_ms();
        serde_json::json!({"slot": e.slot, "name": e.label(), "violations": e.violations, "response_ms": {"p50": p50, "max": max}, "requests": e.response_ns.len()})
    }).collect();
    serde_json::json!({
        "recording": rec.name, "frames": rec.frames().count(), "cols": rec.cols, "rows": rec.rows,
        "combo": engine.slots.label(),
        "deliveries": ds.len(),
        "deliveries_at_floor": ds.iter().filter(|d| d.at_floor).count(),
        "deliveries_deferred_by_floor": engine.deferred,
        "peak_deliveries_per_s": peak,
        "keyframes": ds.iter().filter(|d| d.keyframe).count(),
        "settled": ds.iter().filter(|d| d.settled).count(),
        "without_pending": ds.iter().filter(|d| d.pending.cells == 0 && d.pending.transients == 0).count(),
        "bytes": ds.iter().map(|d| d.bytes).sum::<usize>(),
        "image_bytes": ds.iter().map(|d| d.image_bytes).sum::<u64>(),
        "violations": engine.slots.violations() + engine.cap_violations.len(),
        "cap_violations": engine.cap_violations.len(),
        "entrants": entrants,
        "deliveries_detail": ds,
    })
}

pub fn summary(r: &Value) -> String {
    format!(
        "{} on {} ({} frames): violations={}\n  deliveries={} (peak {}/s, {} at floor, {} deferred) keyframes={} settled={} without_pending={} bytes={}",
        r["combo"], r["recording"], r["frames"], r["violations"], r["deliveries"], r["peak_deliveries_per_s"], r["deliveries_at_floor"],
        r["deliveries_deferred_by_floor"], r["keyframes"], r["settled"], r["without_pending"], r["bytes"]
    )
}
