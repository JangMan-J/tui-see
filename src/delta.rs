//! 5 Hz Cropped PNG Image-Deltas + Sub-Window Velocity Preservation (`d-0063`).
//!
//! Persists per-pane delta baselines and intermediate sub-frame trajectories in
//! `$XDG_RUNTIME_DIR/jing/sight/delta-<session>-<pane>.json` under `flock`.
//! Enforces `min_delivery_ms` (default 200 ms = 5 updates/sec ceiling) and automatic
//! full-screen keyframes every 5000 ms or when >50% of cells changed.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Cursor, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::eye::{SubWindowTracker, VelocityChange};
use crate::look;
use crate::render;
use crate::screen::Screen;
use crate::shapes::{Obj, Zones};
use crate::watch::engine::{cells_to_rects, sig, Rect};
use crate::zellij;

pub const DEFAULT_MIN_DELIVERY_MS: u64 = 200;
pub const KEYFRAME_INTERVAL_MS: u64 = 5000;
pub const DEFAULT_CROP_PAD: usize = 2;

#[derive(Clone, Debug)]
pub struct DeltaOptions {
    pub session: Option<String>,
    pub pane: String,
    pub min_delivery_ms: u64,
    pub force_keyframe: bool,
    /// Write the delta/keyframe PNG under the runtime dir and report its path. The PNG bytes are
    /// returned in memory either way.
    pub overlay: bool,
}

#[derive(Clone, Debug)]
pub struct DeltaResult {
    pub kind: String,
    pub delivered: bool,
    pub keyframe: bool,
    pub text: String,
    pub json: Value,
    pub png: Vec<u8>,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedDelta {
    tracker: SubWindowTracker,
    last_keyframe_at_ms: u64,
    last_full_keyframe_bytes: usize,
    deliveries: u64,
}

struct StateLock(File);
impl StateLock {
    fn new(file: File) -> Result<Self, String> {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self(file))
    }
}
impl Drop for StateLock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN); }
    }
}

fn runtime_root() -> Result<PathBuf, String> {
    let root = if let Some(d) = std::env::var_os("JING_SIGHT_DIR") {
        PathBuf::from(d)
    } else {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })))
            .join("jing")
            .join("sight")
    };
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&root).map_err(|e| e.to_string())?;
    Ok(root)
}

pub fn delta_state_path(session: &str, pane: &str) -> Result<PathBuf, String> {
    let root = runtime_root()?;
    let key = |s: &str| {
        s.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b == b'_' { (b as char).to_string() } else { format!("~{b:02x}") })
            .collect::<String>()
    };
    Ok(root.join(format!("delta-{}-{}.json", key(session), key(pane))))
}

fn now_ms() -> Result<u64, String> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis() as u64)
}

fn load_saved(path: &Path) -> Result<Option<SavedDelta>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).map_err(|e| format!("invalid delta state: {e}"))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn save_state(path: &Path, state: &SavedDelta) -> Result<(), String> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
    file.write_all(&serde_json::to_vec(state).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Called from `eye::observe` so raw-cadence `grid` / `steer` / `guard` observations between
/// 5 Hz `delta` polls automatically populate sub-window velocity & bounce history.
pub fn ingest_from_eye(session: &str, pane: &str, screen: &Screen, at_ms: u64) -> Result<(), String> {
    let id = zellij::normalize(pane);
    let path = delta_state_path(session, &id)?;
    if !path.exists() {
        return Ok(());
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    let _guard = StateLock::new(lock)?;
    if let Some(mut saved) = load_saved(&path)? {
        if saved.tracker.baseline_screen.cols == screen.cols && saved.tracker.baseline_screen.rows == screen.rows {
            saved.tracker.step(screen, at_ms);
            save_state(&path, &saved)?;
        }
    }
    Ok(())
}

/// Observe a live Zellij pane and return a 5 Hz rate-limited delta or keyframe.
pub fn observe_delta(opts: &DeltaOptions) -> Result<DeltaResult, String> {
    let p = zellij::find_pane(opts.session.as_deref(), &opts.pane)?;
    let id = p.id;
    if p.cols == 0 || p.rows == 0 {
        return Err(format!("pane {id} has no visible content area"));
    }
    let session_key = opts
        .session
        .clone()
        .or_else(|| std::env::var("ZELLIJ_SESSION_NAME").ok())
        .ok_or("explicit session required outside Zellij")?;
    let dump = zellij::dump(opts.session.as_deref(), &id)?;
    let mut screen = Screen::from_ansi_rows(&dump, p.cols, p.rows);
    screen.cursor = p.cursor;
    let at_ms = now_ms()?;
    step_screen_delta_with(&session_key, &id, &screen, at_ms, opts.min_delivery_ms, opts.force_keyframe, opts.overlay)
}

/// Core stateful 5 Hz delta + sub-window velocity step on a `Screen` at `at_ms`.
pub fn step_screen_delta(
    session: &str,
    pane: &str,
    screen: &Screen,
    at_ms: u64,
    min_delivery_ms: u64,
    force_keyframe: bool,
) -> Result<DeltaResult, String> {
    step_screen_delta_with(session, pane, screen, at_ms, min_delivery_ms, force_keyframe, true)
}

/// As `step_screen_delta`; `write_files` controls whether the PNG is also written under the runtime dir.
pub fn step_screen_delta_with(
    session: &str,
    pane: &str,
    screen: &Screen,
    at_ms: u64,
    min_delivery_ms: u64,
    force_keyframe: bool,
    write_files: bool,
) -> Result<DeltaResult, String> {
    let id = zellij::normalize(pane);
    let path = delta_state_path(session, &id)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    let _guard = StateLock::new(lock)?;
    let previous = load_saved(&path)?;

    let fonts = look::fonts()?;
    let zones = Zones::new(look::DEFAULT_ZONES.0, look::DEFAULT_ZONES.1, screen.rows.max(1), screen.cols.max(1));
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
    let Some(mut saved) = previous else {
        let tracker = SubWindowTracker::new(screen.clone(), at_ms);
        let summary = tracker.summary();
        let png = encode_full_keyframe(screen, &objs, &zones, fonts)?;
        let out_path = write_artifact(&format!("{snapshot}-keyframe.png"), &png, write_files)?;
        let full_bytes = png.len();
        let saved = SavedDelta {
            tracker,
            last_keyframe_at_ms: at_ms,
            last_full_keyframe_bytes: full_bytes,
            deliveries: 1,
        };
        save_state(&path, &saved)?;
        let crop_rect = [0, 0, screen.rows.saturating_sub(1), screen.cols.saturating_sub(1)];
        let json = build_json(
            "keyframe",
            true,
            true,
            session,
            &id,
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
            out_path.as_deref(),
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
            path: out_path,
        });
    };

    let size_changed = saved.tracker.baseline_screen.rows != screen.rows || saved.tracker.baseline_screen.cols != screen.cols;
    if size_changed {
        saved.tracker = SubWindowTracker::new(screen.clone(), at_ms);
    } else {
        saved.tracker.step(screen, at_ms);
    }

    let elapsed_since_delivery_ms = at_ms.saturating_sub(saved.tracker.baseline_at_ms);
    let elapsed_since_keyframe_ms = at_ms.saturating_sub(saved.last_keyframe_at_ms);

    // Rate floor check: if within `min_delivery_ms` (and not forced), record intermediate sub-frame
    // trajectory into `saved.tracker` without advancing the baseline or emitting a 5 Hz image.
    if !force_keyframe && !size_changed && elapsed_since_delivery_ms < min_delivery_ms {
        save_state(&path, &saved)?;
        let summary = saved.tracker.summary();
        let retry_after_ms = min_delivery_ms.saturating_sub(elapsed_since_delivery_ms);
        let json = json!({
            "kind": "rate_limited",
            "status": "rate_limited",
            "delivered": false,
            "keyframe": false,
            "pane": id,
            "session": session,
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
            "pane {id} · session {session} · rate_limited ({elapsed_since_delivery_ms} ms < {min_delivery_ms} ms floor; retry in {retry_after_ms} ms) · {} sub-frames tracked · 0 B image\n",
            saved.tracker.frames_folded
        );
        return Ok(DeltaResult {
            kind: "rate_limited".into(),
            delivered: false,
            keyframe: false,
            text,
            json,
            png: Vec::new(),
            path: None,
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
    let all_changed: BTreeSet<(usize, usize)> = direct_changed.union(&saved.tracker.touched_cells).copied().collect();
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
        save_state(&path, &saved)?;
        let summary = saved.tracker.summary();
        let json = json!({
            "kind": "no_change",
            "status": "no_change",
            "delivered": false,
            "keyframe": false,
            "pane": id,
            "session": session,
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
        let text = format!("pane {id} · session {session} · no_change · snapshot {snapshot} · 0 changed cells · 0 B image\n");
        return Ok(DeltaResult {
            kind: "no_change".into(),
            delivered: false,
            keyframe: false,
            text,
            json,
            png: Vec::new(),
            path: None,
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
        let out_path = write_artifact(&format!("{snapshot}-keyframe.png"), &png, write_files)?;
        let full_bytes = png.len();
        let changed_rects = if size_changed || changed_cells == 0 {
            vec![[0, 0, screen.rows.saturating_sub(1), screen.cols.saturating_sub(1)]]
        } else {
            cells_to_rects(&all_changed)
        };
        let crop_rect = [0, 0, screen.rows.saturating_sub(1), screen.cols.saturating_sub(1)];
        saved.tracker.advance_baseline();
        saved.last_keyframe_at_ms = at_ms;
        saved.last_full_keyframe_bytes = full_bytes;
        saved.deliveries += 1;
        save_state(&path, &saved)?;

        let json = build_json(
            "keyframe",
            true,
            true,
            session,
            &id,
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
            out_path.as_deref(),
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
            path: out_path,
        });
    }

    // Case 4: Localized change -> render cropped PNG delta!
    let changed_rects = cells_to_rects(&all_changed);
    let (delta_img, crop_rect, changed_bbox) = render::render_delta_overlay(screen, &changed_rects, &objs, DEFAULT_CROP_PAD, fonts)
        .ok_or("failed to compute delta crop bounds")?;
    let mut png = Vec::new();
    delta_img
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("cannot encode delta png: {e}"))?;
    let out_path = write_artifact(&format!("{snapshot}-delta.png"), &png, write_files)?;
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
    saved.deliveries += 1;
    save_state(&path, &saved)?;

    let json = build_json(
        "delta",
        true,
        false,
        session,
        &id,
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
        out_path.as_deref(),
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
        path: out_path,
    })
}

fn encode_full_keyframe(screen: &Screen, objs: &[Obj], zones: &Zones, fonts: &render::Fonts) -> Result<Vec<u8>, String> {
    let screen_img = render::render_screen(screen, fonts);
    let over = render::overlay(&screen_img, screen.cols, screen.rows, objs, zones, fonts);
    let mut png = Vec::new();
    over.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("cannot encode keyframe png: {e}"))?;
    Ok(png)
}

fn write_artifact(filename: &str, png: &[u8], write_files: bool) -> Result<Option<PathBuf>, String> {
    if png.is_empty() || !write_files {
        return Ok(None);
    }
    let dir = runtime_root()?;
    let path = dir.join(filename);
    fs::write(&path, png).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(Some(path))
}

#[allow(clippy::too_many_arguments)]
fn build_json(
    kind: &str,
    delivered: bool,
    keyframe: bool,
    session: &str,
    pane: &str,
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
    overlay_path: Option<&Path>,
    summary: &Value,
    dt_ms: u64,
) -> Value {
    let reduction_pct = if full_keyframe_bytes > 0 && image_bytes <= full_keyframe_bytes {
        ((full_keyframe_bytes - image_bytes) as f64 / full_keyframe_bytes as f64) * 100.0
    } else {
        0.0
    };
    let vc: Vec<VelocityChange> = serde_json::from_value(summary["velocity_changes"].clone()).unwrap_or_default();
    json!({
        "kind": kind,
        "status": kind,
        "delivered": delivered,
        "keyframe": keyframe,
        "pane": pane,
        "session": session,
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
        "overlay": overlay_path,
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
    let pane = json["pane"].as_str().unwrap_or("?");
    let session = json["session"].as_str().unwrap_or("?");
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
        "pane {pane} · session {session} · {kind} · crop r{}-{} c{}-{} · {changed}/{total} cells changed · {img_bytes} B PNG (full {full_bytes} B, -{red:.1}%)",
        crop[0], crop[2], crop[1], crop[3]
    );
    if let Some(p) = json["overlay"].as_str() {
        let _ = writeln!(s, "overlay {p}");
    }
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
        let yes_bg = if chip_selected == 0 { "\x1b[48;2;30;140;70m" } else { "\x1b[48;2;45;55;65m" };
        let no_bg = if chip_selected == 1 { "\x1b[48;2;180;50;50m" } else { "\x1b[48;2;45;55;65m" };
        for (i, ch) in "[ Yes ]".chars().enumerate() {
            rows[14][56 + i] = format!("{yes_bg}{ch}\x1b[0m");
        }
        for (i, ch) in "[ No ]".chars().enumerate() {
            rows[14][68 + i] = format!("{no_bg}{ch}\x1b[0m");
        }
        let ansi = rows.into_iter().map(|r| r.concat()).collect::<Vec<_>>().join("\n");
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
            &rows.into_iter().map(|r| r.into_iter().collect::<String>()).collect::<Vec<_>>().join("\n"),
            82,
            29,
        )
    }

    #[test]
    fn delta_lifecycle_no_change_cropped_png_keyframe_and_subwindow_bounce() {
        let session = format!("unit-delta-{}", std::process::id());
        let pane = "terminal_99";
        let _ = fs::remove_file(delta_state_path(&session, pane).unwrap());

        // 1. Initial call -> full-screen keyframe
        let s0 = workspace_screen(0, None);
        let r0 = step_screen_delta(&session, pane, &s0, 1000, 200, false).unwrap();
        assert_eq!(r0.kind, "keyframe");
        assert!(r0.keyframe);
        assert!(r0.delivered);
        let full_keyframe_bytes = r0.png.len();
        assert!(full_keyframe_bytes > 5000);

        // 2. (a) Unchanged screen at t=1250ms (>=200ms) -> `no_change` with 0-byte image
        let r_same = step_screen_delta(&session, pane, &s0, 1250, 200, false).unwrap();
        assert_eq!(r_same.kind, "no_change");
        assert!(!r_same.delivered);
        assert!(r_same.png.is_empty());
        assert_eq!(r_same.json["image_bytes"], 0);
        assert_eq!(r_same.json["changed_cells"], 0);

        // 3. (b) Localized chip update at t=1500ms -> cropped delta PNG smaller than keyframe with exact coordinates
        let s1 = workspace_screen(1, None);
        let r_delta = step_screen_delta(&session, pane, &s1, 1500, 200, false).unwrap();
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
        let r_time_kf = step_screen_delta(&session, pane, &s2, 7000, 200, false).unwrap();
        assert_eq!(r_time_kf.kind, "keyframe");
        assert!(r_time_kf.keyframe);

        // 5. (c2) >50% cells changed at t=7300ms -> automatic `keyframe`
        let s_flood = workspace_screen(0, Some('#'));
        let r_density_kf = step_screen_delta(&session, pane, &s_flood, 7300, 200, false).unwrap();
        assert_eq!(r_density_kf.kind, "keyframe");
        assert!(r_density_kf.keyframe);

        // 6. (d) Intermediate frame bounce A -> B -> C between two 200ms polls:
        let pane_bounce = "terminal_98";
        let _ = fs::remove_file(delta_state_path(&session, pane_bounce).unwrap());
        let a = arena_screen(79, true);
        let b = arena_screen(80, false); // bounces into right wall & occludes '%' at [24, 80]
        let c = arena_screen(78, false); // reverses direction to col 78

        // Poll at t=0ms: establishes baseline A
        let d_a = step_screen_delta(&session, pane_bounce, &a, 0, 200, false).unwrap();
        assert_eq!(d_a.kind, "keyframe");

        // Intermediate frame B at t=80ms (< 200ms rate floor): not a separate 5 Hz delivery!
        let d_b = step_screen_delta(&session, pane_bounce, &b, 80, 200, false).unwrap();
        assert_eq!(d_b.kind, "rate_limited");
        assert!(!d_b.delivered);
        assert!(d_b.png.is_empty());

        // Next 5 Hz poll at t=200ms: frame C delivered with B's bounce & occlusion preserved!
        let d_c = step_screen_delta(&session, pane_bounce, &c, 200, 200, false).unwrap();
        assert_eq!(d_c.kind, "delta");
        assert!(d_c.delivered);
        let vcs = d_c.json["velocity_changes"].as_array().unwrap();
        assert_eq!(vcs.len(), 2, "expected 2 velocity changes across A->B->C: {vcs:?}");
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

        let _ = fs::remove_file(delta_state_path(&session, pane).unwrap());
        let _ = fs::remove_file(delta_state_path(&session, pane_bounce).unwrap());
    }
}
