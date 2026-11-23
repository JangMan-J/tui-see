//! Frames files: the NDJSON recording format the watch harness and the gauntlet share
//! (entrant spec section 4.1 frames, with a header line and `reset` lines).
//!
//! The converter imports saved viewport rows with explicit synthetic frame spacing.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::look::screen_objects;
use crate::screen::{Rgb, Screen, DEFAULT_BG, DEFAULT_FG};
use crate::shapes::Zones;

pub const PROTOCOL: u64 = 2;

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

/// Header line of a frames file.
pub fn header(name: &str, cols: usize, rows: usize, origin: &str, note: &str) -> Value {
    json!({
        "type": "header", "protocol": PROTOCOL, "source": "cells", "name": name,
        "cols": cols, "rows": rows,
        "theme": {"fg": hex(DEFAULT_FG), "bg": hex(DEFAULT_BG)},
        "origin": origin, "note": note,
    })
}

/// A spec section 4.1 frame with `cells`, `styles`, `style_table`, optional `raw`, and `objects`.
pub fn frame(screen: &Screen, seq: u64, t: u64, raw: Option<&[String]>, objects: bool) -> Value {
    let mut table: Vec<Value> = Vec::new();
    let mut index: HashMap<(Rgb, Rgb, bool, bool, bool), usize> = HashMap::new();
    let mut cells = Vec::with_capacity(screen.rows);
    let mut styles = Vec::with_capacity(screen.rows);
    for r in 0..screen.rows {
        let mut row = Vec::with_capacity(screen.cols);
        let mut runs: Vec<[usize; 3]> = Vec::new();
        for c in 0..screen.cols {
            let cell = screen.at(r, c);
            row.push(if cell.width == 0 { "" } else if cell.ch.is_empty() { " " } else { cell.ch.as_str() });
            let key = (cell.fg, cell.bg, cell.bold, cell.dim, cell.underline);
            let idx = *index.entry(key).or_insert_with(|| {
                table.push(json!({"fg": hex(cell.fg), "bg": hex(cell.bg), "bold": cell.bold, "dim": cell.dim, "underline": cell.underline}));
                table.len() - 1
            });
            match runs.last_mut() {
                Some(last) if last[2] == idx => last[1] += 1,
                _ => runs.push([c, 1, idx]),
            }
        }
        cells.push(row);
        styles.push(runs);
    }
    let mut v = json!({
        "type": "frame", "seq": seq, "t": t, "cols": screen.cols, "rows": screen.rows,
        "cursor": screen.cursor.map(|(r, c)| json!([r, c])),
        "cells": cells, "styles": styles, "style_table": table,
    });
    if let Some(raw) = raw {
        v["raw"] = json!(raw);
    }
    if objects {
        let objs = screen_objects(screen, &Zones::new(3, 4, screen.rows, screen.cols));
        v["objects"] = objs
            .iter()
            .map(|o| json!({"id": o.id, "kind": o.kind.as_str(), "rect": o.cells, "text": o.text, "parent": o.parent}))
            .collect();
    }
    v
}

/// Viewport rows from an object or a plain array; ignore unrelated event metadata.
fn viewport(line: &str) -> Result<Option<Vec<String>>, String> {
    let v: Value = serde_json::from_str(line).map_err(|e| format!("bad jsonl line: {e}"))?;
    let Some(rows) = v.get("viewport").or_else(|| v.is_array().then_some(&v)) else { return Ok(None) };
    let rows = rows.as_array().ok_or("viewport must be an array of strings")?;
    rows.iter().map(|row| row.as_str().map(str::to_owned).ok_or_else(|| "viewport rows must be strings".to_string()))
        .collect::<Result<Vec<_>, _>>().map(Some)
}

pub struct Convert<'a> {
    pub cols: usize,
    /// Defaults to the row count of the first event.
    pub rows: Option<usize>,
    pub dt_ns: u64,
    pub name: &'a str,
    pub note: &'a str,
}

/// Convert saved JSONL viewport rows. Each viewport becomes a frame at `seq × dt_ns`;
/// the first is the prime frame. Rows contain text with optional ANSI styling.
pub fn convert_jsonl(input: &Path, out: &mut dyn Write, c: &Convert) -> Result<usize, String> {
    if c.cols == 0 || c.rows == Some(0) || c.dt_ns == 0 {
        return Err("conversion requires positive dimensions and frame spacing".into());
    }
    let file = std::fs::File::open(input).map_err(|e| format!("cannot read {}: {e}", input.display()))?;
    let mut seq = 0u64;
    let mut rows = c.rows;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let Some(vp) = viewport(&line)? else { continue };
        let n = *rows.get_or_insert(vp.len());
        if n == 0 {
            return Err("empty viewport".into());
        }
        if seq == 0 {
            let note = format!("{} · converted from {} with dt_ms={}", c.note, input.file_name().unwrap_or_default().to_string_lossy(), c.dt_ns / 1_000_000);
            writeln!(out, "{}", header(c.name, c.cols, n, "viewport-jsonl", note.trim_start_matches(" · "))).map_err(|e| e.to_string())?;
        }
        let screen = Screen::from_ansi_rows(&vp.join("\n"), c.cols, n);
        writeln!(out, "{}", frame(&screen, seq, seq.checked_mul(c.dt_ns).ok_or("converted timestamp overflow")?, Some(&vp), true)).map_err(|e| e.to_string())?;
        seq += 1;
    }
    if seq == 0 {
        return Err("no viewport rows in input".into());
    }
    Ok(seq as usize)
}

pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: timespec is a plain C struct and CLOCK_MONOTONIC is always available on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Drive a recorder from the same owned terminal as the MCP stream. Frame times and
/// fixture oracle events share CLOCK_MONOTONIC. Idle ticks let the engine fire its wakes.
pub fn capture(
    program: &[String], cols: u16, rows: u16, duration: Option<std::time::Duration>,
    oracle: Option<&Path>, cancelled: &std::sync::atomic::AtomicBool,
    mut tick: impl FnMut(Option<Screen>, u64) -> Result<(), String>,
) -> Result<(), String> {
    crate::stream::validate(program, cols, rows)?;
    use std::sync::atomic::Ordering;
    let start = monotonic_ns();
    let mut args = vec!["env".into(), format!("TUISEE_T0_NS={start}")];
    if let Some(path) = oracle {
        let path = std::path::absolute(path).map_err(|error| error.to_string())?;
        args.push(format!("TUISEE_ORACLE={}", path.display()));
    }
    args.extend_from_slice(program);
    let handle = std::cell::OnceCell::new();
    let mut quit_at = None;
    crate::tui_test::run_with_input(&args, cols, rows, cancelled,
        |input| { let _ = handle.set(input); Ok(()) },
        |screen, _| {
            let now = monotonic_ns().saturating_sub(start);
            if duration.is_some_and(|limit| std::time::Duration::from_nanos(now) >= limit) {
                if oracle.is_some() && quit_at.is_none() {
                    // Fixtures can flush their oracle on q before session teardown.
                    if let Some(input) = handle.get() { let _ = input.dispatch(None, Some("q"), None); }
                    quit_at = Some(now);
                } else if quit_at.is_none_or(|at| now.saturating_sub(at) >= 200_000_000) {
                    cancelled.store(true, Ordering::Relaxed);
                }
            }
            tick(screen, now)
        })
}
