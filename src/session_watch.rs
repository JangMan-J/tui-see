//! Session watch: one process watches several panes of one Zellij session through a single
//! `zellij subscribe` stream and prints compact NDJSON events (and optionally POSTs them to a hub):
//!
//! - `jing.watch.panes`: the watched pane set (at start and whenever it changes);
//! - `jing.pane.state`: a pane's state changed (moving/animating/still/blind/exited/gone, as observe);
//! - `jing.pane.modal`: a settled interactive modal with its choices ([crate::modal]);
//! - `jing.pane.modal_cleared`: that modal went away;
//! - `jing.watch.end`: the watcher stopped.
//!
//! A modal counts as settled when its choices and selection held still for `settle_ms` across the
//! stream's frames (cells the separator knows as animation are masked out), and one post-quiet
//! `dump-screen` of that pane agrees. That confirmation read is the only per-pane subprocess.
//!
//! [answer] dispatches a chosen modal option to an explicit pane by choice id, verifying each arrow
//! step on screen before it presses Enter.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::frames::{self, MultiSubscriber};
use crate::modal::{self, Modal};
use crate::observe::{self, Config as ObserveConfig, Source, State, Tracker};
use crate::screen::Screen;
use crate::zellij;

/// Detection runs at most this often per pane.
const DETECT_MS: u64 = 40;

#[derive(Clone, Debug)]
pub struct Config {
    pub session: String,
    /// Explicit panes; `None` watches every terminal pane of the session except this process's own,
    /// following panes as they open and close.
    pub panes: Option<Vec<String>>,
    /// Pane facts (list-panes) refresh interval.
    pub poll_ms: u64,
    /// How long a modal's choices must hold still before it is reported.
    pub settle_ms: u64,
    pub max_ms: Option<u64>,
    /// `http://host[:port]/path`: each event is also POSTed here as JSON.
    pub webhook: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Per-pane core (pure, injected clock in milliseconds)
// ---------------------------------------------------------------------------------------------

pub struct PaneWatch {
    pub pane: String,
    session: String,
    wall0_ms: u64,
    settle_ms: u64,
    tracker: Tracker,
    last_state: Option<State>,
    /// Newest detection and the time its key was first seen.
    candidate: Option<Modal>,
    since_ms: u64,
    /// The modal last reported (None after a clear).
    emitted: Option<Modal>,
    dirty: bool,
    last_detect_ms: Option<u64>,
}

fn same(a: &Option<Modal>, b: &Option<Modal>) -> bool {
    a.as_ref().map(Modal::key) == b.as_ref().map(Modal::key)
}

impl PaneWatch {
    pub fn new(session: &str, pane: &str, poll_ms: u64, settle_ms: u64, wall0_ms: u64, now_ms: u64) -> PaneWatch {
        let cfg = ObserveConfig { session: session.into(), pane: pane.into(), poll_ms, heartbeat_ms: u64::MAX / 4, lines: 1 };
        PaneWatch {
            pane: pane.into(),
            session: session.into(),
            wall0_ms,
            settle_ms,
            tracker: Tracker::new(cfg, wall0_ms, now_ms),
            last_state: None,
            candidate: None,
            since_ms: now_ms,
            emitted: None,
            dirty: false,
            last_detect_ms: None,
        }
    }

    pub fn facts(&mut self, f: observe::Facts) {
        self.tracker.facts(f);
    }

    pub fn mark_gone(&mut self) {
        self.tracker.mark_gone();
    }

    pub fn done(&self) -> bool {
        self.tracker.done
    }

    pub fn frame(&mut self, now: u64, source: Source, text: &str) {
        self.tracker.frame(now, source, text);
        self.dirty = true;
    }

    fn detect(&self) -> Option<Modal> {
        let screen = self.tracker.screen()?;
        let t = &self.tracker;
        modal::detect_masked(screen, &|r, c| t.animated(r, c))
    }

    fn event(&self, kind: &str, now: u64) -> Value {
        json!({"type": kind, "v": 1, "session": self.session, "pane": self.pane, "t_ms": self.wall0_ms + now})
    }

    /// Advance to `now`. Returns the events due, and whether a modal change has settled and wants
    /// one confirmation read ([PaneWatch::confirm]) before it is reported.
    pub fn poll(&mut self, now: u64) -> (Vec<Value>, bool) {
        let mut out = Vec::new();
        if let Some(line) = self.tracker.tick(now).pop() {
            let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let state = v["state"].as_str().unwrap_or("");
            let prev = self.last_state.map(State::as_str);
            if prev != Some(state) {
                let mut e = self.event("jing.pane.state", now);
                e["state"] = json!(state);
                e["prev"] = json!(prev);
                e["tail_line"] = v["tail_line"].clone();
                e["footer"] = v["footer"].as_array().and_then(|f| f.last()).cloned().unwrap_or(Value::Null);
                e["animation_hz"] = v["animation_hz"].clone();
                out.push(e);
                self.last_state = [State::Moving, State::Animating, State::Still, State::Blind, State::Exited, State::Gone].into_iter().find(|s| s.as_str() == state);
            }
        }
        if self.tracker.done {
            if self.emitted.take().is_some() {
                out.push(self.event("jing.pane.modal_cleared", now));
            }
            return (out, false);
        }
        if self.dirty && self.last_detect_ms.is_none_or(|t| now.saturating_sub(t) >= DETECT_MS) {
            self.dirty = false;
            self.last_detect_ms = Some(now);
            let m = self.detect();
            if !same(&m, &self.candidate) {
                self.since_ms = now;
            }
            self.candidate = m;
        }
        let want = !same(&self.candidate, &self.emitted) && now.saturating_sub(self.since_ms) >= self.settle_ms;
        (out, want)
    }

    /// The post-quiet confirmation read: `text` is a fresh dump of the pane (None when it failed).
    /// Reports the modal (or its clearing) when the read agrees with the settled candidate.
    pub fn confirm(&mut self, now: u64, text: Option<&str>) -> Vec<Value> {
        let Some(text) = text else {
            self.since_ms = now; // retry after another settle window
            return Vec::new();
        };
        self.tracker.frame(now, Source::Poll, text);
        let m = self.detect();
        if !same(&m, &self.candidate) {
            self.candidate = m;
            self.since_ms = now;
            return Vec::new();
        }
        self.candidate = m.clone();
        let mut out = Vec::new();
        match &m {
            Some(modal) => {
                let mut e = self.event("jing.pane.modal", now);
                e["settled_ms"] = json!(now.saturating_sub(self.since_ms));
                e["modal"] = json!(modal);
                out.push(e);
            }
            None => {
                let mut e = self.event("jing.pane.modal_cleared", now);
                e["was"] = json!(self.emitted.as_ref().map(|m| m.kind));
                out.push(e);
            }
        }
        self.emitted = m;
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------------------------

struct Sink {
    hook: Option<std::sync::mpsc::Sender<String>>,
}

impl Sink {
    fn new(webhook: Option<&str>) -> Result<Sink, String> {
        let Some(url) = webhook else { return Ok(Sink { hook: None }) };
        let target = parse_http_url(url)?;
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for body in rx {
                if let Err(e) = post(&target, &body) {
                    eprintln!("jing-sight session-watch: webhook: {e}");
                }
            }
        });
        Ok(Sink { hook: Some(tx) })
    }

    fn emit(&self, v: &Value) -> bool {
        let line = v.to_string();
        if let Some(h) = &self.hook {
            let _ = h.send(line.clone());
        }
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}").and_then(|_| out.flush()).is_ok()
    }
}

/// (host:port, host header, path) of an `http://` URL.
fn parse_http_url(url: &str) -> Result<(String, String, String), String> {
    let rest = url.strip_prefix("http://").ok_or("webhook url must start with http://")?;
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
    if host.is_empty() {
        return Err("webhook url has no host".into());
    }
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
    Ok((addr, host.to_string(), path))
}

fn post((addr, host, path): &(String, String, String), body: &str) -> Result<(), String> {
    use std::net::ToSocketAddrs;
    let sa = addr.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("unresolvable host")?;
    let mut s = std::net::TcpStream::connect_timeout(&sa, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok();
    write!(s, "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).map_err(|e| e.to_string())?;
    let mut status = [0u8; 12];
    let n = s.read(&mut status).map_err(|e| e.to_string())?;
    let line = String::from_utf8_lossy(&status[..n]);
    if !line.starts_with("HTTP/1.") || !line[9..].starts_with('2') {
        return Err(format!("unexpected response {line:?}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// I/O loop
// ---------------------------------------------------------------------------------------------

static TERM: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    TERM.store(true, Ordering::SeqCst);
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// One list-panes (and list-tabs) for every pane: (facts per watched id, default pane set).
fn read_all(session: &str) -> Result<(String, Option<String>, Vec<String>), String> {
    let raw = zellij::zellij(Some(session), &["action", "list-panes", "--all", "--json"])?;
    let tabs = zellij::zellij(Some(session), &["action", "list-tabs", "--json"]).ok();
    let me = zellij::self_pane_id(Some(session));
    let ids = zellij::parse_panes(&raw, me.as_deref())?.into_iter().filter(|p| !p.is_plugin && !p.is_self).map(|p| p.id).collect();
    Ok((raw, tabs, ids))
}

pub fn run(cfg: Config) -> Result<(), String> {
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
    }
    let sink = Sink::new(cfg.webhook.as_deref())?;
    let t0 = Instant::now();
    let t0_ns = frames::monotonic_ns();
    let wall0 = wall_ms();
    let now = || t0.elapsed().as_millis() as u64;
    let session = cfg.session.clone();
    let fixed: Option<Vec<String>> = cfg.panes.as_ref().map(|p| p.iter().map(|x| zellij::normalize(x)).collect());
    let mut watchers: BTreeMap<String, PaneWatch> = BTreeMap::new();
    let mut sub: Option<MultiSubscriber> = None;
    let mut last_facts: Option<u64> = None;
    let mut resubscribe = true;
    let mut last_sub_try = 0u64;

    let result = loop {
        let n = now();
        if TERM.load(Ordering::SeqCst) || cfg.max_ms.is_some_and(|m| n >= m) {
            break Ok(());
        }
        if last_facts.is_none_or(|t| n.saturating_sub(t) >= cfg.poll_ms) {
            last_facts = Some(n);
            match read_all(&session) {
                Ok((raw, tabs, ids)) => {
                    let want = fixed.clone().unwrap_or(ids);
                    for id in &want {
                        if !watchers.contains_key(id) {
                            watchers.insert(id.clone(), PaneWatch::new(&session, id, cfg.poll_ms, cfg.settle_ms, wall0, n));
                            resubscribe = true;
                        }
                    }
                    for (id, w) in watchers.iter_mut() {
                        match observe::parse_facts(&raw, tabs.as_deref(), id) {
                            Ok(Some(f)) => w.facts(f),
                            Ok(None) => w.mark_gone(),
                            Err(_) => {}
                        }
                    }
                }
                Err(e) if watchers.is_empty() => break Err(format!("cannot list panes of session {session}: {e}")),
                Err(_) => {}
            }
        }
        // New or removed panes resubscribe at once; a dead subscription is retried every 500 ms.
        if !watchers.is_empty() && (resubscribe || (sub.is_none() && n.saturating_sub(last_sub_try) >= 500)) {
            last_sub_try = n;
            resubscribe = false;
            let ids: Vec<String> = watchers.keys().cloned().collect();
            drop(sub.take());
            sub = MultiSubscriber::start(Some(&session), &ids).ok();
            if sub.is_some() {
                sink.emit(&json!({"type": "jing.watch.panes", "v": 1, "session": session, "t_ms": wall0 + n, "panes": ids}));
            }
        }
        // Frames from the one subscription, routed by pane.
        if let Some(s) = sub.as_ref() {
            match s.rx.recv_timeout(Duration::from_millis(DETECT_MS)) {
                Ok(first) => {
                    let mut batch = vec![first];
                    batch.extend(s.rx.try_iter());
                    for (at, pane, vp) in batch {
                        if let Some(w) = watchers.get_mut(&pane) {
                            w.frame(at.saturating_sub(t0_ns) / 1_000_000, Source::Stream, &vp.join("\n"));
                        }
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => sub = None,
            }
        } else {
            std::thread::sleep(Duration::from_millis(DETECT_MS));
        }
        let mut open = true;
        for w in watchers.values_mut() {
            let (events, want) = w.poll(now());
            open &= events.iter().all(|e| sink.emit(e));
            if want {
                let dump = zellij::dump(Some(&session), &w.pane).ok();
                open &= w.confirm(now(), dump.as_deref()).iter().all(|e| sink.emit(e));
            }
        }
        if !open {
            break Ok(()); // stdout closed
        }
        let before = watchers.len();
        watchers.retain(|_, w| !w.done());
        if watchers.len() != before {
            resubscribe = true;
        }
        if watchers.is_empty() && fixed.is_some() && last_facts.is_some() {
            break Ok(());
        }
    };
    drop(sub);
    sink.emit(&json!({"type": "jing.watch.end", "v": 1, "session": session, "t_ms": wall0 + now()}));
    // Give the webhook thread a moment to deliver the last events.
    if cfg.webhook.is_some() {
        std::thread::sleep(Duration::from_millis(200));
    }
    result
}

// ---------------------------------------------------------------------------------------------
// One-shot read and dispatch
// ---------------------------------------------------------------------------------------------

fn read_screen(session: Option<&str>, pane: &zellij::Pane) -> Result<Screen, String> {
    let dump = zellij::dump(session, &pane.id)?;
    Ok(Screen::from_ansi_rows(&dump, pane.cols, pane.rows))
}

/// The modal on a pane right now (`modal: null` when there is none). Reads only.
pub fn read_modal(session: Option<&str>, pane: &str) -> Result<Value, String> {
    let p = zellij::find_pane(session, pane)?;
    let m = modal::detect(&read_screen(session, &p)?);
    Ok(json!({"session": session, "pane": p.id, "modal": m}))
}

fn send(session: Option<&str>, pane: &str, key: &str) -> Result<(), String> {
    // A one-character answer ("y") is typed; anything else is a key name.
    let action = if key.chars().count() == 1 { "write-chars" } else { "send-keys" };
    zellij::zellij(session, &["action", action, "--pane-id", pane, "--", key]).map(|_| ())
}

/// Pick choice `choice_id` of the modal on an explicit pane. Arrow steps are verified on screen one
/// at a time; Enter is pressed only when the selection reached the choice. Refuses (and fires
/// nothing further) when there is no modal, the id or expected label does not match, or a step does
/// not land. Dispatch is not proof of effect: the receipt reports the modal seen afterwards.
pub fn answer(session: Option<&str>, pane: &str, choice_id: &str, expect_label: Option<&str>, timeout_ms: u64) -> Result<Value, String> {
    let p = crate::interact::target(session, pane)?;
    let refused = |reason: String, sent: &[String]| json!({"stage": "refused", "reason": reason, "session": session, "pane": p.id, "choice": choice_id, "keys_sent": sent});
    let Some(m) = modal::detect(&read_screen(session, &p)?) else {
        return Ok(refused("no modal on the pane".into(), &[]));
    };
    let Some(target) = m.choices.iter().position(|c| c.id == choice_id) else {
        let ids: Vec<&str> = m.choices.iter().map(|c| c.id.as_str()).collect();
        return Ok(refused(format!("no choice {choice_id:?}; choices: {}", ids.join(", ")), &[]));
    };
    let choice = m.choices[target].clone();
    if let Some(l) = expect_label.filter(|l| *l != choice.label) {
        return Ok(refused(format!("choice {choice_id} is {:?}, not {l:?}", choice.label), &[]));
    }
    let mut sent: Vec<String> = Vec::new();
    let keys = choice.key_sequence.clone();
    let (steps, finish) = keys.split_at(keys.len().saturating_sub(1));
    let from = m.choices.iter().position(|c| c.selected);
    for (k, key) in steps.iter().enumerate() {
        send(session, &p.id, key)?;
        sent.push(key.clone());
        if m.layout == "confirm" {
            continue;
        }
        // The selection must move exactly one step toward the target before the next key.
        let Some(from) = from else { return Ok(refused("no selected choice to navigate from".into(), &sent)) };
        let idx = if target > from { from + k + 1 } else { from - k - 1 };
        let want = &m.choices[idx].id;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let now_sel = modal::detect(&read_screen(session, &p)?).and_then(|x| x.selected().map(|c| c.id.clone()));
            if now_sel.as_ref() == Some(want) {
                break;
            }
            if Instant::now() >= deadline {
                return Ok(refused(format!("selection is {now_sel:?}, expected {want:?} after {key}; Enter not pressed"), &sent));
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    for key in finish {
        send(session, &p.id, key)?;
        sent.push(key.clone());
    }
    std::thread::sleep(Duration::from_millis(150));
    let after = read_screen(session, &p).ok().and_then(|s| modal::detect(&s));
    Ok(json!({
        "stage": "backend-dispatched",
        "effect": "unknown",
        "session": session,
        "pane": p.id,
        "choice": {"id": choice.id, "label": choice.label},
        "keys_sent": sent,
        "modal_after": after,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const W0: u64 = 1_000_000;

    fn watcher(settle_ms: u64) -> PaneWatch {
        let mut w = PaneWatch::new("s", "terminal_1", 1000, settle_ms, W0, 0);
        w.facts(observe::Facts { rows: 12, cols: 60, ..Default::default() });
        w
    }

    const DIALOG: &str = " Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently (esc)\n";

    fn types(events: &[Value]) -> Vec<String> {
        events.iter().map(|e| e["type"].as_str().unwrap().to_string()).collect()
    }

    /// Drive a watcher with frames at `step` ms from `t`; confirm reads return the latest frame.
    /// Returns the events and the end time.
    fn drive(w: &mut PaneWatch, mut t: u64, frames: &[String], step: u64, extra_ms: u64) -> (Vec<Value>, u64) {
        let mut out = Vec::new();
        let mut last = String::new();
        for f in frames {
            t += step;
            w.frame(t, Source::Stream, f);
            last = f.clone();
            let (ev, want) = w.poll(t);
            out.extend(ev);
            if want {
                out.extend(w.confirm(t, Some(&last)));
            }
        }
        let end = t + extra_ms;
        while t < end {
            t += 20;
            let (ev, want) = w.poll(t);
            out.extend(ev);
            if want {
                out.extend(w.confirm(t, Some(&last)));
            }
        }
        (out, t)
    }

    #[test]
    fn a_dialog_is_reported_once_after_it_settles_and_cleared_when_gone() {
        let mut w = watcher(150);
        let mut frames = vec!["⠋ Working".to_string(); 3];
        frames.extend(vec![DIALOG.to_string(); 2]);
        let (ev, t) = drive(&mut w, 0, &frames, 50, 400);
        let modals: Vec<&Value> = ev.iter().filter(|e| e["type"] == "jing.pane.modal").collect();
        assert_eq!(modals.len(), 1, "{:?}", types(&ev));
        let m = &modals[0]["modal"];
        assert_eq!(m["kind"], "permission");
        assert_eq!(m["choices"][1]["label"], "No, and tell Claude what to do differently (esc)");
        assert_eq!(m["choices"][1]["key_sequence"], json!(["Down", "Enter"]));
        assert!(modals[0]["settled_ms"].as_u64().unwrap() >= 150);
        // The dialog goes away: one clear.
        let (ev, _) = drive(&mut w, t, &["✔ done".to_string()], 50, 400);
        assert_eq!(types(&ev).iter().filter(|t| *t == "jing.pane.modal_cleared").count(), 1, "{:?}", types(&ev));
    }

    #[test]
    fn spinner_activity_never_raises_a_modal() {
        // A high-frequency spinner, a progress counter and a numbered (unmarked) plan, for 4 s.
        let glyphs = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let frames: Vec<String> = (0..50)
            .map(|i| format!("Plan:\n1. Build\n2. Test\n{} Working… {}% (esc to interrupt)\n", glyphs[i % glyphs.len()], i * 2))
            .collect();
        let mut w = watcher(150);
        let (ev, _) = drive(&mut w, 0, &frames, 80, 500);
        assert!(!ev.iter().any(|e| e["type"].as_str().unwrap().starts_with("jing.pane.modal")), "{:?}", types(&ev));
        assert!(ev.iter().any(|e| e["type"] == "jing.pane.state"), "{:?}", types(&ev));
    }

    #[test]
    fn spinner_corpus_recording_never_raises_a_modal() {
        let rec = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/corpus/spinner-ends.frames.ndjson")).unwrap();
        let mut w = PaneWatch::new("s", "terminal_1", 1000, 150, W0, 0);
        let mut t = 0;
        for line in rec.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            if v["type"] != "frame" {
                continue;
            }
            let s = Screen::from_frame_json(&v).unwrap();
            let text: Vec<String> = (0..s.rows).map(|r| s.text(r, 0, s.cols - 1)).collect();
            t = v["t"].as_u64().unwrap() / 1_000_000;
            w.frame(t, Source::Stream, &text.join("\n"));
            let (ev, want) = w.poll(t);
            assert!(!want && !ev.iter().any(|e| e["type"] == "jing.pane.modal"));
        }
        let (ev, want) = w.poll(t + 1000);
        assert!(!want && !ev.iter().any(|e| e["type"] == "jing.pane.modal"));
    }

    #[test]
    fn a_selection_move_reports_the_modal_again_and_a_disagreeing_read_waits() {
        let mut w = watcher(100);
        let (ev, t) = drive(&mut w, 0, &[DIALOG.to_string()], 20, 200);
        assert_eq!(types(&ev).iter().filter(|t| *t == "jing.pane.modal").count(), 1);
        let t = t + 100;
        let moved = " Do you want to proceed?\n   1. Yes\n ❯ 2. No, and tell Claude what to do differently (esc)\n";
        // The confirmation read still shows the old selection: nothing is reported yet.
        w.frame(t, Source::Stream, moved);
        let _ = w.poll(t);
        let (_, want) = w.poll(t + 120);
        assert!(want);
        assert!(w.confirm(t + 120, Some(DIALOG)).is_empty());
        let (ev, _) = drive(&mut w, t + 140, &[moved.to_string()], 20, 300);
        let m: Vec<&Value> = ev.iter().filter(|e| e["type"] == "jing.pane.modal").collect();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0]["modal"]["choices"][1]["selected"], true);
    }

    #[test]
    fn webhook_posts_the_event_body() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut buf = vec![0u8; 4096];
            let n = c.read(&mut buf).unwrap();
            c.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        post(&parse_http_url(&format!("http://127.0.0.1:{port}/events")).unwrap(), r#"{"type":"jing.pane.modal"}"#).unwrap();
        let req = srv.join().unwrap();
        assert!(req.starts_with("POST /events HTTP/1.1\r\n"), "{req}");
        assert!(req.ends_with(r#"{"type":"jing.pane.modal"}"#), "{req}");
    }

    #[test]
    fn webhook_urls_parse() {
        assert_eq!(parse_http_url("http://127.0.0.1:8080/hub/events").unwrap(), ("127.0.0.1:8080".into(), "127.0.0.1:8080".into(), "/hub/events".into()));
        assert_eq!(parse_http_url("http://hub").unwrap().0, "hub:80");
        assert!(parse_http_url("https://hub").is_err());
    }
}
