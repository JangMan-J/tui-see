//! Real checks of the observe subcommand in throwaway zellij sessions on a private socket directory.
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use jing_sight::sandbox::{Session, Spec};
use jing_sight::zellij;
use serde_json::Value;

const TICKER: &str = "i=0; while :; do i=$((i+1)); printf '\\rtick %d' $i; sleep 0.4; done";
/// Changes only every 1.5 s, so the stream is silent in between and the poll fallback must fill in.
const SLOW: &str = "i=0; while :; do i=$((i+1)); printf '\\rslow %d' $i; sleep 1.5; done";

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

/// A 10 Hz "Progress: NN%" counter that wraps, so digit glyphs repeat (real check (c)).
const PROGRESS: &str = "i=0; while :; do i=$((i+1)); printf '\rProgress: %d%%' $((i%100)); sleep 0.1; done";

#[test]
fn dev_null_stdin_runs_the_full_window_and_emits_frames() {
    // A bounded look runs with stdin closed/null (the host spawns it with stdio ignore): the run
    // must last --max-ms and report real frames, never one instant frameless summary.
    let s = ticker_session();
    s.until_visible("tick 2", Duration::from_secs(5)).unwrap();
    let mut c = observe_cmd(&s.name, &s.pane.id, &["--max-ms", "2000"]);
    c.stdin(Stdio::null());
    let t = Instant::now();
    let (lines, status) = parse_all(c.spawn().unwrap());
    let wall = t.elapsed();
    assert!(status.success());
    assert!(wall >= Duration::from_millis(2000), "{wall:?}");
    assert!(wall < Duration::from_millis(4500), "{wall:?}");
    assert!(lines.iter().any(|l| l["tail_line"].as_str().is_some_and(|t| t.starts_with("tick "))), "{lines:?}");
    assert!(lines.iter().all(|l| l["state"] != "blind"), "{lines:?}");
}

#[test]
fn closed_pipe_stdin_stops_promptly() {
    // EOF on a piped stdin still ends the run (host pipes may close early).
    let s = ticker_session();
    s.until_visible("tick 2", Duration::from_secs(5)).unwrap();
    let mut child = observe_cmd(&s.name, &s.pane.id, &[]).spawn().unwrap();
    drop(child.stdin.take());
    let t = Instant::now();
    let (lines, status) = parse_all(child);
    assert!(status.success());
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
    assert!(!lines.is_empty(), "no summary at all");
}

#[test]
fn progress_counter_is_values_with_dev_null_stdin_and_no_animations() {
    let s = Session::start(&Spec::new(["sh", "-c", PROGRESS], 80, 20)).unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let mut c = observe_cmd(&s.name, &s.pane.id, &["--max-ms", "8000"]);
    c.stdin(Stdio::null());
    let (lines, status) = parse_all(c.spawn().unwrap());
    assert!(status.success());
    let changes: Vec<String> = lines
        .iter()
        .flat_map(|l| l["changes"].as_array().unwrap().iter().map(|c| c["text"].as_str().unwrap().to_string()))
        .collect();
    assert!(changes.iter().any(|t| t.starts_with("Progress: ")), "{lines:?}");
    assert!(lines.iter().all(|l| l["animations"].as_array().unwrap().is_empty()), "{lines:?}");
    assert!(lines.iter().all(|l| l["animation_hz"].is_null()), "{lines:?}");
    assert!(lines.iter().all(|l| l["state"] != "blind"), "{lines:?}");
    eprintln!("PROGRESS {} lines; sample changes: {changes:?}", lines.len());
}

#[test]
fn a_pane_with_no_frames_is_never_reported_still() {
    // Silence is never still (CONTRACT section 1): a pane that yields no frame at all must not
    // produce a "still" summary. (A pane missing from list-panes is gone; a listed pane whose
    // dump fails is the blind case, covered by the tracker unit tests.)
    let s = ticker_session();
    let mut c = observe_cmd(&s.name, "terminal_98", &["--max-ms", "1500"]);
    c.stdin(Stdio::null());
    let (lines, status) = parse_all(c.spawn().unwrap());
    assert!(status.success());
    assert!(!lines.is_empty(), "{lines:?}");
    assert!(lines.iter().all(|l| l["state"] != "still"), "{lines:?}");
    // The pane is missing from list-panes: the final line is gone (the frameless-but-listed blind
    // case is covered by the tracker unit tests).
    assert_eq!(lines.last().unwrap()["state"], "gone");
    eprintln!("FRAMELESS {}", lines.last().unwrap());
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
    assert_eq!(v["pane_facts"]["rows"], 20);
    assert!(v["cursor"].is_array());
    assert!(v["footer"].as_array().is_some(), "{v}");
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
    assert!(last["t_ms"].as_u64().unwrap() >= lines[0]["t_ms"].as_u64().unwrap() + 2000);
    // the counting text arrives as changes with values, never as lost motion
    let changes: Vec<Value> = lines.iter().flat_map(|l| l["changes"].as_array().unwrap().clone()).collect();
    assert!(changes.iter().any(|c| c["text"].as_str().unwrap().starts_with("tick ") && c["was"].as_str().unwrap().starts_with("tick ")), "{lines:?}");
}

#[test]
fn inactive_tab_pane_still_reports_by_poll_with_advancing_content() {
    let s = Session::start(&Spec::new(["sh", "-c", SLOW], 80, 20)).unwrap();
    // Type at the attached client: unlock, tab mode, new tab (the pane's tab is no longer shown).
    s.write_client(&[0x07]).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.write_client(&[0x14]).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.write_client(b"n").unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    let child = observe_cmd(&s.name, &s.pane.id, &["--poll-ms", "1000", "--max-ms", "8000"]).spawn().unwrap();
    let (lines, status) = parse_all(child);
    assert!(status.success());
    let polled: Vec<&Value> = lines.iter().filter(|l| l["source"] == "poll").collect();
    assert!(!polled.is_empty(), "{lines:?}");
    let tails: std::collections::BTreeSet<&str> = lines.iter().filter_map(|l| l["tail_line"].as_str()).collect();
    assert!(tails.len() >= 3, "content did not advance: {tails:?}");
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
    std::thread::sleep(Duration::from_millis(1000));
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
        if let Ok(v) = rx.recv_timeout(Duration::from_millis(200))
            && v["state"] == "gone"
        {
            gone = Some(v);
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

/// CPU seconds (utime+stime) and peak RSS (kB) of a process.
fn proc_stats(pid: u32) -> Option<(f64, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = &stat[stat.rfind(')')? + 2..];
    let f: Vec<&str> = after.split_whitespace().collect();
    let ticks: f64 = f[11].parse::<f64>().ok()? + f[12].parse::<f64>().ok()?;
    let hwm = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?.lines().find(|l| l.starts_with("VmHWM:"))?.split_whitespace().nth(1)?.parse().ok()?;
    Some((ticks / 100.0, hwm))
}

/// Overhead of one long-running observe on an idle and on a busy pane. Run explicitly:
/// cargo test --release --test observe -- --ignored --nocapture overhead
#[test]
#[ignore]
fn overhead_over_60_seconds() {
    let secs: u64 = std::env::var("OBSERVE_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    let busy = "i=0; while :; do i=$((i+1)); case $((i%4)) in 0) c='|';; 1) c='/';; 2) c='-';; *) c='\\\\';; esac; printf '\\r%s Working %d  Progress: %d%%' \"$c\" $i $((i%100)); sleep 0.1; done";
    for (label, prog) in [("idle", "echo ready; sleep 3600"), ("busy", busy)] {
        let s = Session::start(&Spec::new(["sh", "-c", prog], 100, 40)).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let mut child = observe_cmd(&s.name, &s.pane.id, &[]).spawn().unwrap();
        let pid = child.id();
        let stdout = child.stdout.take().unwrap();
        let counter = std::thread::spawn(move || {
            let (mut n, mut bytes, mut max) = (0usize, 0usize, 0usize);
            for l in BufReader::new(stdout).lines() {
                let l = l.unwrap();
                n += 1;
                bytes += l.len() + 1;
                max = max.max(l.len());
            }
            (n, bytes, max)
        });
        let (cpu0, _) = proc_stats(pid).unwrap();
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_secs(secs));
        let (cpu1, hwm) = proc_stats(pid).unwrap();
        let wall = t0.elapsed().as_secs_f64();
        // SAFETY: plain kill(2) on our own child.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        let _stdin = child.stdin.take();
        let _ = child.wait();
        let (n, bytes, max) = counter.join().unwrap();
        eprintln!("OVERHEAD {label}: {:.2}% CPU over {wall:.0} s ({:.2} CPU-s), peak RSS {} kB, {n} lines ({:.1}/s), {bytes} B out, max line {max} B", (cpu1 - cpu0) / wall * 100.0, cpu1 - cpu0, hwm, n as f64 / wall);
    }
    let s = Session::start(&Spec::new(["sh", "-c", "echo ready; sleep 3600"], 100, 40)).unwrap();
    let mut walls = Vec::new();
    let mut bytes = 0;
    for _ in 0..10 {
        let t = Instant::now();
        let out = observe_cmd(&s.name, &s.pane.id, &["--once"]).spawn().unwrap().wait_with_output().unwrap();
        walls.push(t.elapsed().as_millis());
        bytes = out.stdout.len();
    }
    walls.sort();
    eprintln!("OVERHEAD --once: wall ms min {} median {} max {} over 10 calls, {bytes} B out", walls[0], walls[5], walls[9]);
}
