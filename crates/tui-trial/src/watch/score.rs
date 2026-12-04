//! Scoring against an oracle file (entrant spec section 9; oracle format from review 002).
//!
//! Attribution first: an event that never reached any frame is a source loss and is charged to no
//! entrant. Coverage is judged from delivered items only: their `rect`, `state` and `text`.

use serde::Serialize;
use serde_json::Value;

use tui_see::screen::{Rgb, Screen};
use crate::watch::engine::{Delivery, Frame, Item, Rect};

#[derive(Clone, Debug, Serialize)]
pub struct EventScore {
    pub id: String,
    pub kind: String,
    pub at_t: u64,
    pub reached_frame: bool,
    pub covered_by: Option<usize>,
    pub latency_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Score {
    pub bytes: usize,
    pub tokens_estimate: usize,
    pub image_bytes: u64,
    pub deliveries: usize,
    /// Deliveries that are the first to cover no scripted change or transient.
    pub deliveries_without_scripted: usize,
    pub changes_scripted: usize,
    pub changes_reached: usize,
    pub changes_covered: usize,
    pub changes_missed: Vec<String>,
    pub source_losses: Vec<String>,
    pub restyles_scripted: usize,
    pub restyles_reached: usize,
    pub restyles_covered: usize,
    pub transients_scripted: usize,
    pub transients_reached: usize,
    pub transients_reported: usize,
    pub latency_ms: Latency,
    pub false_settles: usize,
    pub idle_violations: usize,
    pub events: Vec<EventScore>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Latency {
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub max: Option<f64>,
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn rect_of(v: &Value) -> Option<Rect> {
    let a = v.get("rect")?.as_array()?;
    if a.len() != 4 {
        return None;
    }
    Some([a[0].as_u64()? as usize, a[1].as_u64()? as usize, a[2].as_u64()? as usize, a[3].as_u64()? as usize])
}

fn contains(outer: &Rect, inner: &Rect) -> bool {
    outer[0] <= inner[0] && inner[2] <= outer[2] && outer[1] <= inner[1] && inner[3] <= outer[3]
}

/// Expected rows: the event text split on newlines, each trimmed.
fn event_rows(text: &str) -> Vec<String> {
    text.split('\n').map(|s| s.trim().to_string()).collect()
}

/// The frame shows the event text: each expected row appears on its row, starting at the rect's
/// first column (the rect may be narrower than the text; oracles are hand-written).
fn frame_shows_text(screen: &Screen, r: &Rect, text: &str) -> bool {
    event_rows(text).iter().enumerate().all(|(i, w)| {
        let row = r[0] + i;
        if row >= screen.rows {
            return false;
        }
        let shown = collapse(screen.text(row, r[1], screen.cols - 1).trim());
        let want = collapse(w);
        want.is_empty() || shown.contains(&want)
    })
}

fn hex(s: &str) -> Option<Rgb> {
    let n = u32::from_str_radix(s.trim_start_matches('#'), 16).ok()?;
    Some(Rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

fn frame_shows_style(screen: &Screen, r: &Rect, style: &Value) -> bool {
    let Some(obj) = style.as_object() else { return false };
    (r[0]..=r[2]).all(|row| {
        (r[1]..=r[3]).all(|col| {
            if row >= screen.rows || col >= screen.cols {
                return false;
            }
            let c = screen.at(row, col);
            obj.iter().all(|(k, v)| match k.as_str() {
                "fg" => v.as_str().and_then(hex) == Some(c.fg),
                "bg" => v.as_str().and_then(hex) == Some(c.bg),
                "bold" => v.as_bool() == Some(c.bold),
                "dim" => v.as_bool() == Some(c.dim),
                "underline" => v.as_bool() == Some(c.underline),
                _ => true,
            })
        })
    })
}

/// Items of `state` whose rects jointly contain the event rect; for text events, each expected row
/// must appear in the text of an item containing that row's cells.
fn items_cover(items: &[Item], state: &str, r: &Rect, text: Option<&str>) -> bool {
    let with: Vec<&Item> = items.iter().filter(|i| i.state == state && i.rect.is_some()).collect();
    let cell_in = |row: usize, col: usize| with.iter().any(|i| contains(&i.rect.unwrap(), &[row, col, row, col]));
    if !(r[0]..=r[2]).all(|row| (r[1]..=r[3]).all(|col| cell_in(row, col))) {
        return false;
    }
    match text {
        None => true,
        Some(t) => event_rows(t).iter().enumerate().all(|(i, want)| {
            let row = r[0] + i;
            let row_rect = [row, r[1], row, r[3]];
            let want = collapse(want);
            want.is_empty() || with.iter().any(|it| contains(&it.rect.unwrap(), &row_rect) && collapse(&it.text).contains(&want))
        }),
    }
}

pub fn score(events: &[Value], frames: &[&Frame], deliveries: &[Delivery]) -> Score {
    let mut s = Score { bytes: deliveries.iter().map(|d| d.bytes).sum(), image_bytes: deliveries.iter().map(|d| d.image_bytes).sum(), deliveries: deliveries.len(), ..Default::default() };
    s.tokens_estimate = s.bytes / 4;
    let mut covering = vec![false; deliveries.len()];
    let mut latencies = Vec::new();
    for ev in events {
        let kind = ev["kind"].as_str().unwrap_or("").to_string();
        let id = ev["id"].as_str().unwrap_or("?").to_string();
        let at_t = ev["at_t"].as_u64().unwrap_or(0);
        let end_t = ev["end_t"].as_u64();
        match kind.as_str() {
            "change" | "transient" => {
                let Some(r) = rect_of(ev) else { continue };
                let text = ev.get("text").and_then(Value::as_str);
                let style = ev.get("style").filter(|v| !v.is_null());
                let restyle = kind == "change" && text.is_none() && style.is_some();
                let reached = frames.iter().any(|f| {
                    f.t >= at_t
                        && (kind == "change" || end_t.is_none_or(|e| f.t <= e + 200_000_000))
                        && match (text, style) {
                            (Some(t), _) => frame_shows_text(&f.screen, &r, t),
                            (None, Some(st)) => frame_shows_style(&f.screen, &r, st),
                            _ => false,
                        }
                });
                // A change that was replaced before delivery reaches the agent as a transient item
                // (section 5 step 3), so either state covers a scripted change; a scripted transient
                // needs a transient item.
                let covered_by = deliveries.iter().position(|d| {
                    d.t >= at_t && (items_cover(&d.items, "transient", &r, text) || (kind == "change" && items_cover(&d.items, "current", &r, text)))
                });
                if let Some(i) = covered_by {
                    covering[i] = true;
                }
                let latency_ms = covered_by.map(|i| (deliveries[i].t.saturating_sub(at_t)) as f64 / 1e6);
                if restyle {
                    s.restyles_scripted += 1;
                    s.restyles_reached += usize::from(reached);
                    s.restyles_covered += usize::from(covered_by.is_some());
                } else if kind == "transient" {
                    s.transients_scripted += 1;
                    s.transients_reached += usize::from(reached);
                    s.transients_reported += usize::from(covered_by.is_some());
                } else {
                    s.changes_scripted += 1;
                    s.changes_reached += usize::from(reached);
                    s.changes_covered += usize::from(covered_by.is_some());
                }
                if !reached {
                    s.source_losses.push(id.clone());
                } else if covered_by.is_none() && !restyle && kind == "change" {
                    s.changes_missed.push(id.clone());
                }
                if let (true, Some(l)) = (reached && kind == "change", latency_ms) {
                    latencies.push(l);
                }
                s.events.push(EventScore { id, kind, at_t, reached_frame: reached, covered_by: covered_by.map(|i| i + 1), latency_ms });
            }
            "phase" => {
                let Some(end) = end_t else { continue };
                s.false_settles += deliveries.iter().filter(|d| d.settled && at_t < d.t && d.t < end).count();
            }
            "idle" => {
                let Some(end) = end_t else { continue };
                s.idle_violations += deliveries.iter().filter(|d| at_t <= d.t && d.t <= end).count();
            }
            _ => {}
        }
    }
    s.deliveries_without_scripted = covering.iter().filter(|c| !**c).count();
    latencies.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| -> Option<f64> {
        if latencies.is_empty() {
            None
        } else {
            let i = ((p * (latencies.len() - 1) as f64).round() as usize).min(latencies.len() - 1);
            Some(latencies[i])
        }
    };
    s.latency_ms = Latency { p50: pct(0.5), p95: pct(0.95), max: pct(1.0) };
    s
}

pub fn load_oracle(path: &std::path::Path) -> Result<Vec<Value>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).map_err(|e| format!("{}: {e}", path.display()))).collect()
}
