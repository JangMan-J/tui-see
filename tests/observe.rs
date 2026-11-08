//! Real checks of the observe subcommand in throwaway zellij sessions on a private socket directory.
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use jing_sight::sandbox::{Session, Spec};
use jing_sight::zellij;
use serde_json::Value;

const TICKER: &str = "i=0; while :; do i=$((i+1)); printf 'tick %d\\n' $i; sleep 0.4; done";

fn zbin() -> std::path::PathBuf {
    std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap().join(".local/bin/zellij")
}

/// Run an action in a session of the private server dir (isolation applied).
fn z(session: &str, args: &[&str]) -> String {
    let mut c = Command::new(zbin());
    zellij::apply_isolation(&mut c);
    let out = c.args(["--session", session]).args(args).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn observe_cmd(session: &str, pane: &str, extra: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_jing-sight"));
    zellij::apply_isolation(&mut c);
    c.args(["observe", "--session", session, "--pane", pane, "--json"]).args(extra).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    c
}

fn parse_all(mut child: Child) -> (Vec<Value>, std::process::ExitStatus) {
    let stdin = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| {
            assert!(l.len() <= 4096, "line of {} bytes", l.len());
            serde_json::from_str(l).unwrap()
        })
        .collect();
    (lines, out.status)
}

fn ticker_session() -> Session {
    Session::start(&Spec::new(["sh", "-c", TICKER], 80, 20)).unwrap()
}

#[test]
fn once_is_one_fast_line_with_facts_and_no_stillness_claim() {
    let s = ticker_session();
    s.until_visible("tick 2", Duration::from_secs(5)).unwrap();
    let t = Instant::now();
    let child = observe_cmd(&s.name, &s.pane.id, &["--once"]).spawn().unwrap();
    let (lines, status) = parse_all(child);
    let wall = t.elapsed();
    assert!(status.success());
    assert_eq!(lines.len(), 1);
    assert!(wall < Duration::from_secs(1), "{wall:?}");
    let v = &lines[0];
    assert_eq!(v["v"], 1);
    assert_eq!(v["pane"], s.pane.id.as_str());
    assert_eq!(v["source"], "poll");
    assert!(v["still_ms"].is_null());
    assert!(v["tail_line"].as_str().unwrap().starts_with("tick "), "{v}");
    assert_eq!(v["pane_facts"]["tab_active"], true);
    assert_eq!(v["pane_facts"]["rows"], 20);
    assert!(v["cursor"].is_array());
    eprintln!("ONCE {wall:?} {} bytes: {}", v.to_string().len(), v);
}

#[test]
fn max_ms_stops_with_a_final_summary_and_exit_0() {
    let s = ticker_session();
    let t = Instant::now();
    let child = observe_cmd(&s.name, &s.pane.id, &["--max-ms", "2500"]).spawn().unwrap();
    let (lines, status) = parse_all(child);
    let wall = t.elapsed();
    assert!(status.success());
    assert!(wall >= Duration::from_millis(2500) && wall < Duration::from_millis(4500), "{wall:?}");
    assert!(lines.len() >= 2, "{lines:?}");
    let last = lines.last().unwrap();
    assert!(last["t_ms"].as_u64().unwrap() >= lines[0]["t_ms"].as_u64().unwrap() + 2400);
    // the counting text arrives as changes with values, never as lost motion
    assert!(lines.iter().flat_map(|l| l["changes"].as_array().unwrap().clone()).any(|c| c["text"].as_str().unwrap().starts_with("tick ") && c["was"].as_str().unwrap().starts_with("tick ")), "{lines:?}");
}

#[test]
fn inactive_tab_pane_still_reports_by_poll_with_advancing_content() {
    let s = ticker_session();
    z(&s.name, &["action", "new-tab"]);
    std::thread::sleep(Duration::from_millis(800));
    let child = observe_cmd(&s.name, &s.pane.id, &["--poll-ms", "1000", "--max-ms", "7000"]).spawn().unwrap();
    let (lines, status) = parse_all(child);
    assert!(status.success());
    let polled: Vec<&Value> = lines.iter().filter(|l| l["source"] == "poll").collect();
    assert!(!polled.is_empty(), "{lines:?}");
    let tails: std::collections::BTreeSet<&str> = lines.iter().filter_map(|l| l["tail_line"].as_str()).collect();
    assert!(tails.len() >= 3, "content did not advance: {tails:?}");
    assert!(lines.iter().all(|l| l["pane_facts"]["tab_active"] == false), "{:?}", lines.last());
    assert!(lines.iter().all(|l| l["state"] != "blind"));
    eprintln!("INACTIVE {} lines, {} polled; sample: {}", lines.len(), polled.len(), polled[polled.len() / 2]);
}

#[test]
fn client_less_session_reports_by_poll() {
    zellij::isolate().unwrap();
    let name = format!("obs-bg-{}", std::process::id());
    let mut c = Command::new(zbin());
    zellij::apply_isolation(&mut c);
    assert!(c.args(["attach", "--create-background", &name]).output().unwrap().status.success());
    let pane = z(&name, &["action", "new-pane", "--", "sh", "-c", TICKER]);
    assert!(pane.starts_with("terminal_"), "{pane:?}");
    std::thread::sleep(Duration::from_millis(800));
    let child = observe_cmd(&name, &pane, &["--poll-ms", "1000", "--max-ms", "5000"]).spawn().unwrap();
    let (lines, status) = parse_all(child);
    let mut k = Command::new(zbin());
    zellij::apply_isolation(&mut k);
    let _ = k.args(["delete-session", "--force", &name]).output();
    assert!(status.success());
    let tails: std::collections::BTreeSet<&str> = lines.iter().filter_map(|l| l["tail_line"].as_str()).collect();
    assert!(lines.iter().any(|l| l["source"] == "poll"), "{lines:?}");
    assert!(tails.len() >= 2, "{tails:?}");
    assert!(lines.iter().all(|l| l["state"] != "blind"), "{lines:?}");
    eprintln!("CLIENTLESS {} lines; last: {}", lines.len(), lines.last().unwrap());
}

#[test]
fn killed_process_is_exited_and_closed_pane_is_gone_with_exit_0() {
    let s = ticker_session();
    let pane = z(&s.name, &["action", "new-pane", "--", "sh", "-c", "echo up; sleep 3; exit 3"]);
    assert!(pane.starts_with("terminal_"), "{pane:?}");
    let mut child = observe_cmd(&s.name, &pane, &["--poll-ms", "500"]).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines() {
            let _ = tx.send(serde_json::from_str::<Value>(&l.unwrap()).unwrap());
        }
    });
    let mut seen: Vec<Value> = Vec::new();
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until && !seen.iter().any(|v| v["state"] == "exited") {
        if let Ok(v) = rx.recv_timeout(Duration::from_millis(200)) {
            seen.push(v);
        }
    }
    let exited = seen.iter().find(|v| v["state"] == "exited").unwrap_or_else(|| panic!("no exited line: {seen:?}"));
    assert_eq!(exited["pane_facts"]["exited"], true);
    assert_eq!(exited["pane_facts"]["exit_status"], 3);
    eprintln!("EXITED {exited}");
    z(&s.name, &["action", "close-pane", "--pane-id", &pane]);
    let mut gone = None;
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until && gone.is_none() {
        if let Ok(v) = rx.recv_timeout(Duration::from_millis(200)) {
            if v["state"] == "gone" {
                gone = Some(v);
            }
        }
    }
    let gone = gone.expect("a gone line");
    eprintln!("GONE {gone}");
    let t = Instant::now();
    while child.try_wait().unwrap().is_none() && t.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = child.try_wait().unwrap().expect("observe exited after gone");
    assert!(status.success());
}

#[test]
fn sigterm_gives_a_final_line_and_exit_0() {
    let s = ticker_session();
    let mut child = observe_cmd(&s.name, &s.pane.id, &[]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    // SAFETY: plain kill(2) on our own child.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let stdin = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    assert!(out.status.success(), "{:?}", out.status);
    assert!(String::from_utf8_lossy(&out.stdout).lines().count() >= 2);
}
