//! Frames files: the NDJSON recording format the watch harness and the gauntlet share
//! (entrant spec section 4.1 frames, with a header line and `reset` lines).
//!
//! The recorder timestamps a live `zellij subscribe` stream in an owned, throwaway Zellij session.
//! The converter imports saved subscribe streams with explicit synthetic frame spacing.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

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

/// Viewport rows of one `pane_update` event, or `None` for any other line.
fn viewport(line: &str) -> Result<Option<Vec<String>>, String> {
    let v: Value = serde_json::from_str(line).map_err(|e| format!("bad jsonl line: {e}"))?;
    if v.get("event").and_then(Value::as_str) != Some("pane_update") {
        return Ok(None);
    }
    let rows = v.get("viewport").and_then(Value::as_array).ok_or("pane_update without viewport")?;
    Ok(Some(rows.iter().map(|r| r.as_str().unwrap_or_default().to_string()).collect()))
}

pub struct Convert<'a> {
    pub cols: usize,
    /// Defaults to the row count of the first event.
    pub rows: Option<usize>,
    pub dt_ns: u64,
    pub name: &'a str,
    pub note: &'a str,
}

/// Convert a saved `zellij subscribe --format json --ansi` stream. Every `pane_update` becomes one
/// frame at `seq × dt_ns`; the first is the prime frame.
pub fn convert_zellij_jsonl(input: &Path, out: &mut dyn Write, c: &Convert) -> Result<usize, String> {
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
            return Err("pane_update has an empty viewport".into());
        }
        if seq == 0 {
            let note = format!("{} · converted from {} with dt_ms={}", c.note, input.file_name().unwrap_or_default().to_string_lossy(), c.dt_ns / 1_000_000);
            writeln!(out, "{}", header(c.name, c.cols, n, "zellij-subscribe", note.trim_start_matches(" · "))).map_err(|e| e.to_string())?;
        }
        let screen = Screen::from_ansi_rows(&vp.join("\n"), c.cols, n);
        writeln!(out, "{}", frame(&screen, seq, seq.checked_mul(c.dt_ns).ok_or("converted timestamp overflow")?, Some(&vp), true)).map_err(|e| e.to_string())?;
        seq += 1;
    }
    if seq == 0 {
        return Err("no pane_update events in input".into());
    }
    Ok(seq as usize)
}

pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: timespec is a plain C struct and CLOCK_MONOTONIC is always available on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Pane size of a fixture session unless the caller picks one.
pub const FIXTURE_SIZE: (u16, u16) = (100, 30);

/// An owned throwaway Zellij session (real server, real client, private socket dir) whose only pane
/// runs a fixture. Killed on drop.
pub struct FixtureSession {
    pub session: String,
    pub pane: crate::zellij::Pane,
    inner: crate::sandbox::Session,
}

impl FixtureSession {
    /// The fixture gets `TUISEE_T0_NS` (`t0`, the caller's CLOCK_MONOTONIC zero) and, when given,
    /// `TUISEE_ORACLE`, so an oracle it writes shares the frames' clock. The corresponding
    pub fn start(fixture: &[String], t0: u64, oracle: Option<&Path>) -> Result<FixtureSession, String> {
        Self::start_sized(fixture, t0, oracle, FIXTURE_SIZE)
    }

    pub fn start_sized(fixture: &[String], t0: u64, oracle: Option<&Path>, (cols, rows): (u16, u16)) -> Result<FixtureSession, String> {
        let mut spec = crate::sandbox::Spec::new(fixture.iter().cloned(), cols, rows);
        spec.env.push(("TUISEE_T0_NS".into(), t0.to_string()));
        if let Some(o) = oracle {
            spec.env.push(("TUISEE_ORACLE".into(), o.display().to_string()));
        }
        let inner = crate::sandbox::Session::start(&spec)?;
        Ok(FixtureSession { session: inner.name.clone(), pane: inner.pane.clone(), inner })
    }

    /// Ask the fixture to quit (it may be writing an oracle); killing the session would only SIGHUP it.
    pub fn send_quit(&self) {
        let _ = self.inner.write_chars("q");
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// A running `zellij subscribe`: each `pane_update` arrives as (receive time, viewport rows).
/// The channel closes when the subscriber exits (pane gone or Zellij down).
pub struct Subscriber {
    child: std::process::Child,
    pub rx: std::sync::mpsc::Receiver<(u64, Vec<String>)>,
}

impl Subscriber {
    pub fn start(session: Option<&str>, pane: &str) -> Result<Subscriber, String> {
        let mut cmd = crate::zellij::command();
        if let Some(s) = session {
            cmd.args(["--session", s]);
        }
        let mut child = cmd
            .args(["subscribe", "--pane-id", pane, "--format", "json", "--ansi"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot run zellij subscribe: {e}"))?;
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let at = monotonic_ns();
                match viewport(&line) {
                    Ok(Some(vp)) => {
                        if tx.send((at, vp)).is_err() {
                            break;
                        }
                    }
                    _ => continue,
                }
            }
        });
        Ok(Subscriber { child, rx })
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `pane_id` and viewport rows of one `pane_update` event, or `None` for any other line.
fn pane_viewport(line: &str) -> Option<(String, Vec<String>)> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("event").and_then(Value::as_str) != Some("pane_update") {
        return None;
    }
    let pane = v.get("pane_id").and_then(Value::as_str)?.to_string();
    let rows = v.get("viewport").and_then(Value::as_array)?;
    Some((pane, rows.iter().map(|r| r.as_str().unwrap_or_default().to_string()).collect()))
}

/// One `zellij subscribe` over several panes: each `pane_update` arrives as (receive time, pane id,
/// viewport rows). The channel closes when the subscriber exits.
pub struct MultiSubscriber {
    child: std::process::Child,
    pub rx: std::sync::mpsc::Receiver<(u64, String, Vec<String>)>,
}

impl MultiSubscriber {
    pub fn start(session: Option<&str>, panes: &[String]) -> Result<MultiSubscriber, String> {
        if panes.is_empty() {
            return Err("no panes to subscribe to".into());
        }
        let mut cmd = crate::zellij::command();
        if let Some(s) = session {
            cmd.args(["--session", s]);
        }
        let mut child = cmd
            .args(["subscribe", "--format", "json", "--ansi", "--pane-id"])
            .args(panes)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot run zellij subscribe: {e}"))?;
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let at = monotonic_ns();
                if let Some((pane, vp)) = pane_viewport(&line)
                    && tx.send((at, pane, vp)).is_err()
                {
                    break;
                }
            }
        });
        Ok(MultiSubscriber { child, rx })
    }
}

impl Drop for MultiSubscriber {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Record<'a> {
    /// Fixture command line, run as the only pane of an owned throwaway session.
    pub fixture: Vec<String>,
    /// Pane size in cells; default [`FIXTURE_SIZE`].
    pub size: Option<(u16, u16)>,
    pub duration: Duration,
    pub name: &'a str,
    pub note: &'a str,
    /// Passed to the fixture as `TUISEE_ORACLE`.
    pub oracle: Option<&'a Path>,
}

/// Run a fixture in an owned Zellij session and record its pane for `duration`.
pub fn record(out: &mut dyn Write, r: &Record) -> Result<usize, String> {
    let t0 = monotonic_ns();
    let fx = FixtureSession::start_sized(&r.fixture, t0, r.oracle, r.size.unwrap_or(FIXTURE_SIZE))?;
    let (cols, rows) = (fx.pane.cols, fx.pane.rows);
    let sub = Subscriber::start(Some(&fx.session), &fx.pane.id)?;
    let note = format!("{} · {cols}x{rows} pane {} in session {}; fixture {:?}", r.note, fx.pane.id, fx.session, r.fixture);
    writeln!(out, "{}", header(r.name, cols, rows, "tuisee-record", note.trim_start_matches(" · "))).map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + r.duration;
    let mut seq = 0u64;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let Ok((at, vp)) = sub.rx.recv_timeout(left) else { break };
        let screen = Screen::from_ansi_rows(&vp.join("\n"), cols, rows);
        writeln!(out, "{}", frame(&screen, seq, at - t0, Some(&vp), true)).map_err(|e| e.to_string())?;
        seq += 1;
    }
    fx.send_quit();
    drop(sub);
    if seq == 0 {
        return Err("no frames received from the fixture pane".into());
    }
    Ok(seq as usize)
}
