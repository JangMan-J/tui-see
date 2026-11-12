//! One `session-watch` process over two panes of a throwaway Zellij session (private socket dir in
//! /tmp, never a live session): a permission dialog and a picker, each drawn after a second of spinner
//! activity, are reported as structured modals with exact labels within 500 ms of being drawn, the
//! spinner raises nothing, and `answer-modal` picks a choice by id.
use std::io::BufRead as _;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use jing_sight::frames::monotonic_ns;
use jing_sight::sandbox::{Session, Spec};
use jing_sight::{interact, zellij};
use serde_json::Value;

fn jing_sight() -> Command {
    let dir = zellij::isolated().expect("isolated");
    let mut c = Command::new(env!("CARGO_BIN_EXE_jing-sight"));
    c.env_remove("ZELLIJ").env_remove("ZELLIJ_SESSION_NAME").env_remove("ZELLIJ_PANE_ID");
    c.env("ZELLIJ_SOCKET_DIR", dir).env("XDG_CACHE_HOME", dir.join("cache")).env("ZELLIJ_CONFIG_FILE", dir.join("config.kdl"));
    c
}

#[test]
fn one_watcher_reports_modals_in_two_panes_within_500ms_and_answers_by_id() {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/modal_fixture.py");
    let scratch = std::env::temp_dir().join(format!("jsw-live-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let trigger = scratch.join("go");
    let env = [format!("JING_TRIGGER={}", trigger.display()), format!("JING_DRAWN_DIR={}", scratch.display())];

    let mut spec = Spec::new(["python3", fixture, "permission"], 120, 40);
    spec.env = env.iter().map(|e| e.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).unwrap()).collect();
    let s = Session::start(&spec).unwrap();
    let a = s.pane.id.clone();
    let b = s.run_pane(&["env", &env[0], &env[1], "python3", fixture, "picker"]).unwrap().id;

    let mut child = jing_sight()
        .args(["session-watch", "--session", &s.name, "--max-ms", "20000"])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let (tx, rx) = mpsc::channel::<(u64, Value)>();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send((monotonic_ns(), serde_json::from_str(&line).unwrap())).is_err() {
                break;
            }
        }
    });
    let mut events: Vec<(u64, Value)> = Vec::new();
    let next = |deadline: Instant, events: &mut Vec<(u64, Value)>| -> bool {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(e) => {
                events.push(e);
                true
            }
            Err(_) => false,
        }
    };

    // Subscribed to both panes.
    let deadline = Instant::now() + Duration::from_secs(8);
    while !events.iter().any(|(_, e)| e["type"] == "jing.watch.panes" && e["panes"].as_array().unwrap().len() == 2) {
        assert!(next(deadline, &mut events), "no panes event: {events:?}");
    }
    std::fs::write(&trigger, "").unwrap();

    let modal_of = |events: &[(u64, Value)], pane: &str| events.iter().find(|(_, e)| e["type"] == "jing.pane.modal" && e["pane"] == pane).cloned();
    let deadline = Instant::now() + Duration::from_secs(10);
    while modal_of(&events, &a).is_none() || modal_of(&events, &b).is_none() {
        assert!(next(deadline, &mut events), "modals not seen: {events:?}");
    }
    for (pane, mode, labels) in [
        (&a, "permission", vec!["Yes", "Yes, and don't ask again for rm commands", "No, and tell Claude what to do differently (esc)"]),
        (&b, "picker", vec!["Alpha cluster", "Beta cluster", "Gamma cluster"]),
    ] {
        let drawn: u64 = std::fs::read_to_string(scratch.join(mode)).unwrap().trim().parse().unwrap();
        let (at, e) = modal_of(&events, pane).unwrap();
        let latency_ms = at.saturating_sub(drawn) as f64 / 1e6;
        eprintln!("{mode}: modal reported {latency_ms:.0} ms after the draw (settled_ms {})", e["settled_ms"]);
        assert!(at > drawn, "{mode}: modal reported before the dialog was drawn (spinner false positive)");
        assert!(latency_ms <= 500.0, "{mode}: {latency_ms} ms");
        let got: Vec<&str> = e["modal"]["choices"].as_array().unwrap().iter().map(|c| c["label"].as_str().unwrap()).collect();
        assert_eq!(got, labels, "{e}");
    }
    assert_eq!(modal_of(&events, &a).unwrap().1["modal"]["kind"], "permission");
    assert_eq!(events.iter().filter(|(_, e)| e["type"] == "jing.pane.modal").count(), 2, "{events:?}");

    // Answer the picker by choice id: two verified Down steps, then Enter.
    let out = jing_sight().args(["answer-modal", "--session", &s.name, "--pane", &b, "--choice", "3", "--expect-label", "Gamma cluster"]).output().unwrap();
    let receipt: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    assert!(out.status.success(), "{receipt} {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(receipt["keys_sent"], serde_json::json!(["Down", "Down", "Enter"]));
    let seen = interact::wait(Some(&s.name), &b, "chose: Gamma cluster", 3000).unwrap();
    assert_eq!(seen["matched"], true, "{seen}");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !events.iter().any(|(_, e)| e["type"] == "jing.pane.modal_cleared" && e["pane"] == b) {
        assert!(next(deadline, &mut events), "no modal_cleared for {b}");
    }

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&scratch);
}
