//! Cropped image deliveries from source cells in an owned terminal session.
use crate::eye::{SubWindowTracker, VelocityChange};
use crate::screen::Screen;
use crate::shapes::{Obj, Zones};
use crate::watch::engine::{Rect, cells_to_rects, sig};
use crate::{look, render};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;

pub const DEFAULT_MIN_DELIVERY_MS: u64 = 200;
pub const KEYFRAME_INTERVAL_MS: u64 = 5000;
pub const DEFAULT_CROP_PAD: usize = 2;

pub struct DeltaResult {
    pub kind: String,
    pub delivered: bool,
    pub keyframe: bool,
    pub text: String,
    pub json: Value,
    pub png: Vec<u8>,
}

struct SavedDelta {
    tracker: SubWindowTracker,
    last_delivery_ms: u64,
    last_keyframe_at_ms: u64,
    last_full_keyframe_bytes: usize,
    deliveries: u64,
}

#[derive(Default)]
pub struct DeltaState {
    saved: Option<SavedDelta>,
}

impl DeltaState {
    pub fn ingest(&mut self, screen: &Screen, at_ms: u64) {
        if let Some(saved) = &mut self.saved {
            // A resize invalidates the pixel baseline, including a resize away and back.
            // Expire an abandoned window so idle consumers cannot accumulate marker paths forever.
            if saved.tracker.last_screen.cols != screen.cols
                || saved.tracker.last_screen.rows != screen.rows
                || at_ms.saturating_sub(saved.last_delivery_ms) > 60_000
            {
                self.saved = None;
            } else {
                saved.tracker.step(screen, at_ms);
            }
        }
    }

    pub fn observe(
        &mut self,
        session: &str,
        screen: &Screen,
        at_ms: u64,
        min_delivery_ms: u64,
        force_keyframe: bool,
    ) -> Result<DeltaResult, String> {
        let fonts = look::fonts()?;
        let zones = Zones::new(
            look::DEFAULT_ZONES.0,
            look::DEFAULT_ZONES.1,
            screen.rows.max(1),
            screen.cols.max(1),
        );
        let objs = look::screen_objects(screen, &zones);
        let mut h = DefaultHasher::new();
        for cell in &screen.cells {
            cell.ch.hash(&mut h);
            cell.fg.hash(&mut h);
            cell.bg.hash(&mut h);
        }
        let snapshot = format!("{:08x}", h.finish() as u32);
        let total_cells = (screen.rows * screen.cols).max(1);

        // Case 1: First observation or dimension change -> full keyframe.
        let Some(saved) = self.saved.as_mut() else {
            let tracker = SubWindowTracker::new(screen.clone(), at_ms);
            let summary = tracker.summary();
            let png = encode_full_keyframe(screen, &objs, &zones, fonts)?;

            let full_bytes = png.len();
            let saved = SavedDelta {
                tracker,
                last_delivery_ms: at_ms,
                last_keyframe_at_ms: at_ms,
                last_full_keyframe_bytes: full_bytes,
                deliveries: 1,
            };
            self.saved = Some(saved);
            let crop_rect = [
                0,
                0,
                screen.rows.saturating_sub(1),
                screen.cols.saturating_sub(1),
            ];
            let json = build_json(
                "keyframe",
                true,
                true,
                session,
                screen,
                &snapshot,
                crop_rect,
                Some(crop_rect),
                &[crop_rect],
                total_cells,
                total_cells,
                &objs,
                full_bytes,
                full_bytes,
                &summary,
                0,
            );
            let text = format_delta_text(&json, &objs);
            return Ok(DeltaResult {
                kind: "keyframe".into(),
                delivered: true,
                keyframe: true,
                text,
                json,
                png,
            });
        };

        let size_changed = saved.tracker.baseline_screen.rows != screen.rows
            || saved.tracker.baseline_screen.cols != screen.cols;
        if size_changed {
            saved.tracker = SubWindowTracker::new(screen.clone(), at_ms);
        } else if saved.tracker.last_screen.cells != screen.cells
            || saved.tracker.last_screen.cursor != screen.cursor
        {
            saved.tracker.step(screen, at_ms);
        }

        let elapsed_since_delivery_ms = at_ms.saturating_sub(saved.last_delivery_ms);
        let elapsed_since_keyframe_ms = at_ms.saturating_sub(saved.last_keyframe_at_ms);

        // Rate floor check: if within `min_delivery_ms` (and not forced), record intermediate sub-frame
        // trajectory into `saved.tracker` without advancing the baseline or emitting a 5 Hz image.
        if !force_keyframe && !size_changed && elapsed_since_delivery_ms < min_delivery_ms {
            let summary = saved.tracker.summary();
            let retry_after_ms = min_delivery_ms.saturating_sub(elapsed_since_delivery_ms);
            let json = json!({
                "kind": "rate_limited",
                "status": "rate_limited",
                "delivered": false,
                "keyframe": false,

                "session_id": session,
                "cols": screen.cols,
                "rows": screen.rows,
                "snapshot": snapshot,
                "elapsed_ms": elapsed_since_delivery_ms,
                "min_delivery_ms": min_delivery_ms,
                "retry_after_ms": retry_after_ms,
                "image_bytes": 0,
                "subframe_motion": summary,
                "velocity": summary["velocity"],
                "velocity_changes": summary["velocity_changes"],
                "occluded": summary["occluded"],
            });
            let text = format!(
                "stream {session} · rate_limited ({elapsed_since_delivery_ms} ms < {min_delivery_ms} ms floor; retry in {retry_after_ms} ms) · {} sub-frames tracked · 0 B image\n",
                saved.tracker.frames_folded
            );
            return Ok(DeltaResult {
                kind: "rate_limited".into(),
                delivered: false,
                keyframe: false,
                text,
                json,
                png: Vec::new(),
            });
        }

        // Compute changed cells between baseline_screen and current screen, plus intermediate touched cells.
        let mut direct_changed: BTreeSet<(usize, usize)> = BTreeSet::new();
        if !size_changed {
            for r in 0..screen.rows {
                for c in 0..screen.cols {
                    if sig(screen.at(r, c)) != sig(saved.tracker.baseline_screen.at(r, c)) {
                        direct_changed.insert((r, c));
                    }
                }
            }
        }
        let all_changed: BTreeSet<(usize, usize)> = direct_changed
            .union(&saved.tracker.touched_cells)
            .copied()
            .collect();
        let changed_cells = direct_changed.len();
        let touched_count = all_changed.len();

        // Case 2: Unchanged screen and zero intermediate sub-window changes -> `no_change` with 0-byte image.
        if !force_keyframe
            && !size_changed
            && touched_count == 0
            && saved.tracker.velocity_changes.is_empty()
            && elapsed_since_keyframe_ms < KEYFRAME_INTERVAL_MS
        {
            saved.tracker.advance_baseline();
            saved.last_delivery_ms = at_ms;

            let summary = saved.tracker.summary();
            let json = json!({
                "kind": "no_change",
                "status": "no_change",
                "delivered": false,
                "keyframe": false,

                "session_id": session,
                "cols": screen.cols,
                "rows": screen.rows,
                "snapshot": snapshot,
                "changed_cells": 0,
                "total_cells": total_cells,
                "changed_rects": [],
                "image_bytes": 0,
                "full_keyframe_bytes": saved.last_full_keyframe_bytes,
                "byte_reduction_pct": 100.0,
                "subframe_motion": summary,
                "velocity": summary["velocity"],
                "velocity_changes": summary["velocity_changes"],
                "occluded": summary["occluded"],
            });
            let text = format!(
                "stream {session} · no_change · snapshot {snapshot} · 0 changed cells · 0 B image\n"
            );
            return Ok(DeltaResult {
                kind: "no_change".into(),
                delivered: false,
                keyframe: false,
                text,
                json,
                png: Vec::new(),
            });
        }

        let summary = saved.tracker.summary();
        let need_keyframe = force_keyframe
            || size_changed
            || elapsed_since_keyframe_ms >= KEYFRAME_INTERVAL_MS
            || changed_cells * 2 > total_cells;

        // Case 3: Full-screen keyframe (>50% cells changed, >=5000ms elapsed, resize, or forced).
        if need_keyframe {
            let png = encode_full_keyframe(screen, &objs, &zones, fonts)?;

            let full_bytes = png.len();
            let changed_rects = if size_changed || changed_cells == 0 {
                vec![[
                    0,
                    0,
                    screen.rows.saturating_sub(1),
                    screen.cols.saturating_sub(1),
                ]]
            } else {
                cells_to_rects(&all_changed)
            };
            let crop_rect = [
                0,
                0,
                screen.rows.saturating_sub(1),
                screen.cols.saturating_sub(1),
            ];
            saved.tracker.advance_baseline();
            saved.last_delivery_ms = at_ms;
            saved.last_keyframe_at_ms = at_ms;
            saved.last_full_keyframe_bytes = full_bytes;
            saved.deliveries += 1;

            let json = build_json(
                "keyframe",
                true,
                true,
                session,
                screen,
                &snapshot,
                crop_rect,
                Some(crop_rect),
                &changed_rects,
                changed_cells.max(touched_count),
                total_cells,
                &objs,
                full_bytes,
                full_bytes,
                &summary,
                elapsed_since_delivery_ms,
            );
            let text = format_delta_text(&json, &objs);
            return Ok(DeltaResult {
                kind: "keyframe".into(),
                delivered: true,
                keyframe: true,
                text,
                json,
                png,
            });
        }

        // Case 4: Localized change -> render cropped PNG delta!
        let changed_rects = cells_to_rects(&all_changed);
        let (delta_img, crop_rect, changed_bbox) =
            render::render_delta_overlay(screen, &changed_rects, &objs, DEFAULT_CROP_PAD, fonts)
                .ok_or("failed to compute delta crop bounds")?;
        let mut png = Vec::new();
        delta_img
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| format!("cannot encode delta png: {e}"))?;

        let full_bytes = if saved.last_full_keyframe_bytes > 0 {
            saved.last_full_keyframe_bytes
        } else {
            encode_full_keyframe(screen, &objs, &zones, fonts)?.len()
        };

        let [cr0, cc0, cr1, cc1] = crop_rect;
        let cropped_objs: Vec<Obj> = objs
            .iter()
            .filter(|o| {
                let [r0, c0, r1, c1] = o.cells;
                r0 <= cr1 && r1 >= cr0 && c0 <= cc1 && c1 >= cc0
            })
            .cloned()
            .collect();

        saved.tracker.advance_baseline();
        saved.last_delivery_ms = at_ms;
        saved.deliveries += 1;

        let json = build_json(
            "delta",
            true,
            false,
            session,
            screen,
            &snapshot,
            crop_rect,
            Some(changed_bbox),
            &changed_rects,
            changed_cells.max(touched_count),
            total_cells,
            &cropped_objs,
            png.len(),
            full_bytes,
            &summary,
            elapsed_since_delivery_ms,
        );
        let text = format_delta_text(&json, &cropped_objs);
        Ok(DeltaResult {
            kind: "delta".into(),
            delivered: true,
            keyframe: false,
            text,
            json,
            png,
        })
    }
}

fn encode_full_keyframe(
    screen: &Screen,
    objs: &[Obj],
    zones: &Zones,
    fonts: &render::Fonts,
) -> Result<Vec<u8>, String> {
    let screen_img = render::render_screen(screen, fonts);
    let over = render::overlay(&screen_img, screen.cols, screen.rows, objs, zones, fonts);
    let mut png = Vec::new();
    over.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("cannot encode keyframe png: {e}"))?;
    Ok(png)
}

#[allow(clippy::too_many_arguments)]
fn build_json(
    kind: &str,
    delivered: bool,
    keyframe: bool,
    session: &str,
    screen: &Screen,
    snapshot: &str,
    crop_rect: Rect,
    changed_bbox: Option<Rect>,
    changed_rects: &[Rect],
    changed_cells: usize,
    total_cells: usize,
    objects: &[Obj],
    image_bytes: usize,
    full_keyframe_bytes: usize,
    summary: &Value,
    dt_ms: u64,
) -> Value {
    let reduction_pct = if full_keyframe_bytes > 0 && image_bytes <= full_keyframe_bytes {
        ((full_keyframe_bytes - image_bytes) as f64 / full_keyframe_bytes as f64) * 100.0
    } else {
        0.0
    };
    let vc: Vec<VelocityChange> =
        serde_json::from_value(summary["velocity_changes"].clone()).unwrap_or_default();
    json!({
        "kind": kind,
        "status": kind,
        "delivered": delivered,
        "keyframe": keyframe,
        "session_id": session,
        "cols": screen.cols,
        "rows": screen.rows,
        "cursor": screen.cursor,
        "snapshot": snapshot,
        "dt_ms": dt_ms,
        "crop_rect": crop_rect,
        "changed_bbox": changed_bbox,
        "changed_rects": changed_rects,
        "changed_cells": changed_cells,
        "total_cells": total_cells,
        "image_bytes": image_bytes,
        "full_keyframe_bytes": full_keyframe_bytes,
        "byte_reduction_pct": (reduction_pct * 10.0).round() / 10.0,
        "objects": objects,
        "subframe_motion": summary,
        "velocity": summary["velocity"],
        "velocity_changes": vc,
        "occluded": summary["occluded"],
    })
}

fn format_delta_text(json: &Value, objs: &[Obj]) -> String {
    let mut s = String::new();
    let kind = json["kind"].as_str().unwrap_or("delta");
    let session = json["session_id"].as_str().unwrap_or("?");
    let cols = json["cols"].as_u64().unwrap_or(0);
    let rows = json["rows"].as_u64().unwrap_or(0);
    let changed = json["changed_cells"].as_u64().unwrap_or(0);
    let total = json["total_cells"].as_u64().unwrap_or(0);
    let img_bytes = json["image_bytes"].as_u64().unwrap_or(0);
    let full_bytes = json["full_keyframe_bytes"].as_u64().unwrap_or(0);
    let red = json["byte_reduction_pct"].as_f64().unwrap_or(0.0);
    let crop = &json["crop_rect"];
    let _ = writeln!(
        s,
        "stream {session} · {kind} · crop r{}-{} c{}-{} · {changed}/{total} cells changed · {img_bytes} B PNG (full {full_bytes} B, -{red:.1}%)",
        crop[0], crop[2], crop[1], crop[3]
    );
    if let Some(vcs) = json["velocity_changes"].as_array() {
        if !vcs.is_empty() {
            let _ = writeln!(
                s,
                "subframe_motion: {} velocity_changes, peak_displacement={}, direction_reversals={} ({cols}x{rows})",
                vcs.len(),
                json["subframe_motion"]["peak_displacement"],
                json["subframe_motion"]["direction_reversals"]
            );
        }
    }
    s.push_str(&look::object_lines(objs, look::DEFAULT_MAX_OBJECTS));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace_screen(chip_selected: usize, fill_char: Option<char>) -> Screen {
        let mut rows = vec![vec![" ".to_string(); 100]; 30];
        if let Some(ch) = fill_char {
            for r in 0..30 {
                for c in 0..100 {
                    rows[r][c] = ch.to_string();
                }
            }
        }
        // Top status bar
        for c in 0..100 {
            rows[0][c] = "\x1b[48;2;24;34;48m \x1b[0m".to_string();
        }
        rows[0][2] = "\x1b[48;2;24;34;48;38;2;110;220;255mJ\x1b[0m".to_string();
        // Confirmation box at r9..=15, c52..=85
        rows[9][52] = "┌".into();
        rows[9][85] = "┐".into();
        rows[15][52] = "└".into();
        rows[15][85] = "┘".into();
        for c in 53..85 {
            rows[9][c] = "─".into();
            rows[15][c] = "─".into();
        }
        for r in 10..15 {
            rows[r][52] = "│".into();
            rows[r][85] = "│".into();
        }
        for (i, ch) in "Promote Revision?".chars().enumerate() {
            rows[11][55 + i] = ch.to_string();
        }
        let yes_bg = if chip_selected == 0 {
            "\x1b[48;2;30;140;70m"
        } else {
            "\x1b[48;2;45;55;65m"
        };
        let no_bg = if chip_selected == 1 {
            "\x1b[48;2;180;50;50m"
        } else {
            "\x1b[48;2;45;55;65m"
        };
        for (i, ch) in "[ Yes ]".chars().enumerate() {
            rows[14][56 + i] = format!("{yes_bg}{ch}\x1b[0m");
        }
        for (i, ch) in "[ No ]".chars().enumerate() {
            rows[14][68 + i] = format!("{no_bg}{ch}\x1b[0m");
        }
        let ansi = rows
            .into_iter()
            .map(|r| r.concat())
            .collect::<Vec<_>>()
            .join("\n");
        Screen::from_ansi_rows(&ansi, 100, 30)
    }

    fn arena_screen(col: usize, food: bool) -> Screen {
        let mut rows = vec![vec![' '; 82]; 29];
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
        Screen::from_ansi_rows(
            &rows
                .into_iter()
                .map(|r| r.into_iter().collect::<String>())
                .collect::<Vec<_>>()
                .join("\n"),
            82,
            29,
        )
    }

    #[test]
    fn delta_lifecycle_no_change_cropped_png_keyframe_and_subwindow_bounce() {
        let session = format!("unit-delta-{}", std::process::id());
        let mut state = DeltaState::default();

        // 1. Initial call -> full-screen keyframe
        let s0 = workspace_screen(0, None);
        let r0 = state.observe(&session, &s0, 1000, 200, false).unwrap();
        assert_eq!(r0.kind, "keyframe");
        assert!(r0.keyframe);
        assert!(r0.delivered);
        let full_keyframe_bytes = r0.png.len();
        assert!(full_keyframe_bytes > 5000);

        // 2. (a) Unchanged screen at t=1250ms (>=200ms) -> `no_change` with 0-byte image
        let r_same = state.observe(&session, &s0, 1250, 200, false).unwrap();
        assert_eq!(r_same.kind, "no_change");
        assert!(!r_same.delivered);
        assert!(r_same.png.is_empty());
        assert_eq!(r_same.json["image_bytes"], 0);
        assert_eq!(r_same.json["changed_cells"], 0);

        // 3. (b) Localized chip update at t=1500ms -> cropped delta PNG smaller than keyframe with exact coordinates
        let s1 = workspace_screen(1, None);
        let r_delta = state.observe(&session, &s1, 1500, 200, false).unwrap();
        assert_eq!(r_delta.kind, "delta");
        assert!(!r_delta.keyframe);
        assert!(r_delta.delivered);
        assert!(!r_delta.png.is_empty());
        assert!(
            r_delta.png.len() < full_keyframe_bytes / 2,
            "cropped delta ({} B) should be drastically smaller than full keyframe ({} B)",
            r_delta.png.len(),
            full_keyframe_bytes
        );
        eprintln!(
            "DELTA_BYTES_STATS: full_keyframe={} B, cropped_delta={} B, reduction={}%",
            full_keyframe_bytes,
            r_delta.png.len(),
            r_delta.json["byte_reduction_pct"]
        );
        // Changed chips are on row 14, cols 56..=73; with pad=2, crop_rect is [12, 54, 16, 75]
        assert_eq!(r_delta.json["changed_bbox"], json!([14, 56, 14, 73]));
        assert_eq!(r_delta.json["crop_rect"], json!([12, 54, 16, 75]));

        // 4. (c1) >5s elapsed (t=7000ms) -> automatic `keyframe`
        let s2 = workspace_screen(0, None);
        let r_time_kf = state.observe(&session, &s2, 7000, 200, false).unwrap();
        assert_eq!(r_time_kf.kind, "keyframe");
        assert!(r_time_kf.keyframe);

        // 5. (c2) >50% cells changed at t=7300ms -> automatic `keyframe`
        let s_flood = workspace_screen(0, Some('#'));
        let r_density_kf = state.observe(&session, &s_flood, 7300, 200, false).unwrap();
        assert_eq!(r_density_kf.kind, "keyframe");
        assert!(r_density_kf.keyframe);

        // 6. (d) Intermediate frame bounce A -> B -> C between two 200ms polls:
        let mut bounce = DeltaState::default();
        let a = arena_screen(79, true);
        let b = arena_screen(80, false); // bounces into right wall & occludes '%' at [24, 80]
        let c = arena_screen(78, false); // reverses direction to col 78

        // Poll at t=0ms: establishes baseline A
        let d_a = bounce.observe(&session, &a, 0, 200, false).unwrap();
        assert_eq!(d_a.kind, "keyframe");

        // Intermediate frame B at t=80ms (< 200ms rate floor): not a separate 5 Hz delivery!
        let d_b = bounce.observe(&session, &b, 80, 200, false).unwrap();
        assert_eq!(d_b.kind, "rate_limited");
        assert!(!d_b.delivered);
        assert!(d_b.png.is_empty());

        // Next 5 Hz poll at t=200ms: frame C delivered with B's bounce & occlusion preserved!
        let d_c = bounce.observe(&session, &c, 200, 200, false).unwrap();
        assert_eq!(d_c.kind, "delta");
        assert!(d_c.delivered);
        let vcs = d_c.json["velocity_changes"].as_array().unwrap();
        assert_eq!(
            vcs.len(),
            2,
            "expected 2 velocity changes across A->B->C: {vcs:?}"
        );
        assert_eq!(vcs[0]["to_velocity"], json!([0, 1]));
        assert_eq!(vcs[0]["at_pos"], json!([24, 80]));
        assert_eq!(vcs[0]["velocity_step_dt_ms"], json!(80));
        assert_eq!(vcs[1]["from_velocity"], json!([0, 1]));
        assert_eq!(vcs[1]["to_velocity"], json!([0, -2]));
        assert_eq!(vcs[1]["at_pos"], json!([24, 78]));
        assert_eq!(vcs[1]["velocity_step_dt_ms"], json!(120));
        assert_eq!(vcs[1]["reversal"], json!(true));
        assert_eq!(d_c.json["subframe_motion"]["direction_reversals"], json!(1));
        assert_eq!(d_c.json["subframe_motion"]["bounced"], json!(true));
        assert_eq!(d_c.json["occluded"][0]["cell"], json!([24, 80]));
        assert_eq!(d_c.json["occluded"][0]["prev_glyph"], json!("%"));
    }
}
