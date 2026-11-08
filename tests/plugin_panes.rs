//! End-to-end verification of Zellij plugin-pane discovery and capture (`plugin_<n>`)
//! against an isolated 120x40 PTY session running `jing.wasm`.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use jing_sight::{delta, interact, look, zellij};
use serde_json::Value;

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

struct IsolatedJingSession {
    name: String,
    root: PathBuf,
    sock_dir: PathBuf,
    cache_dir: PathBuf,
    config_path: PathBuf,
    sight_dir: PathBuf,
    pty_log: Arc<Mutex<Vec<u8>>>,
    client: Child,
    master: OwnedFd,
}

impl IsolatedJingSession {
    fn start(cols: u16, rows: u16) -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME must be set"));
        let jing_wasm = home.join(".local/share/jing/app/plugin/jing.wasm");
        let jing_hub_host = home.join(".local/share/jing/app/scripts/jing-hub-host");
        assert!(jing_wasm.is_file(), "expected jing.wasm at {}", jing_wasm.display());
        assert!(jing_hub_host.is_file(), "expected jing-hub-host at {}", jing_hub_host.display());

        let pid = std::process::id();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_nanos();
        let root = PathBuf::from("/tmp").join(format!("jsp-{pid}-{nanos:x}"));
        let sock_dir = root.join("sock");
        let cache_dir = root.join("cache");
        let sight_dir = root.join("sight");
        let config_path = root.join("config.kdl");

        std::fs::create_dir_all(&sock_dir).unwrap();
        std::fs::create_dir_all(cache_dir.join("zellij")).unwrap();
        std::fs::create_dir_all(&sight_dir).unwrap();

        let wasm_str = jing_wasm.to_string_lossy();
        let wasm_url = format!("file:{wasm_str}");
        let host_str = jing_hub_host.to_string_lossy();

        let permissions = format!(
            "{wasm_str:?} {{\n    ReadApplicationState\n    OpenTerminalsOrPlugins\n    ReadCliPipes\n    ReadPaneContents\n    RunCommands\n    MessageAndLaunchOtherPlugins\n    ChangeApplicationState\n}}\n"
        );
        std::fs::write(cache_dir.join("zellij/permissions.kdl"), permissions).unwrap();

        let config = format!(
            r#"keybinds preset="unlock-first" {{
    shared {{
        bind "Alt d" {{
            MessagePlugin {wasm_url:?} {{
                name "jing-toggle"
                payload "Alt d"
                role "view"
                host_cli {host_str:?}
            }}
        }}
    }}
}}

load_plugins {{
    {wasm_url:?} {{
        role "view"
        host_cli {host_str:?}
    }}
    "zellij:bars" {{
        role "link"
    }}
}}

support_kitty_keyboard_protocol false
simplified_ui true
pane_frame_style "titles"
session_card false
show_startup_tips false
show_release_notes false
session_serialization false
"#
        );
        std::fs::write(&config_path, config).unwrap();

        // Point library calls in this single-test process at the same private server directory.
        // SAFETY: executed at start of the sole test in this integration test binary before spawning threads.
        unsafe {
            std::env::remove_var("ZELLIJ");
            std::env::remove_var("ZELLIJ_SESSION_NAME");
            std::env::remove_var("ZELLIJ_PANE_ID");
            std::env::set_var("ZELLIJ_SOCKET_DIR", &sock_dir);
            std::env::set_var("XDG_CACHE_HOME", &cache_dir);
            std::env::set_var("ZELLIJ_CONFIG_FILE", &config_path);
            std::env::set_var("JING_SIGHT_DIR", &sight_dir);
        }

        let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        let (mut m, mut s) = (-1, -1);
        // SAFETY: valid pointers and winsize; openpty initializes both fds on 0 return.
        assert_eq!(unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), &size) }, 0);
        // SAFETY: freshly opened descriptors owned exclusively here.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };

        let name = format!("jsp-sess-{pid}-{nanos:x}");
        let mut cmd = Command::new(zellij_exe());
        apply_isolated_env(&mut cmd, &sock_dir, &cache_dir, &config_path, &sight_dir);
        cmd.args(["--session", &name])
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // SAFETY: setsid and ioctl are async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let client = cmd.spawn().expect("failed to spawn isolated zellij client");

        let pty_log = Arc::new(Mutex::new(Vec::new()));
        let log_clone = Arc::clone(&pty_log);
        let drain = master.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // SAFETY: reading into local buffer from owned fd until EOF/close.
            loop {
                let n = unsafe { libc::read(drain.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
                let mut g = log_clone.lock().unwrap();
                if g.len() < 65_536 {
                    g.extend_from_slice(&buf[..n as usize]);
                }
            }
        });

        let mut sess = Self { name, root, sock_dir, cache_dir, config_path, sight_dir, pty_log, client, master };
        sess.wait_until_loaded();
        sess
    }

    fn wait_until_loaded(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        // Wait for the attached PTY client itself to bring up the server and start rendering
        // before sending any `zellij --session <S> action` CLI connections.
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.client.try_wait() {
                let pty_text = String::from_utf8_lossy(&self.pty_log.lock().unwrap()).into_owned();
                panic!("zellij client exited early ({status}); pty_log={pty_text:?}");
            }
            if self.pty_log.lock().unwrap().len() > 256 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(300));

        let mut last_err = String::new();
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.client.try_wait() {
                let pty_text = String::from_utf8_lossy(&self.pty_log.lock().unwrap()).into_owned();
                panic!("zellij client exited early ({status}); pty_log={pty_text:?}");
            }
            let out = self.zellij_cmd(&["--session", &self.name, "action", "list-panes", "--all", "--json"]);
            if out.status.success() {
                if let Ok(raw) = String::from_utf8(out.stdout) {
                    if let Ok(panes) = zellij::parse_panes(&raw, None) {
                        let has_term = panes.iter().any(|p| !p.is_plugin && p.cols > 0 && p.rows > 0);
                        let has_jing = panes.iter().any(|p| {
                            p.is_plugin
                                && p.is_suppressed
                                && p.plugin_url.as_deref().is_some_and(|u| u.contains("jing.wasm"))
                        });
                        if has_term && has_jing {
                            return;
                        }
                        last_err = format!("panes={panes:?}");
                    }
                }
            } else {
                last_err = String::from_utf8_lossy(&out.stderr).into_owned();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let pty_text = String::from_utf8_lossy(&self.pty_log.lock().unwrap()).into_owned();
        panic!("timed out waiting for terminal_0 and suppressed jing.wasm in {}: last={last_err:?}, pty={pty_text:?}", self.name);
    }

    fn send_pty_bytes(&self, bytes: &[u8]) {
        // SAFETY: writing valid slice to owned PTY master descriptor.
        let written = unsafe { libc::write(self.master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        assert_eq!(written as usize, bytes.len(), "short write to PTY master");
    }

    fn zellij_cmd(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(zellij_exe());
        apply_isolated_env(&mut cmd, &self.sock_dir, &self.cache_dir, &self.config_path, &self.sight_dir);
        cmd.args(args).output().expect("failed to execute zellij")
    }

    fn sight_cmd(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_jing-sight"));
        apply_isolated_env(&mut cmd, &self.sock_dir, &self.cache_dir, &self.config_path, &self.sight_dir);
        cmd.args(args).output().expect("failed to execute jing-sight binary")
    }
}

impl Drop for IsolatedJingSession {
    fn drop(&mut self) {
        let _ = self.client.kill();
        let _ = self.client.wait();
        let mut kill = Command::new(zellij_exe());
        apply_isolated_env(&mut kill, &self.sock_dir, &self.cache_dir, &self.config_path, &self.sight_dir);
        let _ = kill.args(["kill-session", &self.name]).stdout(Stdio::null()).stderr(Stdio::null()).status();

        let mut del = Command::new(zellij_exe());
        apply_isolated_env(&mut del, &self.sock_dir, &self.cache_dir, &self.config_path, &self.sight_dir);
        let _ = del.args(["delete-session", "--force", &self.name]).stdout(Stdio::null()).stderr(Stdio::null()).status();

        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn zellij_exe() -> PathBuf {
    let candidate = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/bin/zellij");
    if candidate.is_file() { candidate } else { PathBuf::from("zellij") }
}

fn apply_isolated_env(cmd: &mut Command, sock: &Path, cache: &Path, cfg: &Path, sight: &Path) {
    cmd.env_remove("ZELLIJ")
        .env_remove("ZELLIJ_SESSION_NAME")
        .env_remove("ZELLIJ_PANE_ID")
        .env("ZELLIJ_SOCKET_DIR", sock)
        .env("XDG_CACHE_HOME", cache)
        .env("ZELLIJ_CONFIG_FILE", cfg)
        .env("JING_SIGHT_DIR", sight);
}

#[test]
fn plugin_panes_suppressed_and_visible_lifecycle() {
    let sess = IsolatedJingSession::start(120, 40);
    let root_copy = sess.root.clone();
    let sess_name = sess.name.clone();

    // Confirm the live socket dir never sees our throwaway session.
    let live_ls = Command::new(zellij_exe())
        .arg("list-sessions")
        .env_remove("ZELLIJ_SOCKET_DIR")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("ZELLIJ_CONFIG_FILE")
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&live_ls.stdout).contains(&sess_name));

    // =========================================================================
    // 1. BEFORE `Alt d` (`jing.wasm` is suppressed)
    // =========================================================================
    let panes_out = sess.sight_cmd(&["panes", "--session", &sess_name, "--json"]);
    assert!(panes_out.status.success(), "panes --json failed: {}", String::from_utf8_lossy(&panes_out.stderr));
    let panes_before: Vec<Value> = serde_json::from_slice(&panes_out.stdout).unwrap();
    assert!(
        panes_before.iter().any(|p| p["id"] == "terminal_0" && p["is_plugin"] == false),
        "expected terminal_0 with is_plugin=false in {panes_before:#?}"
    );
    assert!(
        !panes_before.iter().any(|p| p["id"] == "plugin_0"),
        "suppressed plugin_0 must be omitted from `panes --json`: {panes_before:#?}"
    );

    // CLI `look`, `delta`, and `wait` on suppressed `plugin_0` must all fail mentioning `suppressed`.
    for subcmd in [
        &["look", "--session", &sess_name, "--pane", "plugin_0", "--json"][..],
        &["delta", "--session", &sess_name, "--pane", "plugin_0", "--json"][..],
        &["wait", "--session", &sess_name, "--pane", "plugin_0", "--contains", "Jing", "--timeout-ms", "1000"][..],
    ] {
        let out = sess.sight_cmd(subcmd);
        assert!(!out.status.success(), "expected {subcmd:?} to fail on suppressed plugin_0");
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        assert!(err.contains("suppressed"), "expected 'suppressed' error for {subcmd:?}, got stderr={err:?}");
    }

    // Library surface on suppressed `plugin_0` also reports `suppressed` (including direct `zellij::dump`).
    assert!(zellij::find_pane(Some(&sess_name), "plugin_0").unwrap_err().contains("suppressed"));
    assert!(zellij::dump(Some(&sess_name), "plugin_0").unwrap_err().contains("suppressed"));
    assert!(
        look::look(&look::Options {
            source: look::Source::Pane { session: Some(sess_name.clone()), pane: "plugin_0".into() },
            zones: look::DEFAULT_ZONES,
            max_objects: look::DEFAULT_MAX_OBJECTS,
            overlay: false,
        })
        .err()
        .expect("expected look::look Err on suppressed plugin_0")
        .contains("suppressed")
    );
    assert!(
        delta::observe_delta(&delta::DeltaOptions {
            session: Some(sess_name.clone()),
            pane: "plugin_0".into(),
            min_delivery_ms: 200,
            force_keyframe: false,
            overlay: false,
        })
        .unwrap_err()
        .contains("suppressed")
    );
    assert!(interact::wait(Some(&sess_name), "plugin_0", "Jing", 500).unwrap_err().contains("suppressed"));

    // Bare numeric `--pane 0` resolves to `terminal_0`, never `plugin_0`.
    let bare_delta = sess.sight_cmd(&["delta", "--session", &sess_name, "--pane", "0", "--json"]);
    assert!(bare_delta.status.success(), "bare --pane 0 delta failed: {}", String::from_utf8_lossy(&bare_delta.stderr));
    let bare_delta_json: Value = serde_json::from_slice(&bare_delta.stdout).unwrap();
    assert_eq!(bare_delta_json["pane"], "terminal_0");
    assert_eq!(zellij::find_pane(Some(&sess_name), "0").unwrap().id, "terminal_0");

    // =========================================================================
    // 2. AFTER `Alt d` (`jing.wasm` toggled visible)
    // =========================================================================
    sess.send_pty_bytes(b"\x1bd");

    let toggle_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(p) = zellij::find_pane(Some(&sess_name), "plugin_0") {
            if p.is_plugin && !p.is_suppressed && p.cols > 0 && p.rows > 0 {
                break;
            }
        }
        assert!(Instant::now() < toggle_deadline, "plugin_0 did not become visible after Alt+d");
        std::thread::sleep(Duration::from_millis(50));
    }

    // `jing-sight panes --session <S> --json` now includes `plugin_0` with `"is_plugin": true`.
    let panes_after_out = sess.sight_cmd(&["panes", "--session", &sess_name, "--json"]);
    assert!(panes_after_out.status.success());
    let panes_after: Vec<Value> = serde_json::from_slice(&panes_after_out.stdout).unwrap();
    let p0 = panes_after
        .iter()
        .find(|p| p["id"] == "plugin_0")
        .unwrap_or_else(|| panic!("expected visible plugin_0 in {panes_after:#?}"));
    assert_eq!(p0["is_plugin"], true);
    assert_eq!(p0["is_suppressed"], false);
    assert!(p0["plugin_url"].as_str().unwrap_or_default().contains("jing.wasm"));

    // `jing-sight wait --session <S> --pane plugin_0 --contains "Jing" --timeout-ms 5000` -> `"matched": true`.
    let wait_out = sess.sight_cmd(&[
        "wait",
        "--session",
        &sess_name,
        "--pane",
        "plugin_0",
        "--contains",
        "Jing",
        "--timeout-ms",
        "5000",
    ]);
    assert!(wait_out.status.success(), "wait on visible plugin_0 failed: {}", String::from_utf8_lossy(&wait_out.stderr));
    let wait_json: Value = serde_json::from_slice(&wait_out.stdout).unwrap();
    assert_eq!(wait_json["matched"], true);
    assert_eq!(wait_json["pane"], "plugin_0");

    // Even when `plugin_0` is visible & focused, bare `--pane 0` still resolves to `terminal_0`.
    let bare_after = sess.sight_cmd(&["delta", "--session", &sess_name, "--pane", "0", "--keyframe", "--json"]);
    assert!(bare_after.status.success());
    let bare_after_json: Value = serde_json::from_slice(&bare_after.stdout).unwrap();
    assert_eq!(bare_after_json["pane"], "terminal_0");

    // `jing-sight look --session <S> --pane plugin_0 --json --out <png>` returns scene-graph objects + PNG.
    let png_out = sess.root.join("plugin_0_overlay.png");
    let look_out = sess.sight_cmd(&[
        "look",
        "--session",
        &sess_name,
        "--pane",
        "plugin_0",
        "--json",
        "--out",
        png_out.to_str().unwrap(),
    ]);
    assert!(look_out.status.success(), "look on plugin_0 failed: {}", String::from_utf8_lossy(&look_out.stderr));
    let look_json: Value = serde_json::from_slice(&look_out.stdout).unwrap();
    assert!(look_json["source"].as_str().unwrap_or_default().starts_with("pane plugin_0 "));
    let objects = look_json["objects"].as_array().expect("objects array");
    assert!(!objects.is_empty(), "expected non-empty scene-graph objects from visible jing.wasm");
    assert!(
        objects.iter().any(|o| o["text"].as_str().is_some_and(|t| t.contains("Jing"))),
        "expected an object containing 'Jing' in {objects:#?}"
    );
    let png_bytes = std::fs::read(&png_out).expect("overlay PNG must be written");
    assert!(png_bytes.starts_with(PNG_MAGIC), "overlay file must start with PNG magic bytes");
    let decoded = image::load_from_memory(&png_bytes).expect("overlay must decode as valid PNG");
    assert!(decoded.width() > 0 && decoded.height() > 0);

    // `jing-sight delta --session <S> --pane plugin_0 --json` returns `"keyframe": true`.
    let delta_out = sess.sight_cmd(&["delta", "--session", &sess_name, "--pane", "plugin_0", "--json"]);
    assert!(delta_out.status.success(), "delta on plugin_0 failed: {}", String::from_utf8_lossy(&delta_out.stderr));
    let delta_json: Value = serde_json::from_slice(&delta_out.stdout).unwrap();
    assert_eq!(delta_json["pane"], "plugin_0");
    assert_eq!(delta_json["keyframe"], true);
    assert_eq!(delta_json["delivered"], true);
    assert!(delta_json["image_bytes"].as_u64().unwrap_or(0) > 0);

    // Drop cleans up the session and private `/tmp` server directory completely.
    drop(sess);
    assert!(!root_copy.exists(), "Drop must remove {}", root_copy.display());
}
