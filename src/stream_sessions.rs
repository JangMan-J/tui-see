//! Bounded MCP stream ownership. Readers carry a sequence cursor; slow readers get a full baseline.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const MAX_SESSIONS: usize = 8;
const INITIAL_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct View {
    pub region: crate::region::Region,
    pub zones: (usize, usize),
}

struct Frame {
    seq: u64,
    update: Value,
    baseline: Value,
    screen: crate::screen::Screen,
}

#[derive(Default)]
struct State {
    latest: Option<Frame>,
    previous: Option<(crate::screen::Screen, u64)>,
    changed_at: Vec<u64>,
    resized_at: u64,
    ended: bool,
    error: Option<String>,
    source: Option<SourceFrame>,
    source_revision: u64,
    next_waiter: u64,
    waiters: HashMap<u64, TextWaiter>,
}

struct SourceFrame {
    screen: crate::screen::Screen,
    observation: Value,
    text: String,
    source_ms: u64,
    received: Instant,
}

struct TextWaiter {
    contains: String,
    matched_revision: Option<u64>,
}

struct GuardRun {
    stop: Arc<AtomicBool>,
    worker: JoinHandle<()>,
}

struct Session {
    cancelled: AtomicBool,
    input: Mutex<Option<crate::tui_test::InputHandle>>,
    state: Mutex<State>,
    changed: Condvar,
    worker: Mutex<Option<JoinHandle<()>>>,
    started: Instant,
    argv: Mutex<Vec<String>>,
    external_name: Option<String>,
    native_name: Mutex<Option<String>>,
    delta: Mutex<crate::delta::DeltaState>,
    foreground: Mutex<()>,
    guard: Mutex<Option<GuardRun>>,
    guard_receipt: Mutex<Value>,
}

impl Session {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            input: Mutex::new(None),
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            worker: Mutex::new(None),
            started: Instant::now(),
            argv: Mutex::new(Vec::new()),
            external_name: None,
            native_name: Mutex::new(None),
            delta: Mutex::new(crate::delta::DeltaState::default()),
            foreground: Mutex::new(()),
            guard: Mutex::new(None),
            guard_receipt: Mutex::new(json!({"status":"stopped", "stage":"disarmed", "steps":[]})),
        }
    }

    fn publish(&self, update: Value, mut baseline: Value, screen: &crate::screen::Screen) -> Result<(), String> {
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
        let previous = state.latest.take();
        if previous.as_ref().is_none_or(|old| old.screen.cols != screen.cols || old.screen.rows != screen.rows) {
            state.changed_at = vec![seq; screen.cells.len()];
            state.resized_at = seq;
        } else if let Some(old) = &previous {
            for (index, (before, after)) in old.screen.cells.iter().zip(&screen.cells).enumerate() {
                if before != after { state.changed_at[index] = seq; }
            }
            if old.screen.cursor != screen.cursor {
                for (row,col) in [old.screen.cursor, screen.cursor].into_iter().flatten() {
                    if row < screen.rows && col < screen.cols { state.changed_at[row*screen.cols+col] = seq; }
                }
            }
        }
        for rect in crate::vision_stream::motion_regions(&update) {
            for row in rect[0]..=rect[2].min(screen.rows.saturating_sub(1)) {
                for col in rect[1]..=rect[3].min(screen.cols.saturating_sub(1)) {
                    state.changed_at[row*screen.cols+col] = seq;
                }
            }
        }
        state.previous = previous.map(|old| (old.screen, old.seq));
        // Bounded retained screens and per-cell stamps support independent regional readers.
        state.latest = Some(Frame {
            seq,
            update,
            baseline,
            screen: screen.clone(),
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

    fn source(&self, screen: &crate::screen::Screen, observation: &Value, source_ms: u64) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) { return Err("stream stopped".into()); }
        let text = (0..screen.rows).map(|row| screen.text(row, 0, screen.cols)).collect::<Vec<_>>().join("\n");
        let mut state = self.state.lock().unwrap();
        state.source_revision = state.source_revision.saturating_add(1);
        let revision = state.source_revision;
        for waiter in state.waiters.values_mut() {
            if waiter.matched_revision.is_none() && text.contains(&waiter.contains) {
                waiter.matched_revision = Some(revision);
            }
        }
        self.delta.lock().unwrap().ingest(screen, self.elapsed_ms());
        state.source = Some(SourceFrame { screen: screen.clone(), observation: observation.clone(), text, source_ms, received: Instant::now() });
        self.changed.notify_all();
        Ok(())
    }

    fn elapsed_ms(&self) -> u64 { self.started.elapsed().as_millis().min(u64::MAX as u128) as u64 }

    fn check_live(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) { return Err("stream stopped".into()); }
        if self.state.lock().unwrap().ended { return Err("stream has ended".into()); }
        Ok(())
    }

    fn observation(&self) -> Result<Value, String> {
        self.check_live()?;
        let state = self.state.lock().unwrap();
        let source = state.source.as_ref().ok_or("stream has no source frame")?;
        let age = source.received.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let mut value = source.observation.clone();
        for list in ["markers", "chips"] {
            for marker in value[list].as_array_mut().into_iter().flatten() {
                if let Some(velocity_age) = marker["velocity_age_ms"].as_u64() {
                    marker["velocity_age_ms"] = json!(velocity_age.saturating_add(age));
                }
            }
        }
        value["source_revision"] = json!(state.source_revision);
        value["observed_at_ms"] = json!(source.source_ms);
        value["source_age_ms"] = json!(age);
        Ok(value)
    }

    fn dispatch_key(&self, key: &str) -> Result<Value, String> {
        validate_input(Some(key), None, None, 0)?;
        let input = self.input.lock().unwrap();
        self.check_live()?;
        let handle = input.as_ref().ok_or("stream input is unavailable")?;
        handle.dispatch(Some(key), None, None)?;
        Ok(json!({"stage":"backend-dispatched", "key":key, "effect":"unknown"}))
    }

    fn wait_text(&self, id: &str, contains: &str, timeout_ms: u64) -> Result<Value, String> {
        if contains.is_empty() || contains.len() > 4096 || contains.contains('\0') {
            return Err("contains must contain 1..4096 bytes without NUL".into());
        }
        if timeout_ms > 10000 { return Err("timeout_ms must be between 0 and 10000".into()); }
        let began = Instant::now();
        let deadline = began + Duration::from_millis(timeout_ms);
        let mut state = self.state.lock().unwrap();
        if state.waiters.len() >= 32 { return Err("at most 32 text waits may be active per stream".into()); }
        let token = state.next_waiter;
        state.next_waiter = token.wrapping_add(1);
        let matched = state.source.as_ref().is_some_and(|source| source.text.contains(contains)).then_some(state.source_revision);
        state.waiters.insert(token, TextWaiter { contains: contains.into(), matched_revision: matched });
        loop {
            let matched = state.waiters[&token].matched_revision;
            let remaining = deadline.saturating_duration_since(Instant::now());
            let cancelled = self.cancelled.load(Ordering::Acquire);
            if matched.is_some() || state.ended || cancelled || remaining.is_zero() {
                state.waiters.remove(&token);
                return Ok(json!({"session_id":id, "contains":contains, "matched":matched.is_some(),
                    "source_revision":matched.unwrap_or(state.source_revision), "elapsed_ms":began.elapsed().as_millis() as u64,
                    "ended":state.ended, "cancelled":cancelled, "timed_out":matched.is_none() && !state.ended && !cancelled && remaining.is_zero()}));
            }
            let (next, _) = self.changed.wait_timeout(state, remaining).unwrap();
            state = next;
        }
    }

    fn stop_guard(&self) -> Result<Value, String> {
        let run = self.guard.lock().unwrap().take();
        if let Some(run) = run {
            run.stop.store(true, Ordering::Release);
            self.changed.notify_all();
            let _ = run.worker.join();
        }
        let mut receipt = self.guard_receipt.lock().unwrap();
        if receipt["status"] == "armed" || receipt["stage"] == "armed" {
            receipt["status"] = json!("stopped");
            receipt["stage"] = json!("disarmed");
            receipt["stop_reason"] = json!("stopped");
        }
        Ok(receipt.clone())
    }

    fn arm_guard(self: &Arc<Self>, options: crate::guard::Options) -> Result<Value, String> {
        self.check_live()?;
        self.stop_guard()?;
        let initial = crate::guard::prepare(self.as_ref(), &options)?;
        *self.guard_receipt.lock().unwrap() = initial.clone();
        if initial["stage"] == "refused" { return Ok(initial); }
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let target = self.clone();
        let first = initial.clone();
        let worker = std::thread::Builder::new().name("tui-see-guard".into()).spawn(move || {
            let result = crate::guard::worker(target.as_ref(), &options, &worker_stop, first, |value| {
                *target.guard_receipt.lock().unwrap() = value;
            });
            match result {
                Ok(value) => *target.guard_receipt.lock().unwrap() = value,
                Err(error) => {
                    let mut receipt = target.guard_receipt.lock().unwrap();
                    receipt["status"] = json!("stopped");
                    receipt["stage"] = json!("refused");
                    receipt["reason"] = json!(error);
                }
            }
        }).map_err(|error| format!("cannot start guard: {error}"))?;
        *self.guard.lock().unwrap() = Some(GuardRun { stop, worker });
        Ok(initial)
    }

    fn enable_input(&self, handle: crate::tui_test::InputHandle) -> Result<(), String> {
        let mut input = self.input.lock().unwrap();
        if self.cancelled.load(Ordering::Acquire) {
            handle.disable();
            return Err("stream stopped".into());
        }
        *self.native_name.lock().unwrap() = Some(handle.session_name().to_owned());
        *input = Some(handle);
        Ok(())
    }

    fn input(
        &self, id: &str, key: Option<&str>, text: Option<&str>, click: Option<(usize, usize)>,
        after_seq: Option<u64>, timeout_ms: u64, view: Option<&View>,
    ) -> Result<Value, String> {
        validate_input(key, text, click, timeout_ms)?;
        let watermark;
        let mut regional_base_unchanged = false;
        {
            // Input and stop share this lock; once cancellation is set no new dispatch can begin.
            let input = self.input.lock().unwrap();
            if self.cancelled.load(Ordering::Acquire) {
                return Err("stream stopped".into());
            }
            let handle = input.as_ref().ok_or("stream input is not available")?;
            {
                let state = self.state.lock().unwrap();
                if state.ended {
                    return Err("stream has ended".into());
                }
                let frame = state.latest.as_ref().ok_or("stream has no visual baseline")?;
                watermark = frame.seq;
                if let Some(view) = view {
                    let rect = view.region.resolve(frame.screen.rows, frame.screen.cols, view.zones)?;
                    regional_base_unchanged = after_seq.is_some_and(|after| state.resized_at <= after &&
                        !(rect[0]..=rect[2]).any(|row| (rect[1]..=rect[3]).any(|col| state.changed_at[row*frame.screen.cols+col] > after)));
                }
                if after_seq.is_some_and(|seq| seq > watermark) {
                    return Err(format!("after_seq exceeds the current sequence {watermark}"));
                }
                if let Some((row, col)) = click {
                    let rows = frame.baseline["rows"].as_u64().ok_or("baseline has no row count")?;
                    let cols = frame.baseline["cols"].as_u64().ok_or("baseline has no column count")?;
                    if row as u64 >= rows || col as u64 >= cols {
                        return Err(format!("click is outside the current {cols}x{rows} viewport"));
                    }
                }
            }
            handle.dispatch(key, text, click)
                .map_err(|error| format!("input dispatch failed; delivery is unverified and was not retried: {error}"))?;
        }
        self.input_receipt(id, watermark, after_seq, timeout_ms, view, regional_base_unchanged)
    }

    fn input_receipt(&self, id: &str, watermark: u64, after_seq: Option<u64>, timeout_ms: u64, view: Option<&View>, regional_base_unchanged: bool) -> Result<Value, String> {
        // Observe after the pre-dispatch watermark; another producer event may be unrelated to input.
        let mut receipt = self.read_view(id, Some(watermark), Duration::from_millis(timeout_ms), view).map_err(|error| format!("input dispatched once; observation failed: {error}"))?;
        if after_seq != Some(watermark) && !regional_base_unchanged {
            // A consumer without the pre-dispatch screen cannot apply a delta based on that screen.
            // Even on timeout, do not advance its cursor without supplying the corresponding grid.
            let timed_out = receipt["timed_out"].clone();
            receipt = self.read_view(id, None, Duration::ZERO, view)?;
            receipt["resync"] = json!(after_seq.is_some());
            receipt["timed_out"] = timed_out;
        }
        if regional_base_unchanged && receipt["update"]["type"] == "delta" {
            receipt["update"]["base_seq"] = json!(after_seq);
        }
        receipt["dispatched"] = json!(true);
        receipt["watermark_seq"] = json!(watermark);
        receipt["effect"] = json!("unverified");
        Ok(receipt)
    }

    fn read_view(&self, id: &str, after_seq: Option<u64>, timeout: Duration, view: Option<&View>) -> Result<Value, String> {
        let Some(view) = view else { return self.read(id, after_seq, timeout); };
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(frame) = &state.latest {
                let rect = view.region.resolve(frame.screen.rows, frame.screen.cols, view.zones)?;
                if after_seq.is_some_and(|after| after > frame.seq) {
                    return Err(format!("after_seq exceeds the current sequence {}",frame.seq));
                }
                let changed = after_seq.is_none_or(|after| state.resized_at > after ||
                    (rect[0]..=rect[2]).any(|row| (rect[1]..=rect[3]).any(|col| state.changed_at[row*frame.screen.cols+col] > after)));
                if changed {
                    let previous = after_seq.and_then(|after| state.previous.as_ref().filter(|(_,seq)| *seq == after))
                        .filter(|(screen,_)| screen.cols == frame.screen.cols && screen.rows == frame.screen.rows);
                    let resync = after_seq.is_some() && previous.is_none();
                    let update = crate::vision_stream::encode_region(&frame.screen, previous.map(|(screen,seq)|(screen,*seq)), &frame.update, rect)?;
                    if let Some(update) = update {
                        return Ok(json!({"session_id":id,"seq":frame.seq,"region":rect,
                            "baseline": update["type"] == "keyframe", "resync":resync,"update":update,
                            "ended":state.ended,"error":state.error,"timed_out":false}));
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let cancelled = self.cancelled.load(Ordering::Acquire);
            if state.ended || cancelled || remaining.is_zero() {
                let rect = state.latest.as_ref().map(|frame| view.region.resolve(frame.screen.rows,frame.screen.cols,view.zones)).transpose()?;
                return Ok(json!({"session_id":id,"seq":state.latest.as_ref().map(|frame|frame.seq),"region":rect,
                    "baseline":false,"resync":false,"update":null,"ended":state.ended,"error":state.error,
                    "cancelled":cancelled,"timed_out":!state.ended && !cancelled}));
            }
            // Always sleep on the producer condition after an irrelevant update; no cursor spin.
            let (next,_) = self.changed.wait_timeout(state,remaining).unwrap();
            state = next;
        }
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
            if state.ended || self.cancelled.load(Ordering::Acquire) || remaining.is_zero() {
                return Ok(json!({
                    "session_id": id, "seq": state.latest.as_ref().map(|frame| frame.seq),
                    "baseline": false, "resync": false, "update": null,
                    "ended": state.ended, "error": state.error, "cancelled": self.cancelled.load(Ordering::Acquire),
                    "timed_out": !state.ended && !self.cancelled.load(Ordering::Acquire),
                }));
            }
            let (next, _) = self.changed.wait_timeout(state, remaining).unwrap();
            state = next;
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.changed.notify_all();
        let _ = self.stop_guard();
        let mut input = self.input.lock().unwrap();
        if let Some(handle) = input.take() {
            handle.disable();
        }
    }

    fn stop(&self) {
        self.cancel();
        let _foreground = self.foreground.lock().unwrap();
        let _ = self.stop_guard();
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
        self.finish(Ok(()));
    }
}

impl crate::act_at::Target for Session {
    fn observe(&self) -> Result<Value, String> { self.observation() }
    fn key(&self, key: &str) -> Result<Value, String> { self.dispatch_key(key) }
    fn cancelled(&self) -> bool { self.cancelled.load(Ordering::Acquire) }
    fn wait_change(&self, after_revision: u64, timeout: Duration) {
        let state = self.state.lock().unwrap();
        if state.source_revision == after_revision
            && !state.ended
            && !self.cancelled.load(Ordering::Acquire)
            && !timeout.is_zero()
        {
            let _ = self.changed.wait_timeout(state, timeout);
        }
    }
}

fn validate_input(key: Option<&str>, text: Option<&str>, click: Option<(usize, usize)>, timeout_ms: u64) -> Result<(), String> {
    if usize::from(key.is_some()) + usize::from(text.is_some()) + usize::from(click.is_some()) != 1 {
        return Err("supply exactly one of key, text, or click".into());
    }
    if key.is_some_and(|key| key.trim().is_empty() || key.len() > 128 || key.chars().any(char::is_control)) {
        return Err("key must be a nonempty key name of at most 128 bytes, without control characters".into());
    }
    if text.is_some_and(|text| text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control)) {
        return Err("text must contain 1..4096 bytes without control characters; use key for Enter, Tab, or Escape".into());
    }
    if timeout_ms > 10_000 {
        return Err("timeout_ms must be between 0 and 10000".into());
    }
    Ok(())
}

#[derive(Default)]
pub struct Sessions {
    next_id: AtomicU64,
    closed: AtomicBool,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    // Serialize startup through its first baseline, including native-name publication.
    // This prevents racing attach requests from creating a second controller.
    creation: Mutex<()>,
}

impl Sessions {
    pub fn list(&self) -> Value {
        let sessions = self.sessions.lock().unwrap();
        let mut entries: Vec<Value> = sessions.iter().map(|(id, session)| {
            let state = session.state.lock().unwrap();
            let screen = state.source.as_ref().map(|source| &source.screen)
                .or_else(|| state.latest.as_ref().map(|frame| &frame.screen));
            json!({"session_id":id, "argv":*session.argv.lock().unwrap(),
                "source":"tui-test", "ownership":if session.external_name.is_some() {"attached"} else {"owned"},
                "owned":session.external_name.is_none(), "external_name":session.external_name,
                "native_name":*session.native_name.lock().unwrap(),
                "cols":screen.map(|screen|screen.cols), "rows":screen.map(|screen|screen.rows),
                "seq":state.latest.as_ref().map(|frame|frame.seq), "ended":state.ended})
        }).collect();
        entries.sort_by(|a,b| a["session_id"].as_str().cmp(&b["session_id"].as_str()));
        json!({"sessions":entries})
    }

    pub fn start(&self, argv: Vec<String>, cols: u16, rows: u16, view: Option<View>) -> Result<Value, String> {
        crate::stream::validate(&argv, cols, rows)?;
        if let Some(view) = &view { view.region.resolve(rows as usize, cols as usize, view.zones)?; }
        let _creation = self.creation.lock().unwrap();
        let id = format!(
            "stream-{}-{}",
            std::process::id(),
            self.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let session = Arc::new(Session::new());
        *session.argv.lock().unwrap() = argv.clone();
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
                crate::stream::run_with_input(
                    &argv,
                    cols,
                    rows,
                    &producer.cancelled,
                    |handle| producer.enable_input(handle),
                    |screen, observation, source_ms| producer.source(screen, observation, source_ms),
                    |update, snapshot, screen| {
                        let baseline = snapshot().ok_or("stream has no current baseline")?;
                        producer.publish(update, baseline, screen)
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
        match session.read_view(&id, None, INITIAL_WAIT, view.as_ref()) {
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

    /// Bind one controller to an explicitly named existing terminal. The binding
    /// owns its reader and input handle, never the external program or session.
    pub fn attach(&self, name: String, view: Option<View>) -> Result<Value, String> {
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(
                "native session name must contain 1..256 bytes without control characters".into(),
            );
        }
        let _creation = self.creation.lock().unwrap();
        let mut sessions = self.sessions.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err("MCP stream owner is shutting down".into());
        }
        // Never create competing controllers for one active native session.
        // Ended bindings remain inspectable/stoppable, but cannot hide a restart.
        let existing = sessions
            .iter()
            .find(|(_, session)| {
                let matches = session.external_name.as_deref() == Some(name.as_str())
                    || session.native_name.lock().unwrap().as_deref() == Some(name.as_str());
                matches && !session.cancelled.load(Ordering::Acquire) && !session.state.lock().unwrap().ended
            })
            .map(|(id, session)| (id.clone(), session.clone()));
        if let Some((id, session)) = existing {
            drop(sessions);
            if session.external_name.is_none() {
                return Err(format!("native session {name:?} is already owned by {id}; use that session_id instead of attaching (stopping its owned handle terminates the program)"));
            }
            let mut value = session.read_view(&id, None, INITIAL_WAIT, view.as_ref())?;
            value["reused"] = json!(true);
            value["source"] = json!(if name.starts_with("zellij:") { "zellij" } else { "tui-test" });
            value["native_name"] = json!(name);
            value["ownership"] = json!("attached");
            value["owned"] = json!(false);
            return Ok(value);
        }
        if sessions.len() >= MAX_SESSIONS {
            return Err(format!(
                "at most {MAX_SESSIONS} streams may be open; stop an existing stream first"
            ));
        }
        let id = format!(
            "attached-{}-{}",
            std::process::id(),
            self.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let session = Arc::new(Session {
            external_name: Some(name.clone()),
            native_name: Mutex::new(Some(name.clone())),
            ..Session::new()
        });
        let producer = session.clone();
        let native = name.clone();
        let worker = std::thread::Builder::new()
            .name(id.clone())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::stream::attach_with_input(
                        &native,
                        &producer.cancelled,
                        |handle| producer.enable_input(handle),
                        |screen, observation, source_ms| {
                            producer.source(screen, observation, source_ms)
                        },
                        |update, snapshot, screen| {
                            let baseline =
                                snapshot().ok_or("attached stream has no current baseline")?;
                            producer.publish(update, baseline, screen)
                        },
                    )
                }))
                .unwrap_or_else(|_| Err("attached stream worker panicked".into()));
                producer.finish(result);
            })
            .map_err(|error| format!("cannot start attached stream worker: {error}"))?;
        *session.worker.lock().unwrap() = Some(worker);
        sessions.insert(id.clone(), session.clone());
        drop(sessions);
        match session.read_view(&id, None, INITIAL_WAIT, view.as_ref()) {
            Ok(mut initial) if !initial["update"].is_null() => {
                initial["reused"] = json!(false);
                initial["source"] = json!(if name.starts_with("zellij:") { "zellij" } else { "tui-test" });
                initial["native_name"] = json!(name);
                initial["ownership"] = json!("attached");
                initial["owned"] = json!(false);
                Ok(initial)
            }
            result => {
                self.sessions.lock().unwrap().remove(&id);
                session.stop();
                match result {
                    Err(error) => Err(error),
                    Ok(value) => Err(value["error"]
                        .as_str()
                        .unwrap_or(
                            "attachment did not produce an initial viewport within 10 seconds",
                        )
                        .into()),
                }
            }
        }
    }

    pub fn read(&self, id: &str, after_seq: Option<u64>, timeout_ms: u64, view: Option<View>) -> Result<Value, String> {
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
        session.read_view(id, after_seq, Duration::from_millis(timeout_ms), view.as_ref())
    }

    pub fn input(
        &self, id: &str, key: Option<&str>, text: Option<&str>, click: Option<(usize, usize)>,
        after_seq: Option<u64>, timeout_ms: u64, view: Option<View>,
    ) -> Result<Value, String> {
        validate_input(key, text, click, timeout_ms)?;
        let session = self.sessions.lock().unwrap().get(id).cloned().ok_or_else(|| format!("unknown stream {id}"))?;
        let _foreground = session.foreground.lock().unwrap();
        session.check_live()?;
        session.stop_guard()?;
        session.input(id, key, text, click, after_seq, timeout_ms, view.as_ref())
    }

    fn get(&self, id: &str) -> Result<Arc<Session>, String> {
        self.sessions.lock().unwrap().get(id).cloned().ok_or_else(|| format!("unknown stream {id}"))
    }

    pub fn grid(&self, id: &str, view: Option<&View>, include_idle_markers: bool) -> Result<Value, String> {
        let mut value = self.get(id)?.observation()?;
        if !include_idle_markers {
            strip_idle_markers(&mut value);
        }
        if let Some(view) = view {
            let rows = value["rows"].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
            let cols = value["cols"].as_u64().and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
            let region = view.region.resolve(rows, cols, view.zones)?;
            filter_grid_region(&mut value, region);
        }
        value["session_id"] = json!(id);
        Ok(value)
    }

    pub fn delta(&self, id: &str, min_delivery_ms: u64, keyframe: bool) -> Result<crate::delta::DeltaResult, String> {
        let session = self.get(id)?;
        session.check_live()?;
        // Source ingestion and delivery both hold state then delta, preserving frame order.
        let state = session.state.lock().unwrap();
        let source = state.source.as_ref().ok_or("stream has no source frame")?;
        let result = session.delta.lock().unwrap().observe(id, &source.screen, session.elapsed_ms(), min_delivery_ms, keyframe)?;
        Ok(result)
    }

    pub fn wait(&self, id: &str, contains: &str, timeout_ms: u64) -> Result<Value, String> {
        self.get(id)?.wait_text(id, contains, timeout_ms)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn act_at(&self, id: &str, row: usize, col: usize, key: Option<&str>, from: Option<[usize;2]>,
        step_row: Option<usize>, step_col: Option<usize>, timeout_ms: u64) -> Result<Value, String> {
        let session = self.get(id)?;
        let _foreground = session.foreground.lock().unwrap();
        session.check_live()?;
        session.stop_guard()?;
        let mut value = crate::act_at::act_at(session.as_ref(), row, col, key, from, step_row, step_col, timeout_ms)?;
        value["session_id"] = json!(id);
        Ok(value)
    }

    pub fn steer(&self, id: &str, target: Option<[usize;2]>, avoid: &[String], safe_hold: bool, hold_bounds: Option<[usize;4]>, timeout_ms: u64, max_stale_ms: u64) -> Result<Value, String> {
        let session = self.get(id)?;
        let _foreground = session.foreground.lock().unwrap();
        session.check_live()?;
        let hold = crate::guard::Options { avoid: avoid.to_vec(), ttl_ms:60000, max_actions:64, max_stale_ms, bounds:hold_bounds };
        if let Some([top,left,bottom,right]) = hold_bounds {
            if !safe_hold { return Err("hold_bounds requires safe_hold".into()); }
            crate::guard::validate(&hold)?;
            let state = session.state.lock().unwrap();
            let source = state.source.as_ref().ok_or("stream has no source frame")?;
            if bottom >= source.screen.rows || right >= source.screen.cols {
                return Err("hold_bounds exceeds the viewport".into());
            }
            if target.is_some_and(|[r,c]| !(top..=bottom).contains(&r) || !(left..=right).contains(&c)) {
                return Err("destination must be inside hold_bounds".into());
            }
        }
        session.stop_guard()?;
        let mut value = crate::steer::steer(session.as_ref(), target, avoid, safe_hold, timeout_ms, max_stale_ms, || {
            session.arm_guard(hold)
        })?;
        value["session_id"] = json!(id);
        Ok(value)
    }

    pub fn guard(&self, id: &str, options: crate::guard::Options, status: bool, stop: bool) -> Result<Value, String> {
        if status && stop { return Err("status and stop are mutually exclusive".into()); }
        let session = self.get(id)?;
        let mut value = if status {
            session.guard_receipt.lock().unwrap().clone()
        } else {
            let _foreground = session.foreground.lock().unwrap();
            session.check_live()?;
            if stop { session.stop_guard()? } else {
                crate::guard::validate(&options)?;
                session.arm_guard(options)?
            }
        };
        value["session_id"] = json!(id);
        Ok(value)
    }

    pub fn snapshot_screen(&self, id: &str) -> Result<(crate::screen::Screen, u64), String> {
        let session = self.sessions.lock().unwrap().get(id).cloned().ok_or_else(|| format!("unknown stream {id}"))?;
        let state = session.state.lock().unwrap();
        let frame = state.latest.as_ref().ok_or("stream has no visual baseline")?;
        Ok((frame.screen.clone(), frame.seq))
    }

    pub fn stop(&self, id: &str) -> Result<Value, String> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| format!("unknown stream {id}"))?;
        session.stop();
        Ok(
            json!({"session_id": id, "stopped": true, "detached":session.external_name.is_some(), "owned":session.external_name.is_none()}),
        )
    }

    pub fn shutdown(&self) {
        let sessions: Vec<_> = {
            let mut sessions = self.sessions.lock().unwrap();
            self.closed.store(true, Ordering::Release);
            sessions.drain().map(|(_, session)| session).collect()
        };
        // Cancel every producer before joining any, so shutdown time does not multiply with count.
        for session in &sessions {
            session.cancel();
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

fn nonzero_pair(v: &Value) -> bool {
    v.as_array().is_some_and(|a| {
        a.first().and_then(Value::as_i64).unwrap_or(0) != 0
            || a.get(1).and_then(Value::as_i64).unwrap_or(0) != 0
    })
}

fn strip_idle_markers(value: &mut Value) {
    if let Some(markers) = value["markers"].as_array_mut() {
        markers.retain(|m| {
            nonzero_pair(&m["delta"])
                || nonzero_pair(&m["velocity"])
                || m["state"] == "occluded"
                || !m["appearance_change"].is_null()
        });
    }
}

fn rect_intersects(a: [usize; 4], r: [usize; 4]) -> bool {
    !(a[2] < r[0] || a[0] > r[2] || a[3] < r[1] || a[1] > r[3])
}

fn value_rect(v: &Value) -> Option<[usize; 4]> {
    let a = v.as_array()?;
    Some([
        usize::try_from(a.first()?.as_u64()?).ok()?,
        usize::try_from(a.get(1)?.as_u64()?).ok()?,
        usize::try_from(a.get(2)?.as_u64()?).ok()?,
        usize::try_from(a.get(3)?.as_u64()?).ok()?,
    ])
}

fn value_pos(v: &Value) -> Option<(usize, usize)> {
    let a = v.as_array()?;
    Some((
        usize::try_from(a.first()?.as_u64()?).ok()?,
        usize::try_from(a.get(1)?.as_u64()?).ok()?,
    ))
}

fn item_in_region(item: &Value, region: [usize; 4]) -> bool {
    if let Some((row, col)) = value_pos(&item["pos"]) {
        return crate::region::contains(region, row, col);
    }
    if let Some(rect) = value_rect(&item["rect"]) {
        return rect_intersects(rect, region);
    }
    false
}

fn filter_grid_region(value: &mut Value, region: [usize; 4]) {
    if let Some(boxes) = value["boxes"].as_array_mut() {
        boxes.retain(|b| value_rect(&b["rect"]).is_some_and(|rect| rect_intersects(rect, region)));
    }
    if let Some(chips) = value["chips"].as_array_mut() {
        chips.retain(|c| item_in_region(c, region));
    }
    if let Some(markers) = value["markers"].as_array_mut() {
        markers.retain(|m| item_in_region(m, region));
    }
    if let Some(occluded) = value["occluded"].as_array_mut() {
        occluded.retain(|o| {
            value_pos(&o["cell"]).is_some_and(|(row, col)| crate::region::contains(region, row, col))
        });
    }
    if let Some((row, col)) = value_pos(&value["cursor"]) {
        if !crate::region::contains(region, row, col) {
            value["cursor"] = Value::Null;
        }
    }
    value["region"] = json!(region);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_rejects_owned_native_and_reports_ownership_without_an_extra_controller() {
        let sessions=Sessions::default();
        let session=Arc::new(Session::new());
        *session.native_name.lock().unwrap()=Some("native-owned".into());
        publish(&session,1);
        sessions.sessions.lock().unwrap().insert("stream-existing".into(),session);
        let error=sessions.attach("native-owned".into(),None).unwrap_err();
        assert!(error.contains("stream-existing"));
        let list=sessions.list();
        assert_eq!(list["sessions"].as_array().unwrap().len(),1);
        assert_eq!(list["sessions"][0]["native_name"],"native-owned");
        assert_eq!(list["sessions"][0]["ownership"],"owned");
        assert_eq!(list["sessions"][0]["owned"],true);
    }

    #[test]
    fn concurrent_attach_requests_reuse_one_active_binding() {
        let sessions=Arc::new(Sessions::default());
        let session=Arc::new(Session { external_name:Some("external".into()),native_name:Mutex::new(Some("external".into())),..Session::new() });
        publish(&session,1);
        sessions.sessions.lock().unwrap().insert("attached-existing".into(),session);
        let threads:Vec<_>=(0..4).map(|_| {
            let sessions=sessions.clone();
            std::thread::spawn(move ||sessions.attach("external".into(),None).unwrap())
        }).collect();
        for thread in threads {
            let value=thread.join().unwrap();
            assert_eq!(value["session_id"],"attached-existing");
            assert_eq!(value["reused"],true);
            assert_eq!(value["owned"],false);
        }
        assert_eq!(sessions.list()["sessions"].as_array().unwrap().len(),1);
        assert_eq!(sessions.stop("attached-existing").unwrap()["detached"],true);
    }

    #[test]
    #[ignore = "requires installed tui-test; owns external fixture and closes it separately"]
    fn live_attach_is_idempotent_restarts_and_detaches_without_closing_native_session() {
        use std::{path::PathBuf,process::Command,time::{SystemTime,UNIX_EPOCH}};
        struct Native { binary:PathBuf,name:String }
        impl Native {
            fn command(&self,args:&[&str])->Value {
                let result=Command::new(&self.binary).args(["--session",&self.name,"--json"]).args(args).output().unwrap();
                assert!(result.status.success(),"{}{}",String::from_utf8_lossy(&result.stdout),String::from_utf8_lossy(&result.stderr));
                let value:Value=serde_json::from_slice(&result.stdout).unwrap();
                assert_ne!(value["ok"],false);
                value.get("data").cloned().unwrap_or(value)
            }
        }
        impl Drop for Native {
            fn drop(&mut self) { let _=Command::new(&self.binary).args(["--session",&self.name,"close"]).output(); }
        }
        let binary=std::env::var_os("TUI_TEST_BIN").map(PathBuf::from).or_else(||std::env::var_os("HOME").map(|home|PathBuf::from(home).join(".local/bin/tui-test")).filter(|path|path.is_file())).unwrap_or_else(||"tui-test".into());
        let native=Native { binary,name:format!("tuisee-attach-test-{}-{}",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()) };
        native.command(&["run","--cols","30","--rows","5","--","bash","-c","printf 'READY\\n'; cat"]);
        let sessions=Arc::new(Sessions::default());
        let threads:Vec<_>=(0..2).map(|_| {
            let sessions=sessions.clone();let name=native.name.clone();
            std::thread::spawn(move ||sessions.attach(name,None).unwrap())
        }).collect();
        let values:Vec<_>=threads.into_iter().map(|thread|thread.join().unwrap()).collect();
        let id=values[0]["session_id"].as_str().unwrap().to_owned();
        assert_eq!(values[1]["session_id"],id);
        assert_ne!(values[0]["reused"],values[1]["reused"]);
        sessions.input(&id,None,Some("HELLO"),None,None,1000,None).unwrap();
        assert_eq!(sessions.wait(&id,"HELLO",1000).unwrap()["matched"],true);
        sessions.input(&id,Some("Enter"),None,None,None,0,None).unwrap();
        native.command(&["key","press","Ctrl+D"]);
        let deadline=Instant::now()+Duration::from_secs(3);
        while !sessions.sessions.lock().unwrap()[&id].state.lock().unwrap().ended {
            assert!(Instant::now()<deadline,"external exit was not observed");
            std::thread::sleep(Duration::from_millis(20));
        }
        native.command(&["restart","--graceful-timeout","0"]);
        let next=sessions.attach(native.name.clone(),None).unwrap();
        let next_id=next["session_id"].as_str().unwrap();
        assert_ne!(next_id,id);
        assert_eq!(sessions.stop(&id).unwrap()["detached"],true);
        assert!(native.command(&["state"])["exited"].is_null());
        assert_eq!(sessions.stop(next_id).unwrap()["detached"],true);
        assert!(native.command(&["state"])["exited"].is_null());
        sessions.attach(native.name.clone(),None).unwrap();
        sessions.shutdown();
        assert!(native.command(&["state"])["exited"].is_null());
    }

    fn publish(session: &Session, seq: u64) {
        session
            .publish(
                json!({"seq": seq, "type": "delta", "changed": seq}),
                json!({"type": "keyframe", "cells": [seq]}),
                &crate::screen::Screen::from_ansi_rows(&seq.to_string(), 10, 1),
            )
            .unwrap();
    }

    #[test]
    fn regional_reads_skip_outside_updates_resync_and_preserve_same_grid_motion() {
        let session = Session::new();
        let view = View { region:crate::region::Region::Rect([0,0,0,5]), zones:(3,4) };
        let mut screen = crate::screen::Screen::from_ansi_rows("hello       outside",24,2);
        screen.cursor = None;
        let event = |seq| json!({"seq":seq,"type":"delta","t_ms":seq*200});
        session.publish(event(1),json!({}),&screen).unwrap();
        let first = session.read_view("test",None,Duration::ZERO,Some(&view)).unwrap();
        assert_eq!(first["update"]["type"],"keyframe");
        assert_eq!(first["region"],json!([0,0,0,5]));
        assert!(!first.to_string().contains("outside"));
        screen.cells[24].ch = "X".into();
        session.publish(event(2),json!({}),&screen).unwrap();
        let began = Instant::now();
        let quiet = session.read_view("test",Some(1),Duration::from_millis(25),Some(&view)).unwrap();
        assert!(began.elapsed() >= Duration::from_millis(20));
        assert_eq!(quiet["seq"],2);
        assert_eq!(quiet["timed_out"],true);
        assert!(quiet["update"].is_null());
        let input = session.input_receipt("test",2,Some(1),0,Some(&view),true).unwrap();
        assert!(input["update"].is_null());
        assert_eq!(input["dispatched"],true);
        screen.cells[0].ch = "H".into();
        session.publish(event(3),json!({}),&screen).unwrap();
        let changed = session.read_view("test",Some(2),Duration::ZERO,Some(&view)).unwrap();
        assert!(!changed["update"].is_null());
        for run in changed["update"]["runs"].as_array().unwrap() {
            assert_eq!(run["row"],0);
            assert!(run["col"].as_u64().unwrap() <= 5);
        }
        let stale = session.read_view("test",Some(1),Duration::ZERO,Some(&view)).unwrap();
        assert_eq!(stale["resync"],true);
        assert_eq!(stale["update"]["type"],"keyframe");
        let mut bounce = event(4);
        bounce["motion"] = json!({"velocity_changes":[{"marker_id":"m1","from_pos":[0,2],"at_pos":[0,3],"reversal":true}],"velocity":[],"occluded":[]});
        session.publish(bounce,json!({}),&screen).unwrap();
        let motion = session.read_view("test",Some(3),Duration::ZERO,Some(&view)).unwrap();
        assert!(!motion["update"].is_null());
        assert_eq!(motion["update"]["motion"]["direction_reversals"],1);
        assert!(session.read_view("test",Some(5),Duration::ZERO,Some(&view)).is_err());
        let switched = View { region:crate::region::Region::Rect([1,0,1,2]), zones:(3,4) };
        assert_eq!(session.read_view("test",None,Duration::ZERO,Some(&switched)).unwrap()["update"]["type"],"keyframe");
    }

    #[test]
    fn full_text_wait_latches_transient_source_frames() {
        let session = Arc::new(Session::new());
        let waiter = session.clone();
        let thread = std::thread::spawn(move || waiter.wait_text("test", "transient", 1000).unwrap());
        let deadline = Instant::now() + Duration::from_secs(1);
        while session.state.lock().unwrap().waiters.is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        session.source(&crate::screen::Screen::from_ansi_rows("transient",20,1), &json!({}), 1).unwrap();
        session.source(&crate::screen::Screen::from_ansi_rows("gone",20,1), &json!({}), 2).unwrap();
        let result = thread.join().unwrap();
        assert_eq!(result["matched"],true);
        assert_eq!(result["source_revision"],1);
        assert!(session.state.lock().unwrap().waiters.is_empty());
        assert_eq!(session.wait_text("test","transient",0).unwrap()["timed_out"],true);
    }

    #[test]
    fn observations_age_motion_and_discovery_tracks_owned_handles() {
        let sessions = Sessions::default();
        let session = Arc::new(Session::new());
        publish(&session,1);
        session.source(&crate::screen::Screen::from_ansi_rows("x",10,1),
            &json!({"chips":[{"velocity_age_ms":10}],"markers":[{"velocity_age_ms":20}]}),30).unwrap();
        session.state.lock().unwrap().source.as_mut().unwrap().received = Instant::now()-Duration::from_millis(100);
        sessions.sessions.lock().unwrap().insert("test".into(), session);
        let observation = sessions.grid("test", None, false).unwrap();
        assert!(observation["chips"][0]["velocity_age_ms"].as_u64().unwrap() >= 110);
        assert!(observation["source_age_ms"].as_u64().unwrap() >= 100);
        assert_eq!(observation["source_revision"],1);
        let list = sessions.list();
        assert_eq!(list["sessions"][0]["session_id"],"test");
        assert_eq!(list["sessions"][0]["cols"],10);
        sessions.stop("test").unwrap();
        assert_eq!(sessions.list()["sessions"],json!([]));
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

    #[test]
    fn input_validation_requires_one_bounded_explicit_action() {
        assert!(validate_input(None, None, None, 500).is_err());
        assert!(validate_input(Some("Right"), Some("x"), None, 500).is_err());
        assert!(validate_input(Some("Right"), None, Some((0, 0)), 500).is_err());
        assert!(validate_input(None, Some("x"), Some((0, 0)), 500).is_err());
        for key in ["", " ", "\n", "\x1b"] {
            assert!(validate_input(Some(key), None, None, 500).is_err());
        }
        for text in ["", "line\n", "\0", "\x1b[31m"] {
            assert!(validate_input(None, Some(text), None, 500).is_err());
        }
        assert!(validate_input(None, Some(&"x".repeat(4097)), None, 500).is_err());
        assert!(validate_input(Some("Right"), None, None, 10001).is_err());
        assert!(validate_input(Some("Ctrl+c"), None, None, 0).is_ok());
        assert!(validate_input(None, Some("literal words"), None, 500).is_ok());
        assert!(validate_input(None, None, Some((0, 0)), 10000).is_ok());
    }

    #[test]
    fn input_timeout_never_advances_an_unknown_or_stale_screen_without_its_baseline() {
        let session = Session::new();
        publish(&session, 3);
        let current = session.input_receipt("test", 3, Some(3), 0, None, false).unwrap();
        assert_eq!(current["dispatched"], true);
        assert_eq!(current["watermark_seq"], 3);
        assert_eq!(current["effect"], "unverified");
        assert_eq!(current["timed_out"], true);
        assert_eq!(current["seq"], 3);
        assert!(current["update"].is_null());
        for cursor in [None, Some(1)] {
            let receipt = session.input_receipt("test", 3, cursor, 0, None, false).unwrap();
            assert_eq!(receipt["dispatched"], true);
            assert_eq!(receipt["seq"], 3);
            assert_eq!(receipt["timed_out"], true);
            assert_eq!(receipt["baseline"], true);
            assert_eq!(receipt["resync"], cursor.is_some());
            assert_eq!(receipt["update"]["seq"], 3);
            assert_eq!(receipt["update"]["cells"], json!([3]));
        }
        publish(&session, 4);
        let next = session.input_receipt("test", 3, Some(3), 0, None, false).unwrap();
        assert_eq!(next["update"]["type"], "delta");
        assert_eq!(next["timed_out"], false);
        let stale = session.input_receipt("test", 3, Some(1), 0, None, false).unwrap();
        assert_eq!(stale["update"]["type"], "keyframe");
        assert_eq!(stale["resync"], true);
    }

    #[test]
    fn retained_screen_and_sequence_are_an_atomic_inspection_snapshot() {
        let sessions = Sessions::default();
        let session = Arc::new(Session::new());
        publish(&session, 7);
        sessions.sessions.lock().unwrap().insert("test".into(), session.clone());
        let (screen, seq) = sessions.snapshot_screen("test").unwrap();
        publish(&session, 8);
        assert_eq!(seq, 7);
        assert_eq!(screen.at(0, 0).ch, "7");
        assert_eq!(sessions.snapshot_screen("test").unwrap().1, 8);
        sessions.stop("test").unwrap();
        assert!(sessions.snapshot_screen("test").is_err());
        assert!(sessions.input("test", Some("Right"), None, None, None, 0, None).is_err());
        assert!(session.input("test", Some("Right"), None, None, None, 0, None).unwrap_err().contains("stopped"));
    }

    #[test]
    fn grid_region_filters_boxes_chips_markers_occluded_and_cursor() {
        let mut value = json!({
            "cols": 40,
            "rows": 12,
            "cursor": [9, 30],
            "boxes": [
                {"rect": [0, 0, 5, 10]},
                {"rect": [7, 20, 11, 39]}
            ],
            "chips": [
                {"pos": [3, 2], "rect": [3, 2, 3, 8]},
                {"pos": [8, 25], "rect": [8, 25, 8, 30]}
            ],
            "markers": [
                {"marker_id": "m1", "pos": [3, 2]},
                {"marker_id": "m2", "pos": [8, 25]}
            ],
            "occluded": [
                {"cell": [3, 2]},
                {"cell": [10, 35]}
            ]
        });
        filter_grid_region(&mut value, [1, 0, 5, 12]);
        assert_eq!(value["region"], json!([1, 0, 5, 12]));
        assert_eq!(value["cursor"], Value::Null);
        assert_eq!(value["boxes"].as_array().unwrap().len(), 1);
        assert_eq!(value["chips"].as_array().unwrap().len(), 1);
        assert_eq!(value["markers"].as_array().unwrap().len(), 1);
        assert_eq!(value["occluded"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn grid_omits_idle_markers_by_default() {
        let mut value = json!({
            "markers": [
                {"marker_id": "idle", "delta": [0, 0], "velocity": [0, 0], "state": "active", "appearance_change": null},
                {"marker_id": "moving", "delta": [0, 1], "velocity": [0, 1], "state": "active", "appearance_change": null},
                {"marker_id": "hidden", "delta": [0, 0], "velocity": [0, 0], "state": "occluded", "appearance_change": null}
            ]
        });
        strip_idle_markers(&mut value);
        let ids: Vec<_> = value["markers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["marker_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["moving", "hidden"]);
    }
}
