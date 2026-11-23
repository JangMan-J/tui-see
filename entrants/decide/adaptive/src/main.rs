//! tuisee watch `decide` entrant `adaptive` (protocol 2).
//!
//! Quiet/cap rule whose windows double for every consecutive frame interval shorter than `fast_ms`
//! at the end of `recent_frames_t`, and return to base once no frame has arrived for `fast_ms`.
//! Pending cells or transients, or an animation that left the list, make a delivery due.
//! All decisions use request times only; no clock, no randomness, no files.

use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};

const MS: i64 = 1_000_000;
/// Hard ceiling on the effective cap window: stays inside the harness's 5 s cap with 500 ms to spare.
const CAP_CEILING_NS: i64 = 4_500 * MS;
/// Doublings beyond this saturate every window anyway; bounds the shift.
const MAX_DOUBLINGS: u32 = 32;

struct State {
    quiet_ns: i64,
    cap_ns: i64,
    fast_ns: i64,
    floor_ns: i64,
    /// (baseline_t, deliveries) of the last request: a change means a delivery or reset happened.
    epoch: Option<(i64, i64)>,
    prev_anims: Option<BTreeSet<Vec<i64>>>,
    anim_first_t: Option<i64>,
    anim_last_t: Option<i64>,
}

fn int_at(v: &Value, path: &[&str]) -> Option<i64> {
    let mut cur = v;
    for k in path {
        cur = cur.get(*k)?;
    }
    cur.as_i64().or_else(|| cur.as_f64().map(|f| f as i64))
}

impl State {
    fn new() -> Self {
        State {
            quiet_ns: 200 * MS,
            cap_ns: 1_000 * MS,
            fast_ns: 50 * MS,
            floor_ns: 200 * MS,
            epoch: None,
            prev_anims: None,
            anim_first_t: None,
            anim_last_t: None,
        }
    }

    fn hello(&mut self, req: &Value) -> String {
        if let Some(q) = int_at(req, &["params", "quiet_ms"]) {
            self.quiet_ns = q.clamp(0, 5_000) * MS;
        }
        if let Some(c) = int_at(req, &["params", "cap_ms"]) {
            self.cap_ns = c.clamp(10, 5_000) * MS;
        }
        if let Some(f) = int_at(req, &["params", "fast_ms"]) {
            self.fast_ns = f.clamp(1, 1_000) * MS;
        }
        if let Some(m) = int_at(req, &["limits", "min_delivery_ms"]) {
            self.floor_ns = m.max(0) * MS;
        }
        r#"{"type":"ready"}"#.to_string()
    }

    fn reset(&mut self) -> String {
        self.epoch = None;
        self.anim_first_t = None;
        self.anim_last_t = None;
        r#"{"type":"ok"}"#.to_string()
    }

    /// Number of doublings: consecutive frame intervals shorter than `fast_ns`, counted back from the
    /// newest frame; zero once `fast_ns` has passed since the newest frame.
    fn doublings(&self, t: i64, frames: &[i64]) -> (u32, Option<i64>) {
        let Some(&last) = frames.last() else { return (0, None) };
        if t - last >= self.fast_ns {
            return (0, Some(last));
        }
        let n = frames.windows(2).rev().take_while(|w| w[1] - w[0] < self.fast_ns).count() as u32;
        (n.min(MAX_DOUBLINGS), Some(last))
    }

    fn windows(&self, n: u32) -> (i64, i64) {
        let f = 1i64 << n;
        (self.quiet_ns.saturating_mul(f), self.cap_ns.saturating_mul(f).min(CAP_CEILING_NS))
    }

    fn decide(&mut self, req: &Value) -> String {
        let t = int_at(req, &["t"]).unwrap_or(0);
        let p = req.get("pending").cloned().unwrap_or(Value::Null);
        let cells = int_at(&p, &["cells"]).unwrap_or(0);
        let transients = int_at(&p, &["transients"]).unwrap_or(0);
        let first_t = int_at(&p, &["first_t"]);
        let last_t = int_at(&p, &["last_t"]);
        let baseline_t = int_at(req, &["baseline_t"]).unwrap_or(0);
        let deliveries = int_at(req, &["deliveries"]).unwrap_or(0);
        let anim_changed = req.get("animations_changed").and_then(Value::as_bool).unwrap_or(false);
        let frames: Vec<i64> = req
            .get("recent_frames_t")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let anims: BTreeSet<Vec<i64>> = req
            .get("animations")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("rect")?.as_array().map(|r| r.iter().filter_map(Value::as_i64).collect()))
                    .collect()
            })
            .unwrap_or_default();

        // An animation leaving the list (stopped, frozen or replaced) counts as activity, timed by when this
        // entrant saw it. An animation appearing is motion with nothing to read and never triggers a delivery.
        let epoch = (baseline_t, deliveries);
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.anim_first_t = None;
            self.anim_last_t = None;
        }
        if anim_changed {
            let stopped = self.prev_anims.as_ref().is_some_and(|p| p.iter().any(|r| !anims.contains(r)));
            if stopped {
                self.anim_first_t.get_or_insert(t);
                self.anim_last_t = Some(t);
            }
        } else {
            self.anim_first_t = None;
            self.anim_last_t = None;
        }
        self.prev_anims = Some(anims);

        if !(cells > 0 || transients > 0 || self.anim_first_t.is_some()) {
            return r#"{"type":"hold","wake_t":null}"#.to_string();
        }
        let start = [first_t, self.anim_first_t].into_iter().flatten().min().unwrap_or(t);
        let last = [last_t, self.anim_last_t].into_iter().flatten().max().unwrap_or(t);

        let (n, last_frame) = self.doublings(t, &frames);
        let (quiet, cap) = self.windows(n);
        let quiet_hit = t - last >= quiet;
        let cap_hit = t - start >= cap;
        let floor = baseline_t.saturating_add(self.floor_ns);

        if quiet_hit || cap_hit {
            if t < floor {
                return hold(floor.max(t + 1));
            }
            let scale = if n > 0 { format!(", x{} (frames <{} ms apart)", 1u64 << n.min(62), self.fast_ns / MS) } else { String::new() };
            let reason = if quiet_hit {
                format!("quiet {} ms{}", quiet / MS, scale)
            } else {
                format!("cap {} ms{}", cap / MS, scale)
            };
            return format!(
                r#"{{"type":"deliver","settled":{},"reason":{}}}"#,
                quiet_hit,
                Value::String(reason)
            );
        }

        // Earliest time a rule fires if no further frame arrives. Without frames the doubling holds
        // until `fast_ns` after the newest frame, then the base windows apply.
        let deadline = |(q, c): (i64, i64)| last.saturating_add(q).min(start.saturating_add(c));
        let mut next = deadline((quiet, cap));
        if n > 0 {
            let slow = last_frame.unwrap_or(t).saturating_add(self.fast_ns);
            next = next.min(slow.max(deadline(self.windows(0))));
        }
        hold(next.max(floor).max(t + 1))
    }
}

fn hold(wake: i64) -> String {
    format!(r#"{{"type":"hold","wake_t":{}}}"#, wake)
}

fn error(msg: &str) -> String {
    format!(r#"{{"type":"error","message":{}}}"#, Value::String(msg.to_string()))
}

fn main() {
    let stdin = io::stdin();
    let mut out = io::stdout().lock();
    let mut st = State::new();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<Value>(&line) {
            Ok(req) => match req.get("type").and_then(Value::as_str) {
                Some("hello") => st.hello(&req),
                Some("reset") => st.reset(),
                Some("prime") => r#"{"type":"ok"}"#.to_string(),
                Some("decide") => st.decide(&req),
                Some(other) => error(&format!("unsupported request type {other}")),
                None => error("request has no type"),
            },
            Err(e) => error(&format!("invalid JSON: {e}")),
        };
        if writeln!(out, "{resp}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
}
