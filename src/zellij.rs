//! Zellij CLI: list terminal panes, dump one pane's viewport with styling.

use std::process::Command;

use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Pane {
    /// `terminal_<n>`
    pub id: String,
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    pub focused: bool,
    pub floating: bool,
    pub exited: bool,
    pub tab: String,
    /// (row, col) of the visible cursor.
    pub cursor: Option<(usize, usize)>,
    pub command: Option<String>,
    /// The pane this process runs in.
    pub is_self: bool,
}

/// Prefer the user-installed CLI even in a non-login SSH environment.
pub(crate) fn executable() -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default().join(".local/bin/zellij");
    if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) { path } else { "zellij".into() }
}

pub(crate) fn zellij(session: Option<&str>, args: &[&str]) -> Result<String, String> {
    // Coreutils timeout owns termination/reaping; no detached PID-kill race.
    let mut cmd = Command::new("timeout");
    cmd.args(["--kill-after=0.5s", "3s"]).arg(executable());
    match session {
        Some(s) => {
            cmd.args(["--session", s]);
        }
        None if std::env::var_os("ZELLIJ_SESSION_NAME").is_none() => {
            return Err("not running inside Zellij: pass `session` (see `zellij list-sessions`)".into());
        }
        None => {}
    }
    let out = cmd.args(args).output().map_err(|e| format!("cannot run zellij: {e}"))?;
    if matches!(out.status.code(), Some(124 | 137)) {
        return Err("zellij command timed out; input effects may be unknown: observe before further input".into());
    }
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("zellij {} failed: {}", args.join(" "), err.trim()));
    }
    String::from_utf8(out.stdout).map_err(|_| "zellij printed non-UTF-8 output".into())
}

pub fn panes(session: Option<&str>) -> Result<Vec<Pane>, String> {
    let json = zellij(session, &["action", "list-panes", "--all", "--json"])?;
    let list: Vec<Value> = serde_json::from_str(&json).map_err(|e| format!("unexpected list-panes output: {e}"))?;
    let me = std::env::var("ZELLIJ_PANE_ID").ok().filter(|_| session.is_none() || session == std::env::var("ZELLIJ_SESSION_NAME").ok().as_deref());
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
    let flag = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    Ok(list
        .iter()
        .filter(|p| !flag(p, "is_plugin"))
        .map(|p| {
            let n = num(p, "id");
            let cursor = p.get("cursor_coordinates_in_pane").and_then(Value::as_array).and_then(|a| {
                Some((a.get(1)?.as_u64()? as usize, a.first()?.as_u64()? as usize)) // reported as [x, y]
            });
            Pane {
                id: format!("terminal_{n}"),
                title: text(p, "title").unwrap_or_default(),
                cols: num(p, "pane_content_columns"),
                rows: num(p, "pane_content_rows"),
                focused: flag(p, "is_focused"),
                floating: flag(p, "is_floating"),
                exited: flag(p, "exited"),
                tab: text(p, "tab_name").unwrap_or_default(),
                cursor,
                command: text(p, "pane_command").or_else(|| text(p, "terminal_command")),
                is_self: me.as_deref() == Some(&n.to_string()),
            }
        })
        .collect())
}

/// Accepts `terminal_3` or `3`.
pub fn normalize(pane: &str) -> String {
    let p = pane.trim();
    if p.chars().all(|c| c.is_ascii_digit()) { format!("terminal_{p}") } else { p.to_string() }
}

pub fn dump(session: Option<&str>, pane: &str) -> Result<String, String> {
    zellij(session, &["action", "dump-screen", "--pane-id", pane, "--ansi"])
}
