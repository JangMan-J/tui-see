//! The throwaway-session helper itself: a real Zellij client in a real PTY, in a private server dir.
use std::time::{Duration, Instant};

use tuisee::sandbox::{Session, Spec};
use tuisee::zellij;

#[test]
fn session_has_the_requested_size_and_lives_only_in_the_private_server() {
    let t = Instant::now();
    let s = Session::start(&Spec::new(["bash", "-c", "stty size; echo ready; read x"], 100, 30)).unwrap();
    eprintln!("start took {:?}", t.elapsed());
    assert_eq!((s.pane.cols, s.pane.rows), (100, 30));
    let text = s.until_visible("ready", Duration::from_secs(5)).unwrap();
    assert!(text.contains("30 100"), "{text}");
    // The user's default socket dir (this test's own env, not the isolated one) must not know the session.
    let live = std::process::Command::new(exe()).arg("list-sessions").env_remove("ZELLIJ_SOCKET_DIR").output().unwrap();
    assert!(!String::from_utf8_lossy(&live.stdout).contains(&s.name));
    assert!(zellij::isolated().unwrap().starts_with("/tmp"));
    let panes = zellij::panes(Some(&s.name)).unwrap();
    assert!(panes.iter().any(|p| p.id == s.pane.id && !p.is_self));
}

fn exe() -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let candidate = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default().join(".local/bin/zellij");
    if std::fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
        candidate
    } else {
        "zellij".into()
    }
}
