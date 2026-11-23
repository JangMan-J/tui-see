//! Plugin-pane discovery and capture using Zellij's bundled About plugin in a private PTY session.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;
use tuisee::sandbox::{Session, Spec};
use tuisee::zellij;

fn zellij_exe() -> PathBuf {
    let candidate = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/bin/zellij");
    if std::fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
        candidate
    } else {
        "zellij".into()
    }
}

fn isolated_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    zellij::apply_isolation(&mut cmd);
    cmd.env("TUISEE_DIR", zellij::isolated().unwrap().join("tuisee"));
    cmd
}

fn tuisee(args: &[&str]) -> Output {
    let out = isolated_command(env!("CARGO_BIN_EXE_tuisee")).args(args).output().unwrap();
    assert!(out.status.success(), "tuisee {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    out
}

#[test]
fn bundled_plugin_pane_is_listed_and_captured() {
    let session = Session::start(&Spec::new(["bash", "-c", "echo terminal-fixture; read -r line"], 120, 40)).unwrap();
    session.until_visible("terminal-fixture", Duration::from_secs(5)).unwrap();
    let out = isolated_command(zellij_exe())
        .args(["--session", &session.name, "action", "launch-plugin", "--floating", "zellij:about"])
        .output()
        .unwrap();
    assert!(out.status.success(), "launch bundled About plugin: {}", String::from_utf8_lossy(&out.stderr));
    let plugin_id = String::from_utf8(out.stdout).unwrap().trim().to_string();
    assert!(plugin_id.starts_with("plugin_"), "unexpected pane id: {plugin_id:?}");

    // Plugin startup is asynchronous. Wait for rendered content, not just the pane allocation.
    let deadline = Instant::now() + Duration::from_secs(15);
    let plugin = loop {
        if let Ok(pane) = zellij::find_pane(Some(&session.name), &plugin_id) {
            if pane.is_plugin && pane.cols > 0 && pane.rows > 0 {
                if zellij::dump(Some(&session.name), &plugin_id).is_ok_and(|text| text.contains("Zellij")) {
                    break pane;
                }
            }
        }
        assert!(Instant::now() < deadline, "bundled About plugin did not render in {}", session.name);
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!plugin.is_suppressed);
    assert!(plugin.plugin_url.as_deref().is_some_and(|url| url.contains("about")));

    let listed = tuisee(&["panes", "--session", &session.name, "--json"]);
    let panes: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
    let listed_plugin = panes.iter().find(|p| p["id"] == plugin_id).expect("plugin in CLI pane list");
    assert_eq!(listed_plugin["is_plugin"], true);
    assert_eq!(listed_plugin["is_suppressed"], false);
    assert!(panes.iter().any(|p| p["id"] == session.pane.id && p["is_plugin"] == false));

    // Bare numeric ids still identify terminal panes while a plugin has the focus.
    let bare = session.pane.id.strip_prefix("terminal_").unwrap();
    assert_eq!(zellij::find_pane(Some(&session.name), bare).unwrap().id, session.pane.id);
    let terminal = tuisee(&["grid", "--session", &session.name, "--pane", bare, "--json"]);
    let terminal: Value = serde_json::from_slice(&terminal.stdout).unwrap();
    assert_eq!(terminal["pane"], session.pane.id);

    let waited = tuisee(&["wait", "--session", &session.name, "--pane", &plugin_id, "--contains", "Zellij", "--timeout-ms", "5000"]);
    let waited: Value = serde_json::from_slice(&waited.stdout).unwrap();
    assert_eq!(waited["matched"], true);
    assert_eq!(waited["pane"], plugin_id);

    let image_path = zellij::isolated().unwrap().join("plugin-overlay.png");
    let looked = tuisee(&["look", "--session", &session.name, "--pane", &plugin_id, "--json", "--out", image_path.to_str().unwrap()]);
    let looked: Value = serde_json::from_slice(&looked.stdout).unwrap();
    assert!(looked["source"].as_str().unwrap().starts_with(&format!("pane {plugin_id} ")));
    let objects = looked["objects"].as_array().unwrap();
    assert!(objects.iter().any(|o| o["text"].as_str().is_some_and(|text| text.contains("Zellij"))), "{objects:#?}");
    let png = std::fs::read(&image_path).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let image = image::load_from_memory(&png).unwrap();
    assert!(image.width() > 0 && image.height() > 0);

    let delta = tuisee(&["delta", "--session", &session.name, "--pane", &plugin_id, "--keyframe", "--json"]);
    let delta: Value = serde_json::from_slice(&delta.stdout).unwrap();
    assert_eq!(delta["pane"], plugin_id);
    assert_eq!(delta["keyframe"], true);
    assert_eq!(delta["delivered"], true);
    assert!(delta["image_bytes"].as_u64().unwrap() > 0);

    let name = session.name.clone();
    drop(session);
    let listed = isolated_command(zellij_exe()).arg("list-sessions").output().unwrap();
    assert!(!String::from_utf8_lossy(&listed.stdout).contains(&name), "fixture session survived teardown");
}
