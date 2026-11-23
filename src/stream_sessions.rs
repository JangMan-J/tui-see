//! Bounded MCP stream ownership. Readers carry a sequence cursor; slow readers get a full baseline.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const MAX_SESSIONS: usize = 8;
const INITIAL_WAIT: Duration = Duration::from_secs(10);

struct Frame {
    seq: u64,
    update: Value,
    baseline: Value,
}

#[derive(Default)]
struct State {
    latest: Option<Frame>,
    ended: bool,
    error: Option<String>,
}

struct Session {
    cancelled: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Session {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            worker: Mutex::new(None),
        }
    }

    fn publish(&self, update: Value, mut baseline: Value) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("stream stopped".into());
        }
        let seq = update["seq"]
            .as_u64()
            .ok_or("stream update has no sequence number")?;
        baseline
            .as_object_mut()
            .ok_or("stream baseline is not an object")?
            .insert("seq".into(), json!(seq));
        let mut state = self.state.lock().unwrap();
        if state.latest.as_ref().is_some_and(|old| seq <= old.seq) {
            return Err("stream sequence did not advance".into());
        }
        // Exactly one delta and one complete baseline survive, regardless of producer/reader speed.
        state.latest = Some(Frame {
            seq,
            update,
            baseline,
        });
        self.changed.notify_all();
        Ok(())
    }

    fn finish(&self, result: Result<(), String>) {
        let mut state = self.state.lock().unwrap();
        state.ended = true;
        if !self.cancelled.load(Ordering::Acquire) {
            state.error = result.err();
        }
        self.changed.notify_all();
    }

    fn read(&self, id: &str, after_seq: Option<u64>, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(frame) = &state.latest {
                if after_seq.is_some_and(|after| after > frame.seq) {
                    return Err(format!(
                        "after_seq exceeds the current sequence {}",
                        frame.seq
                    ));
                }
                if after_seq.is_none_or(|after| after < frame.seq) {
                    let resync =
                        after_seq.is_some_and(|after| after.checked_add(1) != Some(frame.seq));
                    let baseline = after_seq.is_none() || resync;
                    return Ok(json!({
                        "session_id": id, "seq": frame.seq, "baseline": baseline, "resync": resync,
                        "update": if baseline { &frame.baseline } else { &frame.update },
                        "ended": state.ended, "error": state.error, "timed_out": false,
                    }));
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if state.ended || remaining.is_zero() {
                return Ok(json!({
                    "session_id": id, "seq": state.latest.as_ref().map(|frame| frame.seq),
                    "baseline": false, "resync": false, "update": null,
                    "ended": state.ended, "error": state.error, "timed_out": !state.ended,
                }));
            }
            let (next, _) = self.changed.wait_timeout(state, remaining).unwrap();
            state = next;
        }
    }

    fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.changed.notify_all();
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
        self.finish(Ok(()));
    }
}

#[derive(Default)]
pub struct Sessions {
    next_id: AtomicU64,
    closed: AtomicBool,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

impl Sessions {
    pub fn start(&self, argv: Vec<String>, cols: u16, rows: u16) -> Result<Value, String> {
        crate::stream::validate(&argv, cols, rows)?;
        let id = format!(
            "stream-{}-{}",
            std::process::id(),
            self.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let session = Arc::new(Session::new());
        let mut sessions = self.sessions.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err("MCP stream owner is shutting down".into());
        }
        if sessions.len() >= MAX_SESSIONS {
            return Err(format!(
                "at most {MAX_SESSIONS} streams may be open; stop an existing stream first"
            ));
        }
        let producer = session.clone();
        let worker = std::thread::Builder::new().name(id.clone()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::stream::run(
                    &argv,
                    cols,
                    rows,
                    &producer.cancelled,
                    |update, snapshot| {
                        let baseline = snapshot().ok_or("stream has no current baseline")?;
                        producer.publish(update, baseline)
                    },
                )
            }))
            .unwrap_or_else(|_| Err("stream worker panicked".into()));
            producer.finish(result);
        });
        match worker {
            Ok(worker) => *session.worker.lock().unwrap() = Some(worker),
            Err(error) => {
                return Err(format!("cannot start stream worker: {error}"));
            }
        }
        sessions.insert(id.clone(), session.clone());
        drop(sessions);
        match session.read(&id, None, INITIAL_WAIT) {
            Ok(initial) if !initial["update"].is_null() => Ok(initial),
            result => {
                self.stop(&id)?;
                match result {
                    Ok(value) => Err(value["error"]
                        .as_str()
                        .unwrap_or("stream did not produce an initial baseline within 10 seconds")
                        .into()),
                    Err(error) => Err(error),
                }
            }
        }
    }

    pub fn read(&self, id: &str, after_seq: Option<u64>, timeout_ms: u64) -> Result<Value, String> {
        if timeout_ms > 10_000 {
            return Err("timeout_ms must be between 0 and 10000".into());
        }
        let session = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| format!("unknown stream {id}"))?;
        session.read(id, after_seq, Duration::from_millis(timeout_ms))
    }

    pub fn stop(&self, id: &str) -> Result<Value, String> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| format!("unknown stream {id}"))?;
        session.stop();
        Ok(json!({"session_id": id, "stopped": true}))
    }

    pub fn shutdown(&self) {
        let sessions: Vec<_> = {
            let mut sessions = self.sessions.lock().unwrap();
            self.closed.store(true, Ordering::Release);
            sessions.drain().map(|(_, session)| session).collect()
        };
        // Cancel every producer before joining any, so shutdown time does not multiply with count.
        for session in &sessions {
            session.cancelled.store(true, Ordering::Release);
            session.changed.notify_all();
        }
        for session in sessions {
            session.stop();
        }
    }
}

impl Drop for Sessions {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish(session: &Session, seq: u64) {
        session
            .publish(
                json!({"seq": seq, "type": "delta", "changed": seq}),
                json!({"type": "keyframe", "cells": [seq]}),
            )
            .unwrap();
    }

    #[test]
    fn each_reader_gets_a_baseline_and_slow_readers_resynchronize() {
        let session = Session::new();
        publish(&session, 1);
        let first = session.read("test", None, Duration::ZERO).unwrap();
        assert_eq!(first["update"]["type"], "keyframe");
        assert_eq!(first["seq"], 1);
        publish(&session, 2);
        let current = session.read("test", Some(1), Duration::ZERO).unwrap();
        assert_eq!(current["update"]["type"], "delta");
        assert_eq!(current["resync"], false);
        let new_reader = session.read("test", None, Duration::ZERO).unwrap();
        assert_eq!(new_reader["update"]["cells"], json!([2]));
        assert_eq!(new_reader["baseline"], true);
        for seq in 3..1000 {
            publish(&session, seq);
        }
        let slow = session.read("test", Some(1), Duration::ZERO).unwrap();
        assert_eq!(slow["seq"], 999);
        assert_eq!(slow["update"]["seq"], 999);
        assert_eq!(slow["update"]["cells"], json!([999]));
        assert_eq!(slow["resync"], true);
    }

    #[test]
    fn timeout_and_termination_are_distinct_and_future_cursors_fail() {
        let session = Session::new();
        publish(&session, 1);
        let waiting = session.read("test", Some(1), Duration::ZERO).unwrap();
        assert_eq!(waiting["timed_out"], true);
        assert_eq!(waiting["ended"], false);
        assert!(session.read("test", Some(2), Duration::ZERO).is_err());
        session.finish(Err("fixture failed".into()));
        let ended = session
            .read("test", Some(1), Duration::from_secs(1))
            .unwrap();
        assert_eq!(ended["timed_out"], false);
        assert_eq!(ended["ended"], true);
        assert_eq!(ended["error"], "fixture failed");
    }

    #[test]
    fn shutdown_cancels_and_joins_all_workers() {
        let sessions = Sessions::default();
        let reaped = Arc::new(AtomicBool::new(false));
        let session = Arc::new(Session::new());
        let worker_session = session.clone();
        let worker_reaped = reaped.clone();
        *session.worker.lock().unwrap() = Some(std::thread::spawn(move || {
            while !worker_session.cancelled.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            worker_reaped.store(true, Ordering::Release);
        }));
        sessions
            .sessions
            .lock()
            .unwrap()
            .insert("test".into(), session);
        drop(sessions);
        assert!(reaped.load(Ordering::Acquire));
    }
}
