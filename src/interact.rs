//! Explicit pane input and a bounded literal wait. No engine, no retry, no pane cleanup.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::frames::Subscriber;
use crate::screen::Screen;
use crate::zellij;

const MAX_TEXT: usize = 4096;

pub fn input(session: Option<&str>, pane: &str, keys: &[String], text: Option<&str>) -> Result<Value, String> {
    if !keys.is_empty() && text.is_some() {
        return Err("give keys or text, not both".into());
    }
    if keys.is_empty() && text.is_none() {
        return Err("give one key action or literal text".into());
    }
    if !keys.is_empty() {
        if keys.len() != 1 {
            return Err("exactly one key per action; observe before the next input".into());
        }
        for key in keys {
            if key.trim().is_empty() || key.len() > 64 || key.chars().any(|c| c.is_control()) {
                return Err(format!("refusing key name {key:?}"));
            }
        }
        let pane = target(session, pane)?;
        zellij::zellij(session, &["action", "send-keys", "--pane-id", &pane.id, "--", &keys[0]])?;
        return Ok(json!({
            "stage": "backend-dispatched",
            "effect": "unknown",
            "session": session,
            "pane": pane.id,
            "action": "send-keys",
            "keys": keys,
        }));
    }
    let text = text.unwrap();
    if text.is_empty() {
        return Err("text cannot be empty".into());
    }
    if text.len() > MAX_TEXT {
        return Err(format!("text longer than {MAX_TEXT} bytes"));
    }
    if text.chars().any(|c| c.is_control()) {
        return Err("text contains a control character".into());
    }
    let pane = target(session, pane)?;
    zellij::zellij(session, &["action", "write-chars", "--pane-id", &pane.id, "--", text])?;
    Ok(json!({
        "stage": "backend-dispatched",
        "effect": "unknown",
        "session": session,
        "pane": pane.id,
        "action": "write-chars",
    }))
}

pub fn wait(session: Option<&str>, pane: &str, contains: &str, timeout_ms: u64) -> Result<Value, String> {
    if contains.is_empty() || contains.len() > 256 {
        return Err("contains must have 1..=256 bytes".into());
    }
    if !(1..=10_000).contains(&timeout_ms) {
        return Err("timeout_ms must be 1..=10000".into());
    }
    let pane = target(session, pane)?;
    let sub = Subscriber::start(session, &pane.id)?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut screen = visible_dump(session, &pane)?;
    if screen.contains(contains) {
        return Ok(wait_value(&pane.id, session, contains, true, false, screen));
    }
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if left.is_zero() {
            break;
        }
        match sub.rx.recv_timeout(left) {
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("pane subscription closed before a match; no readiness claim".into());
            }
        }
        // Buffered subscription frames can be older than the initial dump.
        // Events only wake a confirming current-screen read.
        let current = target(session, &pane.id)?;
        let next = visible_dump(session, &current)?;
        if next.contains(contains) {
            return Ok(wait_value(&pane.id, session, contains, true, false, next));
        }
        screen = next;
    }
    Ok(wait_value(&pane.id, session, contains, false, true, screen))
}

fn wait_value(pane: &str, session: Option<&str>, contains: &str, matched: bool, timed_out: bool, screen: String) -> Value {
    json!({
        "matched": matched,
        "timed_out": timed_out,
        "contains": contains,
        "session": session,
        "pane": pane,
        "text": screen,
    })
}

pub(crate) fn target(session: Option<&str>, pane: &str) -> Result<zellij::Pane, String> {
    let id = zellij::normalize(pane);
    if id == "terminal_" || pane.trim().is_empty() {
        return Err("pane is required".into());
    }
    let panes = zellij::panes(session)?;
    let pane = panes.into_iter().find(|p| p.id == id).ok_or_else(|| format!("pane {id} not found"))?;
    if pane.exited {
        return Err(format!("pane {id} has exited"));
    }
    if pane.is_self {
        return Err(format!("refusing this agent's own pane {id}"));
    }
    if pane.cols == 0 || pane.rows == 0 {
        return Err(format!("pane {id} has no viewport"));
    }
    Ok(pane)
}

fn visible_dump(session: Option<&str>, pane: &zellij::Pane) -> Result<String, String> {
    let dump = zellij::dump(session, &pane.id)?;
    Ok(visible_rows(&dump.split('\n').map(str::to_string).collect::<Vec<_>>(), pane.cols, pane.rows))
}

fn visible_rows(rows: &[String], cols: usize, height: usize) -> String {
    let screen = Screen::from_ansi_rows(&rows.join("\n"), cols, height);
    (0..screen.rows).map(|r| screen.text(r, 0, screen.cols.saturating_sub(1))).collect::<Vec<_>>().join("\n")
}
