//! Zellij CLI: list terminal and plugin panes, dump one pane's viewport with styling.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Pane {
    /// `terminal_<n>` or `plugin_<n>`
    pub id: String,
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    pub focused: bool,
    pub floating: bool,
    pub exited: bool,
    pub is_plugin: bool,
    pub is_suppressed: bool,
    pub plugin_url: Option<String>,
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

/// A private Zellij server directory: sockets, cache and config live under it, never in the user's.
static ISOLATION: OnceLock<PathBuf> = OnceLock::new();

/// Route every Zellij command this process runs to a private, throwaway server directory.
///
/// Sets `ZELLIJ_SOCKET_DIR`, `XDG_CACHE_HOME` and an empty `ZELLIJ_CONFIG_FILE` on each Zellij child and
/// strips the `ZELLIJ*` variables that name an enclosing session, so nothing reaches a live session.
/// Idempotent; the directory and every session in it are removed when the process exits normally, and
/// directories left by dead processes are swept on the next call.
pub fn isolate() -> Result<&'static Path, String> {
    if let Some(dir) = ISOLATION.get() {
        return Ok(dir);
    }
    sweep_stale();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let dir = PathBuf::from("/tmp").join(format!("jsx-{}-{nanos:x}", std::process::id()));
    std::fs::create_dir_all(dir.join("cache")).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    std::fs::write(dir.join("config.kdl"), "").map_err(|e| e.to_string())?;
    let dir = ISOLATION.get_or_init(|| dir);
    // SAFETY: registering a plain extern "C" function; it only runs child processes and removes files.
    unsafe { libc::atexit(teardown) };
    Ok(dir)
}

/// The private server directory, once `isolate` has run.
pub fn isolated() -> Option<&'static Path> {
    ISOLATION.get().map(PathBuf::as_path)
}

/// Point a Zellij child process at the private server directory, when one is active.
pub fn apply_isolation(cmd: &mut Command) {
    if let Some(dir) = isolated() {
        cmd.env_remove("ZELLIJ").env_remove("ZELLIJ_SESSION_NAME").env_remove("ZELLIJ_PANE_ID");
        cmd.env("ZELLIJ_SOCKET_DIR", dir).env("XDG_CACHE_HOME", dir.join("cache")).env("ZELLIJ_CONFIG_FILE", dir.join("config.kdl"));
    }
}

/// A `Command` for the Zellij CLI under the active isolation.
pub(crate) fn command() -> Command {
    let mut cmd = Command::new(executable());
    apply_isolation(&mut cmd);
    cmd
}

fn kill_all_in(dir: &Path) {
    let mut cmd = Command::new(executable());
    cmd.env("ZELLIJ_SOCKET_DIR", dir).env("XDG_CACHE_HOME", dir.join("cache")).env("ZELLIJ_CONFIG_FILE", dir.join("config.kdl"));
    cmd.env_remove("ZELLIJ").env_remove("ZELLIJ_SESSION_NAME").env_remove("ZELLIJ_PANE_ID");
    let _ = cmd.args(["kill-all-sessions", "--yes"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    let _ = std::fs::remove_dir_all(dir);
}

extern "C" fn teardown() {
    if let Some(dir) = ISOLATION.get() {
        kill_all_in(dir);
    }
}

/// Remove `/tmp/jsx-<pid>-*` directories whose process is gone (a killed or crashed test run).
fn sweep_stale() {
    let Ok(entries) = std::fs::read_dir("/tmp") else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("jsx-").and_then(|r| r.split('-').next()).and_then(|p| p.parse::<i32>().ok()) else { continue };
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive && entry.path().join("config.kdl").exists() {
            kill_all_in(&entry.path());
        }
    }
}

pub(crate) fn zellij(session: Option<&str>, args: &[&str]) -> Result<String, String> {
    // Coreutils timeout owns termination/reaping; no detached PID-kill race.
    let mut cmd = Command::new("timeout");
    apply_isolation(&mut cmd);
    cmd.args(["--kill-after=0.5s", "3s"]).arg(executable());
    match session {
        Some(s) => {
            cmd.args(["--session", s]);
        }
        None if isolated().is_some() || std::env::var_os("ZELLIJ_SESSION_NAME").is_none() => {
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

pub(crate) fn self_pane_id(session: Option<&str>) -> Option<String> {
    std::env::var("ZELLIJ_PANE_ID")
        .ok()
        .filter(|_| isolated().is_none())
        .filter(|_| session.is_none() || session == std::env::var("ZELLIJ_SESSION_NAME").ok().as_deref())
}

pub fn parse_panes(json: &str, me: Option<&str>) -> Result<Vec<Pane>, String> {
    let list: Vec<Value> = serde_json::from_str(json).map_err(|e| format!("unexpected list-panes output: {e}"))?;
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
    let flag = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    Ok(list
        .iter()
        .map(|p| {
            let n = num(p, "id");
            let is_plugin = flag(p, "is_plugin");
            let is_suppressed = flag(p, "is_suppressed");
            let id = if is_plugin { format!("plugin_{n}") } else { format!("terminal_{n}") };
            let cursor = p.get("cursor_coordinates_in_pane").and_then(Value::as_array).and_then(|a| {
                Some((a.get(1)?.as_u64()? as usize, a.first()?.as_u64()? as usize)) // reported as [x, y]
            });
            let n_str = n.to_string();
            Pane {
                id,
                title: text(p, "title").unwrap_or_default(),
                cols: num(p, "pane_content_columns"),
                rows: num(p, "pane_content_rows"),
                focused: flag(p, "is_focused"),
                floating: flag(p, "is_floating"),
                exited: flag(p, "exited"),
                is_plugin,
                is_suppressed,
                plugin_url: text(p, "plugin_url"),
                tab: text(p, "tab_name").unwrap_or_default(),
                cursor,
                command: text(p, "pane_command").or_else(|| text(p, "terminal_command")),
                is_self: !is_plugin && me == Some(n_str.as_str()),
            }
        })
        .collect())
}

fn all_panes(session: Option<&str>) -> Result<Vec<Pane>, String> {
    let json = zellij(session, &["action", "list-panes", "--all", "--json"])?;
    let me = self_pane_id(session);
    parse_panes(&json, me.as_deref())
}

pub fn panes(session: Option<&str>) -> Result<Vec<Pane>, String> {
    Ok(all_panes(session)?.into_iter().filter(|p| !p.is_suppressed).collect())
}

pub fn find_pane(session: Option<&str>, pane: &str) -> Result<Pane, String> {
    let id = normalize(pane);
    if id.is_empty() || id == "terminal_" || id == "plugin_" {
        return Err("pane is required".into());
    }
    let all = all_panes(session)?;
    if let Some(p) = all.iter().find(|p| p.id == id) {
        if p.is_suppressed {
            return Err(format!("pane {id} is suppressed"));
        }
        return Ok(p.clone());
    }
    let visible: Vec<&str> = all.iter().filter(|p| !p.is_suppressed).map(|p| p.id.as_str()).collect();
    if visible.is_empty() {
        Err(format!("pane {id} not found (no visible panes)"))
    } else {
        Err(format!("pane {id} not found; visible panes: {}", visible.join(", ")))
    }
}

/// Accepts `terminal_3`, `plugin_0`, or `3` (`terminal_3`).
pub fn normalize(pane: &str) -> String {
    let p = pane.trim();
    if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) { format!("terminal_{p}") } else { p.to_string() }
}

pub fn dump(session: Option<&str>, pane: &str) -> Result<String, String> {
    let id = normalize(pane);
    let out = zellij(session, &["action", "dump-screen", "--pane-id", &id, "--ansi"])?;
    if id.starts_with("plugin_") && out.trim() == "\x1b[m" {
        find_pane(session, &id)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_preserves_prefixed_ids_and_coerces_digits_only() {
        assert_eq!(normalize("3"), "terminal_3");
        assert_eq!(normalize(" 0 "), "terminal_0");
        assert_eq!(normalize("terminal_3"), "terminal_3");
        assert_eq!(normalize("plugin_0"), "plugin_0");
        assert_eq!(normalize(""), "");
        assert_eq!(normalize("   "), "");
    }

    #[test]
    fn parse_panes_distinguishes_terminal_and_plugin_ids_and_is_self() {
        let raw = r#"[
            {
                "id": 0,
                "is_plugin": true,
                "is_suppressed": true,
                "plugin_url": "file:/tmp/example.wasm",
                "title": "(.) - file:/tmp/example.wasm",
                "pane_content_columns": 58,
                "pane_content_rows": 17,
                "is_focused": false,
                "is_floating": false,
                "exited": false,
                "tab_name": "Tab #1"
            },
            {
                "id": 0,
                "is_plugin": false,
                "is_suppressed": false,
                "plugin_url": null,
                "title": "fish",
                "pane_content_columns": 120,
                "pane_content_rows": 38,
                "is_focused": true,
                "is_floating": false,
                "exited": false,
                "tab_name": "Tab #1",
                "pane_command": "/usr/bin/fish",
                "cursor_coordinates_in_pane": [2, 23]
            }
        ]"#;
        let parsed = parse_panes(raw, Some("0")).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "plugin_0");
        assert!(parsed[0].is_plugin);
        assert!(parsed[0].is_suppressed);
        assert_eq!(parsed[0].plugin_url.as_deref(), Some("file:/tmp/example.wasm"));
        assert!(!parsed[0].is_self);

        assert_eq!(parsed[1].id, "terminal_0");
        assert!(!parsed[1].is_plugin);
        assert!(!parsed[1].is_suppressed);
        assert!(parsed[1].is_self);
        assert_eq!(parsed[1].cursor, Some((23, 2)));
    }
}
