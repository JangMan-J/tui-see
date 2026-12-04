//! External session discovery, observation, and input for running Zellij panes.
//! Never gates on `$ZELLIJ` or any environment variable: targets sessions explicitly via `--session`.

use crate::screen::Screen;
use crate::tui_test::{InputHandle, validate_key};
use serde_json::Value;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct PaneInfo {
    pub name: String,
    pub session: String,
    pub pane_id: String,
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    pub focused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
}

#[derive(Clone, Debug)]
struct PaneSnapshot {
    pane_id: String,
    cols: usize,
    rows: usize,
    cursor: Option<(usize, usize)>,
    exited: bool,
    focused: bool,
    title: String,
    tab: Option<String>,
}

pub(crate) fn is_zellij_target(name: &str) -> bool {
    name.starts_with("zellij:")
}

fn find_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ZELLIJ_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("zellij"))
                .find(|path| path.is_file())
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".local/bin/zellij"))
                .filter(|path| path.is_file())
        })
}

fn run_command(
    binary: &Path,
    args: &[&str],
    cancelled: Option<&AtomicBool>,
) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .env_remove("ZELLIJ")
        .env_remove("ZELLIJ_SESSION_NAME")
        .env_remove("ZELLIJ_PANE_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|error| format!("start {}: {error}", binary.display()))?;
    let mut stdout = child.stdout.take().ok_or("zellij stdout unavailable")?;
    let mut stderr = child.stderr.take().ok_or("zellij stderr unavailable")?;
    let out_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let err_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed))
            || Instant::now() >= deadline
        {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            return Err("zellij command cancelled or timed out".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait for zellij: {error}"));
            }
        }
    };
    let stdout = out_reader
        .join()
        .map_err(|_| "zellij stdout reader failed")?
        .map_err(|error| format!("read zellij stdout: {error}"))?;
    let stderr = err_reader
        .join()
        .map_err(|_| "zellij stderr reader failed")?
        .map_err(|error| format!("read zellij stderr: {error}"))?;
    if !status.success() {
        let msg = String::from_utf8_lossy(&stderr).trim().to_string();
        return Err(if msg.is_empty() {
            format!("zellij {} failed with {status}", args.join(" "))
        } else {
            format!("zellij failed: {msg}")
        });
    }
    Ok(stdout)
}

fn session_panes(
    binary: &Path,
    session: &str,
    cancelled: Option<&AtomicBool>,
) -> Result<Vec<PaneSnapshot>, String> {
    let bytes = run_command(
        binary,
        &["--session", session, "action", "list-panes", "-a", "-j"],
        cancelled,
    )?;
    let panes: Vec<Value> = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid zellij list-panes json: {error}"))?;
    let mut out = Vec::new();
    for pane in panes {
        if pane["is_plugin"] == true {
            continue;
        }
        let Some(id) = pane["id"].as_u64() else {
            continue;
        };
        let cols = pane["pane_content_columns"]
            .as_u64()
            .or_else(|| pane["pane_columns"].as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(80);
        let rows = pane["pane_content_rows"]
            .as_u64()
            .or_else(|| pane["pane_rows"].as_u64())
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n > 0)
            .unwrap_or(24);
        let cursor = pane["cursor_coordinates_in_pane"]
            .as_object()
            .and_then(|obj| {
                let col = usize::try_from(obj.get("x")?.as_u64()?).ok()?;
                let row = usize::try_from(obj.get("y")?.as_u64()?).ok()?;
                (row < rows && col < cols).then_some((row, col))
            });
        out.push(PaneSnapshot {
            pane_id: format!("terminal_{id}"),
            cols,
            rows,
            cursor,
            exited: pane["exited"] == true,
            focused: pane["is_focused"] == true,
            title: pane["title"].as_str().unwrap_or("").to_string(),
            tab: pane["tab_name"].as_str().map(str::to_string),
        });
    }
    Ok(out)
}

/// Discover live terminal panes across running Zellij sessions without requiring `$ZELLIJ`.
pub(crate) fn list_panes() -> Vec<PaneInfo> {
    let Some(binary) = find_binary() else {
        return Vec::new();
    };
    let Ok(bytes) = run_command(&binary, &["list-sessions", "-s", "-n"], None) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut result = Vec::new();
    for session in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Ok(panes) = session_panes(&binary, session, None) else {
            continue;
        };
        for pane in panes.into_iter().filter(|pane| !pane.exited) {
            result.push(PaneInfo {
                name: format!("zellij:{session}:{}", pane.pane_id),
                session: session.to_string(),
                pane_id: pane.pane_id,
                title: pane.title,
                cols: pane.cols,
                rows: pane.rows,
                focused: pane.focused,
                tab: pane.tab,
            });
        }
    }
    result
}

fn parse_target(target: &str) -> Result<(&str, Option<String>), String> {
    let rest = target
        .strip_prefix("zellij:")
        .ok_or_else(|| format!("not a zellij target: {target:?}"))?;
    if rest.is_empty() {
        return Err("zellij target must be zellij:<session> or zellij:<session>:<pane>".into());
    }
    if let Some((session, pane)) = rest.rsplit_once(':') {
        if session.is_empty() || pane.is_empty() {
            return Err(format!("invalid zellij target {target:?}"));
        }
        let normalized = if pane.starts_with("terminal_") {
            pane.to_string()
        } else if pane.chars().all(|ch| ch.is_ascii_digit()) {
            format!("terminal_{pane}")
        } else {
            return Err(format!(
                "zellij pane must be terminal_<id> or numeric id, got {pane:?}"
            ));
        };
        Ok((session, Some(normalized)))
    } else {
        Ok((rest, None))
    }
}

fn resolve_pane(
    binary: &Path,
    session: &str,
    requested_pane: Option<&str>,
    cancelled: Option<&AtomicBool>,
) -> Result<PaneSnapshot, String> {
    let panes = session_panes(binary, session, cancelled)?;
    if let Some(id) = requested_pane {
        panes
            .into_iter()
            .find(|pane| pane.pane_id == id)
            .ok_or_else(|| format!("unknown zellij pane {id:?} in session {session:?}"))
    } else {
        panes
            .iter()
            .find(|pane| pane.focused && !pane.exited)
            .or_else(|| panes.iter().find(|pane| !pane.exited))
            .cloned()
            .ok_or_else(|| format!("no active terminal pane in zellij session {session:?}"))
    }
}

fn map_zellij_key(token: &str) -> Result<String, String> {
    validate_key(token)?;
    let parts: Vec<_> = token.split('+').collect();
    let (key, modifiers) = parts.split_last().ok_or("key must not be empty")?;
    let mut out = Vec::with_capacity(parts.len());
    for modifier in modifiers {
        let mapped = match modifier.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Ctrl",
            "alt" | "option" | "meta" => "Alt",
            "shift" => "Shift",
            "super" | "command" | "cmd" | "win" | "windows" => "Super",
            "hyper" => "Hyper",
            other => {
                return Err(format!("unsupported zellij key modifier {other:?}"));
            }
        };
        out.push(mapped.to_string());
    }
    let lower = key.to_ascii_lowercase();
    let mapped_key = match lower.as_str() {
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "insert" => "Insert".to_string(),
        "delete" => "Delete".to_string(),
        "backspace" => "Backspace".to_string(),
        "tab" => "Tab".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "space" => "Space".to_string(),
        "escape" | "esc" => "Esc".to_string(),
        _ if lower.starts_with('f') && lower[1..].parse::<u8>().is_ok() => lower.to_ascii_uppercase(),
        _ => (*key).to_string(),
    };
    out.push(mapped_key);
    Ok(out.join(" "))
}

fn capture_pane_screen(
    binary: &Path,
    session: &str,
    pane: &PaneSnapshot,
    cancelled: &AtomicBool,
) -> Result<Screen, String> {
    let bytes = run_command(
        binary,
        &[
            "--session",
            session,
            "action",
            "dump-screen",
            "--pane-id",
            &pane.pane_id,
            "--ansi",
        ],
        Some(cancelled),
    )?;
    let mut screen = Screen::from_viewport_bytes(&bytes, pane.cols, pane.rows)?;
    screen.cursor = pane.cursor;
    Ok(screen)
}

/// Observe and drive an existing Zellij pane without owning its lifetime.
pub(crate) fn attach_with_input(
    target: &str,
    cancelled: &AtomicBool,
    on_ready: impl FnOnce(InputHandle) -> Result<(), String>,
    mut on_tick: impl FnMut(Option<Screen>, u64) -> Result<(), String>,
) -> Result<(), String> {
    let binary = find_binary().ok_or("zellij executable not found on PATH or ~/.local/bin")?;
    let (session, requested_pane) = parse_target(target)?;
    let initial_pane = resolve_pane(&binary, session, requested_pane.as_deref(), Some(cancelled))?;
    let pane_id = initial_pane.pane_id.clone();
    let canonical = format!("zellij:{session}:{pane_id}");
    let mut last = capture_pane_screen(&binary, session, &initial_pane, cancelled)?;
    let ended = initial_pane.exited;

    let cmd_bin = binary.clone();
    let cmd_session = session.to_string();
    let cmd_pane = pane_id.clone();
    let handle = InputHandle::from_custom(
        canonical,
        Arc::new(move |key, text, click| {
            if let Some(key) = key {
                let mapped = map_zellij_key(key)?;
                run_command(
                    &cmd_bin,
                    &[
                        "--session",
                        &cmd_session,
                        "action",
                        "send-keys",
                        "--pane-id",
                        &cmd_pane,
                        &mapped,
                    ],
                    None,
                )
                .map(|_| ())
            } else if let Some(text) = text {
                run_command(
                    &cmd_bin,
                    &[
                        "--session",
                        &cmd_session,
                        "action",
                        "write-chars",
                        "--pane-id",
                        &cmd_pane,
                        "--",
                        text,
                    ],
                    None,
                )
                .map(|_| ())
            } else {
                let (row, col) = click.ok_or("supply exactly one of key, text, or click")?;
                let pane = resolve_pane(&cmd_bin, &cmd_session, Some(&cmd_pane), None)?;
                if row >= pane.rows || col >= pane.cols {
                    return Err(format!(
                        "click row {row}, col {col} is outside the {}x{} viewport",
                        pane.cols, pane.rows
                    ));
                }
                let seq = format!("\x1b[<0;{};{}M\x1b[<0;{};{}m", col + 1, row + 1, col + 1, row + 1);
                let byte_args: Vec<String> = seq.bytes().map(|b| b.to_string()).collect();
                let mut args = vec![
                    "--session",
                    &cmd_session,
                    "action",
                    "write",
                    "--pane-id",
                    &cmd_pane,
                    "--",
                ];
                args.extend(byte_args.iter().map(String::as_str));
                run_command(&cmd_bin, &args, None).map(|_| ())
            }
        }),
    );

    struct Revoke(InputHandle);
    impl Drop for Revoke {
        fn drop(&mut self) {
            self.0.disable();
        }
    }
    let _revoke = Revoke(handle.clone());
    if cancelled.load(Ordering::Relaxed) {
        return Ok(());
    }
    on_ready(handle)?;
    on_tick(Some(last.clone()), 0)?;
    if ended {
        return Ok(());
    }
    let started = Instant::now();
    let mut pane_state = initial_pane;
    let mut next_meta = Instant::now() + Duration::from_millis(100);
    let result = (|| {
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            if Instant::now() >= next_meta {
                pane_state = resolve_pane(&binary, session, Some(&pane_id), Some(cancelled))?;
                next_meta = Instant::now() + Duration::from_millis(100);
            }
            let current = capture_pane_screen(&binary, session, &pane_state, cancelled)?;
            if current.cols != last.cols
                || current.rows != last.rows
                || current.cells != last.cells
                || current.cursor != last.cursor
            {
                on_tick(Some(current.clone()), started.elapsed().as_millis() as u64)?;
                last = current;
            }
            if pane_state.exited {
                return Ok(());
            }
            on_tick(None, started.elapsed().as_millis() as u64)?;
            thread::sleep(Duration::from_millis(25));
        }
    })();
    if cancelled.load(Ordering::Relaxed) {
        Ok(())
    } else {
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_zellij_targets_and_maps_keys() {
        assert_eq!(parse_target("zellij:work").unwrap(), ("work", None));
        assert_eq!(
            parse_target("zellij:work:terminal_3").unwrap(),
            ("work", Some("terminal_3".into()))
        );
        assert_eq!(
            parse_target("zellij:work:3").unwrap(),
            ("work", Some("terminal_3".into()))
        );
        assert!(parse_target("zellij:").is_err());
        assert!(parse_target("zellij:work:").is_err());
        assert!(parse_target("zellij:work:plugin_1").is_err());

        assert_eq!(map_zellij_key("Return").unwrap(), "Enter");
        assert_eq!(map_zellij_key("Escape").unwrap(), "Esc");
        assert_eq!(map_zellij_key("Ctrl+c").unwrap(), "Ctrl c");
        assert_eq!(map_zellij_key("Shift+Tab").unwrap(), "Shift Tab");
        assert_eq!(map_zellij_key("f12").unwrap(), "F12");
        assert!(map_zellij_key("Bogus+Up").is_err());
    }
}
