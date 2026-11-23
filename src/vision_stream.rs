//! In-memory delivery of exact terminal grids, independent of capture or application type.
//!
//! Coordinates are zero-based. Each message has its own `styles` palette of
//! `[foreground_rgb, background_rgb, flags]` (bold=1, dim=2, underline=4).
//! Keyframes initialize every cell from `fill: [grapheme, width, style]`.
//! Then apply `runs` in order: `text` contains one Unicode scalar per cell;
//! `glyphs` contains exact graphemes (including empty continuation cells);
//! `repeat` repeats one exact grapheme `len` times. A run's width defaults to 1.
//! Deltas apply their runs to `base_seq`. Cursor is always the complete current
//! cursor, including null. No running terminal, files, font, or wall clock is used.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::eye::SubWindowTracker;
use crate::screen::{Cell, Rgb, Screen};

pub const MIN_DELIVERY_MS: u64 = 200;
const MOTION_DETAIL_LIMIT: usize = 64;

struct Delivered {
    screen: Screen,
    seq: u64,
    at_ms: u64,
    observed_at_ms: u64,
}

/// Coalesce source frames while retaining intermediate movement observations.
/// Source times and delivery times can use separate monotonic millisecond clocks.
/// Backwards source times are clamped; cadence follows delivery time only.
#[derive(Default)]
pub struct Tracker {
    window: Option<SubWindowTracker>,
    delivered: Option<Delivered>,
    pending: bool,
    resized: bool,
    before_resize: Vec<Value>,
    resize_windows: usize,
    resize_reversals: u64,
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Incorporate every source frame. Initial state is delivered immediately;
    /// later frames, including resizes, obey the delivery interval.
    #[cfg(test)]
    fn push(&mut self, screen: Screen, t_ms: u64) -> Option<Value> {
        self.ingest(screen, t_ms);
        self.flush(t_ms)
    }

    /// Ingest a source frame without dispatching. Use this with `flush` on a
    /// separate wall clock when replaying buffered input: source timing drives
    /// motion, while wall timing limits output to five deliveries per second.
    pub fn ingest(&mut self, screen: Screen, t_ms: u64) {
        assert_eq!(
            screen.cells.len(),
            screen.cols * screen.rows,
            "invalid screen dimensions"
        );
        assert!(screen.cols > 0 && screen.rows > 0, "empty screen");
        let t_ms = self
            .window
            .as_ref()
            .map_or(t_ms, |w| t_ms.max(w.last_at_ms));
        match &mut self.window {
            None => {
                self.window = Some(SubWindowTracker::new(screen, t_ms));
                self.pending = true;
            }
            Some(window)
                if window.last_screen.cols != screen.cols
                    || window.last_screen.rows != screen.rows =>
            {
                if window.frames_folded > 0 {
                    let summary = motion(window);
                    self.resize_reversals += summary["direction_reversals"].as_u64().unwrap_or(0);
                    self.resize_windows += 1;
                    if self.before_resize.len() == 8 {
                        self.before_resize.remove(0);
                    }
                    self.before_resize.push(summary);
                }
                *window = SubWindowTracker::new(screen, t_ms);
                self.resized = true;
                self.pending = true;
            }
            Some(window) => {
                let changed = window.last_screen.cells != screen.cells
                    || window.last_screen.cursor != screen.cursor;
                window.step(&screen, t_ms);
                self.pending |= changed;
                // Idle input still updates retained velocity age, without growing
                // per-frame marker paths indefinitely when there is no delivery.
                if !self.pending {
                    window.advance_baseline();
                }
            }
        }
    }

    /// Deliver pending state when due. At EOF, the caller waits until
    /// `deadline_ms()` and calls this again; an early flush never bypasses cadence.
    pub fn flush(&mut self, t_ms: u64) -> Option<Value> {
        if !self.pending {
            return None;
        }
        let window = self.window.as_ref()?;
        if self
            .delivered
            .as_ref()
            .is_some_and(|d| t_ms < d.at_ms.saturating_add(MIN_DELIVERY_MS))
        {
            return None;
        }

        let seq = self
            .delivered
            .as_ref()
            .map_or(0, |d| d.seq.saturating_add(1));
        let observed_at_ms = window.last_at_ms;
        let screen = &window.last_screen;
        let mut keyframe = encode(screen, None);
        keyframe["type"] = json!("keyframe");
        keyframe["reason"] = json!(if self.delivered.is_none() {
            "initial"
        } else if self.resized {
            "resize"
        } else {
            "compact"
        });
        let mut event = if self.delivered.is_none() || self.resized {
            keyframe
        } else {
            let previous = self.delivered.as_ref().unwrap();
            let mut delta = encode(screen, Some(&previous.screen));
            delta["type"] = json!("delta");
            delta["base_seq"] = json!(previous.seq);
            if serde_json::to_vec(&keyframe).unwrap().len()
                <= serde_json::to_vec(&delta).unwrap().len()
            {
                keyframe
            } else {
                delta
            }
        };
        event["seq"] = json!(seq);
        event["t_ms"] = json!(t_ms);
        event["observed_at_ms"] = json!(observed_at_ms);
        event["motion"] = motion(window);
        if !self.before_resize.is_empty() {
            event["motion_before_resize"] = json!(std::mem::take(&mut self.before_resize));
            event["motion_before_resize_windows"] = json!(self.resize_windows);
            event["motion_before_resize_reversals"] = json!(self.resize_reversals);
        }
        self.delivered = Some(Delivered {
            screen: screen.clone(),
            seq,
            at_ms: t_ms,
            observed_at_ms,
        });
        self.window.as_mut().unwrap().advance_baseline();
        self.pending = false;
        self.resized = false;
        self.resize_windows = 0;
        self.resize_reversals = 0;
        Some(event)
    }

    /// Exact cells and tracked marker identities from the most recent source event.
    pub fn latest_observation(&self) -> Option<(&Screen, &Value)> {
        self.window.as_ref().map(|window| (&window.last_screen, &window.last_obs))
    }

    /// Earliest delivery time for pending state, in the delivery clock.
    /// Zero means the initial keyframe can be delivered immediately.
    pub fn deadline_ms(&self) -> Option<u64> {
        if !self.pending {
            return None;
        }
        Some(
            self.delivered
                .as_ref()
                .map_or(0, |d| d.at_ms.saturating_add(MIN_DELIVERY_MS)),
        )
    }

    /// The exact viewport represented by the latest delivery, excluding pending input.
    pub fn delivered_screen(&self) -> Option<&Screen> {
        self.delivered.as_ref().map(|delivered| &delivered.screen)
    }

    /// Standalone reconstruction of the last delivered state, never newer pending input.
    /// Encoding is lazy so callers only pay for snapshots they request.
    pub fn snapshot(&self) -> Option<Value> {
        let d = self.delivered.as_ref()?;
        let mut out = encode(&d.screen, None);
        out["type"] = json!("keyframe");
        out["reason"] = json!("snapshot");
        out["seq"] = json!(d.seq);
        out["t_ms"] = json!(d.at_ms);
        out["observed_at_ms"] = json!(d.observed_at_ms);
        Some(out)
    }
}

fn motion(window: &SubWindowTracker) -> Value {
    let mut out = window.summary();
    // The marker inventory contains full paths and idle markers. Delivery needs
    // bounded movement detail, while aggregate reversal counts remain exact.
    out.as_object_mut().unwrap().remove("markers");
    if let Some(velocities) = out["velocity"].as_array_mut() {
        velocities.retain(|v| {
            v["net_delta"] != json!([0, 0])
                || v["peak_displacement"] != json!([0, 0])
                || v["bounced"] == true
        });
    }
    for key in ["velocity", "velocity_changes", "occluded"] {
        let values = out[key].as_array_mut().unwrap();
        let count = values.len();
        if count > MOTION_DETAIL_LIMIT {
            values.drain(..count - MOTION_DETAIL_LIMIT);
            out[format!("{key}_omitted")] = json!(count - MOTION_DETAIL_LIMIT);
        }
    }
    out
}

type Style = (Rgb, Rgb, u8);

fn style(cell: &Cell) -> Style {
    (
        cell.fg,
        cell.bg,
        u8::from(cell.bold) | (u8::from(cell.dim) << 1) | (u8::from(cell.underline) << 2),
    )
}

fn style_id(cell: &Cell, palette: &mut Vec<Value>, ids: &mut HashMap<Style, usize>) -> usize {
    let key = style(cell);
    *ids.entry(key).or_insert_with(|| {
        let id = palette.len();
        palette.push(json!([key.0, key.1, key.2]));
        id
    })
}

fn encode(screen: &Screen, previous: Option<&Screen>) -> Value {
    let mut palette = Vec::new();
    let mut ids = HashMap::new();
    let fill = if previous.is_none() {
        let mut counts: HashMap<&Cell, usize> = HashMap::new();
        for cell in &screen.cells {
            *counts.entry(cell).or_default() += 1;
        }
        let maximum = counts.values().copied().max().unwrap();
        Some(
            screen
                .cells
                .iter()
                .find(|cell| counts[cell] == maximum)
                .unwrap(),
        )
    } else {
        None
    };
    let mut out = json!({"cols": screen.cols, "rows": screen.rows, "cursor": screen.cursor});
    if let Some(fill) = fill {
        let id = style_id(fill, &mut palette, &mut ids);
        out["fill"] = json!([fill.ch, fill.width, id]);
    }
    let included = |i: usize| match previous {
        Some(old) => screen.cells[i] != old.cells[i],
        None => Some(&screen.cells[i]) != fill,
    };
    let mut runs = Vec::new();
    for row in 0..screen.rows {
        let mut col = 0;
        while col < screen.cols {
            let index = row * screen.cols + col;
            if !included(index) {
                col += 1;
                continue;
            }
            let cell = &screen.cells[index];
            let start = col;
            col += 1;
            while col < screen.cols {
                let i = row * screen.cols + col;
                if !included(i)
                    || screen.cells[i].width != cell.width
                    || style(&screen.cells[i]) != style(cell)
                {
                    break;
                }
                col += 1;
            }
            let cells = &screen.cells[index..row * screen.cols + col];
            let id = style_id(cell, &mut palette, &mut ids);
            let mut run = json!({"row": row, "col": start, "style": id});
            if cell.width != 1 {
                run["width"] = json!(cell.width);
            }
            let payload = if cells.iter().all(|c| c.ch.chars().count() == 1) {
                json!({"text": cells.iter().map(|c| c.ch.as_str()).collect::<String>()})
            } else {
                json!({"glyphs": cells.iter().map(|c| c.ch.as_str()).collect::<Vec<_>>()})
            };
            let repeated = json!({"repeat": cell.ch, "len": cells.len()});
            let payload = if cells.iter().all(|c| c.ch == cell.ch)
                && serde_json::to_vec(&repeated).unwrap().len()
                    < serde_json::to_vec(&payload).unwrap().len()
            {
                repeated
            } else {
                payload
            };
            run.as_object_mut()
                .unwrap()
                .extend(payload.as_object().unwrap().clone());
            runs.push(run);
        }
    }
    out["styles"] = json!(palette);
    out["runs"] = json!(runs);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(text: &str, cols: usize, rows: usize) -> Screen {
        Screen::from_ansi_rows(text, cols, rows)
    }

    fn decode(event: &Value, previous: Option<Screen>) -> Screen {
        let cols = event["cols"].as_u64().unwrap() as usize;
        let rows = event["rows"].as_u64().unwrap() as usize;
        let make_cell = |ch: String, width: u8, id: usize| {
            let s = &event["styles"][id];
            let flags = s[2].as_u64().unwrap();
            Cell {
                ch,
                width,
                fg: serde_json::from_value(s[0].clone()).unwrap(),
                bg: serde_json::from_value(s[1].clone()).unwrap(),
                bold: flags & 1 != 0,
                dim: flags & 2 != 0,
                underline: flags & 4 != 0,
            }
        };
        let mut result = if event["type"] == "keyframe" {
            let f = &event["fill"];
            let cell = make_cell(
                f[0].as_str().unwrap().into(),
                f[1].as_u64().unwrap() as u8,
                f[2].as_u64().unwrap() as usize,
            );
            Screen {
                cols,
                rows,
                cells: vec![cell; cols * rows],
                cursor: None,
            }
        } else {
            previous.unwrap()
        };
        result.cursor = serde_json::from_value(event["cursor"].clone()).unwrap();
        for run in event["runs"].as_array().unwrap() {
            let row = run["row"].as_u64().unwrap() as usize;
            let col = run["col"].as_u64().unwrap() as usize;
            let glyphs = if let Some(text) = run["text"].as_str() {
                text.chars().map(|c| c.to_string()).collect::<Vec<_>>()
            } else if let Some(glyphs) = run["glyphs"].as_array() {
                glyphs
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect()
            } else {
                vec![
                    run["repeat"].as_str().unwrap().to_owned();
                    run["len"].as_u64().unwrap() as usize
                ]
            };
            for (offset, glyph) in glyphs.into_iter().enumerate() {
                result.cells[row * cols + col + offset] = make_cell(
                    glyph,
                    run["width"].as_u64().unwrap_or(1) as u8,
                    run["style"].as_u64().unwrap() as usize,
                );
            }
        }
        result
    }

    #[test]
    fn blank_keyframe_is_small_and_static_input_stays_silent() {
        let mut tracker = Tracker::new();
        let s = screen("", 100, 30);
        let first = tracker.push(s.clone(), 0).unwrap();
        assert!(serde_json::to_vec(&first).unwrap().len() < 700);
        assert_eq!(first["runs"], json!([]));
        assert_eq!(decode(&first, None).cells, s.cells);
        assert!(tracker.push(s.clone(), 100).is_none());
        assert!(tracker.push(s, 100_000).is_none());
        assert!(tracker.flush(1_000_000).is_none());
        assert_eq!(tracker.deadline_ms(), None);
    }

    #[test]
    fn coalesces_pending_frames_and_final_flush_obeys_deadline() {
        let mut tracker = Tracker::new();
        let initial = tracker.push(screen("", 100, 30), 10).unwrap();
        assert!(tracker.push(screen("A", 100, 30), 50).is_none());
        let last = screen("B", 100, 30);
        assert!(tracker.push(last.clone(), 100).is_none());
        assert_eq!(tracker.deadline_ms(), Some(210));
        assert!(tracker.flush(209).is_none());
        assert_eq!(
            decode(&tracker.snapshot().unwrap(), None).cells,
            decode(&initial, None).cells
        );
        let delta = tracker.flush(210).unwrap();
        assert_eq!(delta["type"], "delta");
        assert_eq!(delta["base_seq"], 0);
        assert_eq!(delta["observed_at_ms"], 100);
        assert_eq!(
            decode(&delta, Some(decode(&initial, None))).cells,
            last.cells
        );
        assert_eq!(decode(&tracker.snapshot().unwrap(), None).cells, last.cells);
        assert!(tracker.flush(410).is_none());
    }

    #[test]
    fn roundtrips_styles_wide_and_combining_graphemes_and_cursor() {
        let mut tracker = Tracker::new();
        let first = screen("\x1b[1;2;4;38;2;12;34;56;48;2;90;80;70m界e\u{301} x", 12, 2);
        let keyframe = tracker.push(first.clone(), 0).unwrap();
        let decoded = decode(&keyframe, None);
        assert_eq!(decoded.cells, first.cells);
        assert_eq!(decoded.cursor, first.cursor);
        let mut second = first.clone();
        second.cursor = Some((1, 3));
        second.cells[6].bg = Rgb(3, 4, 5);
        second.cells[6].ch = " ".into();
        let event = tracker.push(second.clone(), 200).unwrap();
        let decoded = decode(&event, Some(decoded));
        assert_eq!(decoded.cells, second.cells);
        assert_eq!(decoded.cursor, second.cursor);
    }

    #[test]
    fn broad_changes_choose_keyframe_and_resize_resets_at_cadence() {
        let mut tracker = Tracker::new();
        tracker.push(screen("", 80, 2), 0).unwrap();
        let full = screen(&format!("{}\n{}", "x".repeat(80), "x".repeat(80)), 80, 2);
        let event = tracker.push(full.clone(), 200).unwrap();
        assert_eq!(event["type"], "keyframe");
        assert_eq!(decode(&event, None).cells, full.cells);
        assert!(tracker.push(screen("new", 5, 1), 250).is_none());
        assert_eq!(tracker.snapshot().unwrap()["cols"], 80);
        let resize = tracker.flush(400).unwrap();
        assert_eq!(resize["type"], "keyframe");
        assert_eq!(resize["reason"], "resize");
        assert_eq!(resize["cols"], 5);
    }

    #[test]
    fn intermediate_reversal_survives_return_to_the_same_grid() {
        let marker = |col: usize| {
            let mut s = screen("", 8, 1);
            s.cursor = None;
            s.cells[col].ch = "X".into();
            s.cells[col].bg = Rgb(255, 0, 0);
            s
        };
        let mut tracker = Tracker::new();
        tracker.push(marker(2), 0).unwrap();
        assert!(tracker.push(marker(3), 50).is_none());
        assert!(tracker.push(marker(2), 100).is_none());
        let event = tracker.flush(200).unwrap();
        assert_eq!(event["motion"]["bounced"], true);
        assert_eq!(event["motion"]["direction_reversals"], 1);
        assert_eq!(
            event["motion"]["velocity_changes"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(event["runs"], json!([]));
        // A later rightward step reverses the retained leftward velocity.
        let next = tracker.push(marker(3), 400).unwrap();
        assert_eq!(next["motion"]["bounced"], true);
    }

    #[test]
    fn buffered_source_time_does_not_bypass_wall_clock_cadence() {
        let mut tracker = Tracker::new();
        tracker.ingest(screen("A", 10, 1), 10_000);
        let initial = tracker.flush(0).unwrap();
        assert_eq!(initial["observed_at_ms"], 10_000);
        tracker.ingest(screen("B", 10, 1), 20_000);
        assert!(tracker.flush(1).is_none());
        tracker.ingest(screen("C", 10, 1), 30_000);
        assert!(tracker.flush(199).is_none());
        assert_eq!(tracker.delivered_screen().unwrap().at(0, 0).ch, "A");
        assert_eq!(tracker.deadline_ms(), Some(200));
        let next = tracker.flush(200).unwrap();
        assert_eq!(tracker.delivered_screen().unwrap().at(0, 0).ch, "C");
        assert_eq!(next["observed_at_ms"], 30_000);
        assert_eq!(next["t_ms"], 200);
        assert_eq!(next["motion"]["window_dt_ms"], 20_000);
    }
}
