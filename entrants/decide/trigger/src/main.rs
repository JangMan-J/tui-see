//! `decide` entrant `trigger` for tuisee watch (protocol 2).
//!
//! Deliver when delivery is allowed and any of these holds:
//!   1. the latest frame had no significant change, or the trigger is `wake`  -> settled
//!   2. `cap_ms` has passed since `pending.first_t`                           -> unsettled
//!   3. every cell still differing from the baseline lies in an animation rect -> settled
//! Otherwise hold with a wake at `pending.first_t + cap_ms`.
//! A delivery that would land before the rate floor is held with a wake at the floor instead.

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, Write};

const MS: i64 = 1_000_000;
/// Harness cap (spec 6.3): pending changes must be delivered before 5 s after `pending.first_t`.
const HARNESS_CAP_NS: i64 = 5_000 * MS;
const HISTORY: usize = 64;

/// One frame reduced to per-cell (grapheme, interned style) keys.
struct Grid {
    seq: i64,
    t: i64,
    rows: usize,
    cols: usize,
    cells: Vec<(String, u32)>,
}

struct State {
    cap_ns: i64,
    floor_ns: i64,
    styles: HashMap<String, u32>,
    baseline: Option<Grid>,
    history: VecDeque<Grid>,
    deliveries: i64,
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64()
}

impl State {
    fn style_id(&mut self, style: &Value) -> u32 {
        // serde_json maps are key-sorted, so this string is a canonical form of the resolved style.
        let key = style.to_string();
        let next = self.styles.len() as u32;
        *self.styles.entry(key).or_insert(next)
    }

    /// Parse a frame's cells and styles; None when the frame carries no cells (image sources).
    fn grid(&mut self, f: &Value) -> Option<Grid> {
        let rows = f.get("rows").and_then(int)? as usize;
        let cols = f.get("cols").and_then(int)? as usize;
        let cells = f.get("cells")?.as_array()?;
        let table: Vec<u32> = match f.get("style_table").and_then(Value::as_array) {
            Some(t) => t.iter().map(|s| self.style_id(s)).collect(),
            None => Vec::new(),
        };
        let mut out = vec![(" ".to_string(), u32::MAX); rows * cols];
        for (r, row) in cells.iter().take(rows).enumerate() {
            if let Some(row) = row.as_array() {
                for (c, ch) in row.iter().take(cols).enumerate() {
                    out[r * cols + c].0 = ch.as_str().unwrap_or(" ").to_string();
                }
            }
        }
        if let Some(styles) = f.get("styles").and_then(Value::as_array) {
            for (r, runs) in styles.iter().take(rows).enumerate() {
                for run in runs.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let (Some(start), Some(len), Some(idx)) = (
                        run.get(0).and_then(int),
                        run.get(1).and_then(int),
                        run.get(2).and_then(int),
                    ) else {
                        continue;
                    };
                    let id = table.get(idx as usize).copied().unwrap_or(u32::MAX);
                    let (start, end) = (start.max(0) as usize, (start + len).max(0) as usize);
                    for c in start..end.min(cols) {
                        out[r * cols + c].1 = id;
                    }
                }
            }
        }
        Some(Grid {
            seq: f.get("seq").and_then(int).unwrap_or(-1),
            t: f.get("t").and_then(int).unwrap_or(-1),
            rows,
            cols,
            cells: out,
        })
    }

    fn remember(&mut self, g: Grid) {
        if self.history.back().is_some_and(|h| h.seq == g.seq && h.t == g.t) {
            return; // wakes repeat the latest frame
        }
        self.history.push_back(g);
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
    }

    /// After a delivery the baseline is the frame current at `baseline_t`.
    fn adopt_baseline(&mut self, baseline_t: i64) {
        let pos = self.history.iter().rposition(|g| g.t <= baseline_t);
        self.baseline = pos.map(|i| {
            let g = &self.history[i];
            Grid { seq: g.seq, t: g.t, rows: g.rows, cols: g.cols, cells: g.cells.clone() }
        });
        if let Some(i) = pos {
            self.history.drain(..i);
        }
    }

    /// Condition 3: some cell differs from the baseline, and every differing cell lies inside an
    /// animation rect. False when the entrant has no cell view to check against.
    fn motion_only(&self, animations: &[Value]) -> bool {
        let (Some(base), Some(cur)) = (&self.baseline, self.history.back()) else {
            return false;
        };
        if animations.is_empty() || base.rows != cur.rows || base.cols != cur.cols {
            return false;
        }
        let rects: Vec<[i64; 4]> = animations
            .iter()
            .filter_map(|a| {
                let r = a.get("rect")?.as_array()?;
                Some([int(r.get(0)?)?, int(r.get(1)?)?, int(r.get(2)?)?, int(r.get(3)?)?])
            })
            .collect();
        let mut any = false;
        for (i, (b, c)) in base.cells.iter().zip(&cur.cells).enumerate() {
            if b == c {
                continue;
            }
            any = true;
            let (r, col) = ((i / cur.cols) as i64, (i % cur.cols) as i64);
            if !rects.iter().any(|q| q[0] <= r && r <= q[2] && q[1] <= col && col <= q[3]) {
                return false;
            }
        }
        any
    }

    fn decide(&mut self, req: &Value) -> String {
        let t = req.get("t").and_then(int).unwrap_or(0);
        let wake = req.get("trigger").and_then(Value::as_str) == Some("wake");
        let pending = req.get("pending").cloned().unwrap_or(Value::Null);
        let p_cells = pending.get("cells").and_then(int).unwrap_or(0);
        let p_trans = pending.get("transients").and_then(int).unwrap_or(0);
        let first_t = pending.get("first_t").and_then(int);
        let baseline_t = req.get("baseline_t").and_then(int).unwrap_or(0);
        let deliveries = req.get("deliveries").and_then(int).unwrap_or(0);
        let anim_changed = req.get("animations_changed").and_then(Value::as_bool).unwrap_or(false);
        let empty = Vec::new();
        let animations = req.get("animations").and_then(Value::as_array).unwrap_or(&empty);

        if let Some(g) = req.get("frame").and_then(|f| self.grid(f)) {
            self.remember(g);
        }
        if deliveries != self.deliveries {
            self.deliveries = deliveries;
            self.adopt_baseline(baseline_t);
        }

        if !(p_cells > 0 || p_trans > 0 || anim_changed) {
            return hold(None);
        }
        let last_of = |k: &str| {
            req.get(k).and_then(Value::as_array).and_then(|a| a.last()).and_then(int)
        };
        let latest_frame = last_of("recent_frames_t");
        let quiet = latest_frame.is_none() || last_of("recent_changes_t") != latest_frame;
        let deadline = first_t.map(|f| f + self.cap_ns.min(HARNESS_CAP_NS - MS));

        let verdict = if quiet {
            Some((true, "quiet: latest frame had no significant change".to_string()))
        } else if wake {
            Some((true, "quiet: no frame since the last change".to_string()))
        } else if p_cells > 0 && self.motion_only(animations) {
            Some((true, "motion only: every remaining change is in an animation".to_string()))
        } else if deadline.is_some_and(|d| t >= d) {
            Some((false, format!("cap {} ms", self.cap_ns / MS)))
        } else {
            None
        };
        match verdict {
            Some((settled, reason)) => {
                let floor = baseline_t + self.floor_ns;
                if t < floor {
                    hold(Some(floor))
                } else {
                    format!(
                        "{{\"type\":\"deliver\",\"settled\":{},\"reason\":{}}}",
                        settled,
                        Value::String(reason)
                    )
                }
            }
            None => hold(deadline.filter(|&d| d > t)),
        }
    }
}

fn hold(wake_t: Option<i64>) -> String {
    match wake_t {
        Some(w) => format!("{{\"type\":\"hold\",\"wake_t\":{}}}", w),
        None => "{\"type\":\"hold\",\"wake_t\":null}".to_string(),
    }
}

fn error(msg: &str) -> String {
    format!("{{\"type\":\"error\",\"message\":{}}}", Value::String(msg.to_string()))
}

fn main() {
    let mut st = State {
        cap_ns: 150 * MS,
        floor_ns: 200 * MS,
        styles: HashMap::new(),
        baseline: None,
        history: VecDeque::new(),
        deliveries: 0,
    };
    let stdin = io::stdin();
    let mut out = io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Err(e) => error(&format!("bad JSON: {e}")),
            Ok(req) => match req.get("type").and_then(Value::as_str).unwrap_or("") {
                "hello" => {
                    if let Some(c) = req.pointer("/params/cap_ms").and_then(int) {
                        st.cap_ns = c.max(1) * MS;
                    }
                    if let Some(f) = req.pointer("/limits/min_delivery_ms").and_then(int) {
                        st.floor_ns = f.max(0) * MS;
                    }
                    "{\"type\":\"ready\"}".to_string()
                }
                "reset" => {
                    st.baseline = None;
                    st.history.clear();
                    "{\"type\":\"ok\"}".to_string()
                }
                "prime" => {
                    if let Some(g) = req.get("frame").and_then(|f| st.grid(f)) {
                        st.baseline = Some(Grid {
                            seq: g.seq,
                            t: g.t,
                            rows: g.rows,
                            cols: g.cols,
                            cells: g.cells.clone(),
                        });
                        st.history.clear();
                        st.history.push_back(g);
                    }
                    "{\"type\":\"ok\"}".to_string()
                }
                "decide" => st.decide(&req),
                other => error(&format!("unsupported request type {other:?}")),
            },
        };
        if writeln!(out, "{resp}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
}
