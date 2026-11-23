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
        self.window
            .as_ref()
            .map(|window| (&window.last_screen, &window.last_obs))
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

/// Encode only the requested cells from two delivered screens. `cols`/`rows`
/// describe the original viewport; `region` scopes keyframe fill. Runs and cursor
/// use absolute coordinates. A continuation cell at a clipped edge stays exact.
pub(crate) fn encode_region(
    screen: &Screen,
    previous: Option<(&Screen, u64)>,
    source_event: &Value,
    rect: crate::region::Rect,
) -> Result<Option<Value>, String> {
    crate::region::validate(rect, screen.rows, screen.cols)?;
    let clip = |screen: &Screen| {
        let cells = (rect[0]..=rect[2])
            .flat_map(|row| {
                screen.cells[row * screen.cols + rect[1]..=row * screen.cols + rect[3]]
                    .iter()
                    .cloned()
            })
            .collect();
        Screen {
            rows: rect[2] - rect[0] + 1,
            cols: rect[3] - rect[1] + 1,
            cells,
            cursor: screen
                .cursor
                .filter(|&(row, col)| crate::region::contains(rect, row, col))
                .map(|(row, col)| (row - rect[0], col - rect[1])),
        }
    };
    let current = clip(screen);
    let previous = previous.filter(|(old, _)| old.cols == screen.cols && old.rows == screen.rows);
    let old = previous.map(|(old, _)| clip(old));
    if old
        .as_ref()
        .is_some_and(|old| old.cells == current.cells && old.cursor == current.cursor)
        && !event_affects_region(source_event, rect)
    {
        return Ok(None);
    }
    let mut keyframe = encode(&current, None);
    keyframe["type"] = json!("keyframe");
    keyframe["reason"] = json!("region_baseline");
    let mut out = match old.as_ref().zip(previous) {
        None => keyframe,
        Some((old, (_, seq))) => {
            let mut delta = encode(&current, Some(old));
            delta["type"] = json!("delta");
            delta["base_seq"] = json!(seq);
            if serde_json::to_vec(&keyframe).unwrap().len()
                < serde_json::to_vec(&delta).unwrap().len()
            {
                keyframe["reason"] = json!("region_compact");
                keyframe
            } else {
                delta
            }
        }
    };
    out["cols"] = json!(screen.cols);
    out["rows"] = json!(screen.rows);
    out["region"] = json!(rect);
    out["cursor"] = json!(
        screen
            .cursor
            .filter(|&(row, col)| crate::region::contains(rect, row, col))
    );
    for run in out["runs"].as_array_mut().unwrap() {
        run["row"] = json!(run["row"].as_u64().unwrap() + rect[0] as u64);
        run["col"] = json!(run["col"].as_u64().unwrap() + rect[1] as u64);
    }
    for key in ["seq", "t_ms", "observed_at_ms"] {
        if let Some(value) = source_event.get(key) {
            out[key] = value.clone();
        }
    }
    if let Some(summary) = source_event.get("motion") {
        out["motion"] = regional_motion(summary, rect);
    }
    if incomplete_motion(source_event) {
        out["motion"]["details_complete"] = json!(false);
    }
    let before: Vec<_> = source_event["motion_before_resize"]
        .as_array()
        .into_iter()
        .flatten()
        .take(8)
        .map(|summary| regional_motion(summary, rect))
        .filter(has_motion)
        .collect();
    if !before.is_empty() {
        out["motion_before_resize"] = json!(before);
    }
    Ok(Some(out))
}

fn point(value: &Value) -> Option<(usize, usize)> {
    Some((
        usize::try_from(value.get(0)?.as_u64()?).ok()?,
        usize::try_from(value.get(1)?.as_u64()?).ok()?,
    ))
}

fn endpoints(value: &Value) -> Option<((usize, usize), (usize, usize))> {
    if let Some(point) = point(&value["cell"]) {
        return Some((point, point));
    }
    if let (Some(from), Some(to)) = (point(&value["from_pos"]), point(&value["at_pos"])) {
        return Some((from, to));
    }
    let to = point(&value["pos"])?;
    Some((point(&value["baseline_pos"]).unwrap_or(to), to))
}

fn crosses(value: &Value, rect: crate::region::Rect) -> bool {
    let Some((from, to)) = endpoints(value) else {
        return false;
    };
    // Clip the segment against the inclusive rectangle (Liang-Barsky).
    let mut enter = 0.0_f64;
    let mut leave = 1.0_f64;
    for (start, end, low, high) in [
        (from.0, to.0, rect[0], rect[2]),
        (from.1, to.1, rect[1], rect[3]),
    ] {
        let start = start as f64;
        let step = end as f64 - start;
        if step == 0.0 {
            if start < low as f64 || start > high as f64 {
                return false;
            }
        } else {
            let a = (low as f64 - start) / step;
            let b = (high as f64 - start) / step;
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
            if enter > leave {
                return false;
            }
        }
    }
    true
}

fn regional_motion(summary: &Value, rect: crate::region::Rect) -> Value {
    let mut changes: Vec<_> = summary["velocity_changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| crosses(entry, rect))
        .cloned()
        .collect();
    let relevant_ids: Vec<_> = changes
        .iter()
        .filter_map(|entry| entry["marker_id"].as_str())
        .collect();
    let mut velocities: Vec<_> = summary["velocity"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            crosses(entry, rect)
                || entry["marker_id"]
                    .as_str()
                    .is_some_and(|id| relevant_ids.contains(&id))
        })
        .cloned()
        .collect();
    let mut occluded: Vec<_> = summary["occluded"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            point(&entry["cell"]).is_some_and(|(row, col)| crate::region::contains(rect, row, col))
        })
        .cloned()
        .collect();
    let reversals = changes
        .iter()
        .filter(|entry| entry["reversal"] == true)
        .count();
    let peak = velocities
        .iter()
        .filter_map(|entry| entry["peak_displacement"].as_array())
        .filter(|pair| pair.len() == 2)
        .max_by_key(|pair| {
            pair.iter()
                .map(|n| n.as_i64().unwrap_or(0).unsigned_abs())
                .sum::<u64>()
        })
        .cloned()
        .unwrap_or_else(|| vec![json!(0), json!(0)]);
    let complete = ["velocity", "velocity_changes", "occluded"]
        .iter()
        .all(|key| summary[format!("{key}_omitted")].as_u64().unwrap_or(0) == 0);
    let mut out = json!({"frames_folded":summary["frames_folded"],"window_dt_ms":summary["window_dt_ms"],
        "direction_reversals":reversals,"bounced":reversals>0,"peak_displacement":peak,"details_complete":complete});
    for (key, entries) in [
        ("velocity", &mut velocities),
        ("velocity_changes", &mut changes),
        ("occluded", &mut occluded),
    ] {
        let count = entries.len();
        if count > MOTION_DETAIL_LIMIT {
            entries.drain(..count - MOTION_DETAIL_LIMIT);
            out[format!("{key}_omitted")] = json!(count - MOTION_DETAIL_LIMIT);
            out["details_complete"] = json!(false);
        }
        out[key] = json!(entries);
    }
    out
}

fn has_motion(summary: &Value) -> bool {
    ["velocity", "velocity_changes", "occluded"]
        .iter()
        .any(|key| {
            summary[*key]
                .as_array()
                .is_some_and(|entries| !entries.is_empty())
        })
}

/// Motion-only relevance, including intermediate movement that returned to its baseline.
pub(crate) fn event_affects_region(event: &Value, rect: crate::region::Rect) -> bool {
    incomplete_motion(event)
        || has_motion(&regional_motion(&event["motion"], rect))
        || event["motion_before_resize"]
            .as_array()
            .into_iter()
            .flatten()
            .take(8)
            .any(|summary| has_motion(&regional_motion(summary, rect)))
}

/// Conservative motion rectangles for bounded per-cell change sequence stamps.
/// Callers clip them to their viewport. Final event filtering checks segment intersection.
pub(crate) fn motion_regions(event: &Value) -> Vec<crate::region::Rect> {
    let mut regions: Vec<_> = std::iter::once(&event["motion"])
        .chain(
            event["motion_before_resize"]
                .as_array()
                .into_iter()
                .flatten()
                .take(8),
        )
        .flat_map(|summary| {
            ["velocity", "velocity_changes", "occluded"]
                .into_iter()
                .flat_map(move |key| summary[key].as_array().into_iter().flatten())
        })
        .filter_map(endpoints)
        .map(|(a, b)| [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)])
        .collect();
    if incomplete_motion(event) {
        regions.push([0, 0, usize::MAX, usize::MAX]);
    }
    regions
}

fn incomplete_motion(event: &Value) -> bool {
    let before = event["motion_before_resize"].as_array();
    event["motion_before_resize_windows"].as_u64().unwrap_or(0) > before.map_or(0, Vec::len) as u64
        || std::iter::once(&event["motion"])
            .chain(before.into_iter().flatten().take(8))
            .any(|summary| {
                ["velocity", "velocity_changes", "occluded"]
                    .iter()
                    .any(|key| summary[format!("{key}_omitted")].as_u64().unwrap_or(0) > 0)
            })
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

    fn decoded_region(event: &Value, previous: Option<Screen>) -> Screen {
        let rect: crate::region::Rect = serde_json::from_value(event["region"].clone()).unwrap();
        let mut local = event.clone();
        local["rows"] = json!(rect[2] - rect[0] + 1);
        local["cols"] = json!(rect[3] - rect[1] + 1);
        local["cursor"] =
            json!(point(&event["cursor"]).map(|(row, col)| (row - rect[0], col - rect[1])));
        for run in local["runs"].as_array_mut().unwrap() {
            let row = run["row"].as_u64().unwrap() as usize;
            let col = run["col"].as_u64().unwrap() as usize;
            assert!(crate::region::contains(rect, row, col));
            run["row"] = json!(row - rect[0]);
            run["col"] = json!(col - rect[1]);
        }
        decode(&local, previous)
    }

    fn expected_region(screen: &Screen, rect: crate::region::Rect) -> Vec<Cell> {
        (rect[0]..=rect[2])
            .flat_map(|row| (rect[1]..=rect[3]).map(move |col| screen.at(row, col).clone()))
            .collect()
    }

    #[test]
    fn region_roundtrips_absolute_coordinates_styles_and_clipped_wide_cells() {
        let mut first = screen(
            "OUTSIDE_SECRET\n  \x1b[1;2;4;38;2;12;34;56;48;2;90;80;70m界e\u{301} x\n  abcdefgh",
            20,
            4,
        );
        first.cursor = Some((1, 4));
        let rect = [1, 3, 2, 7]; // Left edge cuts through the wide character.
        let initial = encode_region(&first, None, &json!({"seq":7,"t_ms":10}), rect)
            .unwrap()
            .unwrap();
        assert_eq!(initial["cols"], 20);
        assert_eq!(initial["rows"], 4);
        assert_eq!(initial["cursor"], json!([1, 4]));
        assert!(!initial.to_string().contains("OUTSIDE_SECRET"));
        let decoded = decoded_region(&initial, None);
        assert_eq!(decoded.cells, expected_region(&first, rect));
        assert_eq!(decoded.at(0, 0).width, 0);
        let mut second = first.clone();
        second.cells[2 * 20 + 5].ch = "Y".into();
        second.cells[2 * 20 + 5].fg = Rgb(1, 2, 3);
        second.cells[0].ch = "SENSITIVE".into();
        second.cursor = Some((0, 0));
        let update = encode_region(
            &second,
            Some((&first, 7)),
            &json!({"seq":8,"t_ms":210}),
            rect,
        )
        .unwrap()
        .unwrap();
        assert_eq!(update["cursor"], Value::Null);
        assert!(!update.to_string().contains("SENSITIVE"));
        assert_eq!(
            decoded_region(&update, Some(decoded)).cells,
            expected_region(&second, rect)
        );
    }

    #[test]
    fn region_ignores_outside_changes_and_uses_explicit_baseline_sequence() {
        let first = screen("\n abcdefghijklm\n nopqrstuvwxyz", 30, 5);
        let rect = [1, 1, 2, 13];
        let mut second = first.clone();
        second.cells[0].ch = "outside".into();
        second.cursor = Some((0, 0));
        assert!(
            encode_region(&second, Some((&first, 10)), &json!({"seq":11}), rect)
                .unwrap()
                .is_none()
        );
        second.cells[30 + 5].ch = "Z".into();
        let event = encode_region(&second, Some((&first, 10)), &json!({"seq":11}), rect)
            .unwrap()
            .unwrap();
        assert_eq!(event["type"], "delta");
        assert_eq!(event["base_seq"], 10);
        let resized = screen("abc", 10, 2);
        assert_eq!(
            encode_region(
                &resized,
                Some((&first, 10)),
                &json!({"seq":11}),
                [0, 0, 1, 3]
            )
            .unwrap()
            .unwrap()["type"],
            "keyframe"
        );
    }

    #[test]
    fn regional_motion_keeps_crossings_and_hides_unrelated_markers() {
        let source = json!({"seq":2,"motion":{
            "frames_folded":2,"window_dt_ms":200,"direction_reversals":99,
            "velocity":[{"marker_id":"inside","glyph":"X","baseline_pos":[2,1],"pos":[2,1],"peak_displacement":[0,3]},
                        {"marker_id":"outside","glyph":"SECRET","baseline_pos":[0,0],"pos":[0,1],"peak_displacement":[0,1]}],
            "velocity_changes":[{"marker_id":"inside","from_pos":[2,1],"at_pos":[2,4],"reversal":true},
                                 {"marker_id":"outside","from_pos":[0,0],"at_pos":[0,1],"reversal":true}],
            "occluded":[{"cell":[0,0],"prev_glyph":"SECRET"}]
        }});
        let rect = [2, 2, 2, 3];
        let screen = screen("", 20, 4);
        let event = encode_region(&screen, Some((&screen, 1)), &source, rect)
            .unwrap()
            .unwrap();
        assert_eq!(event["motion"]["direction_reversals"], 1);
        assert_eq!(event["motion"]["velocity"].as_array().unwrap().len(), 1);
        assert_eq!(event["motion"]["occluded"], json!([]));
        assert!(!event.to_string().contains("SECRET"));
        assert!(event_affects_region(&source, rect));
        assert!(!event_affects_region(&source, [3, 2, 3, 3]));
        assert!(motion_regions(&source).contains(&[2, 1, 2, 4]));
    }

    #[test]
    fn truncated_motion_stays_explicit_and_conservative() {
        let source = json!({"motion":{"velocity_omitted":1,"velocity":[],"velocity_changes":[],"occluded":[]}});
        let screen = screen("", 10, 3);
        let event = encode_region(&screen, Some((&screen, 0)), &source, [1, 1, 1, 2])
            .unwrap()
            .unwrap();
        assert_eq!(event["motion"]["details_complete"], false);
        assert!(event_affects_region(&source, [1, 1, 1, 2]));
        assert!(motion_regions(&source).contains(&[0, 0, usize::MAX, usize::MAX]));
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
