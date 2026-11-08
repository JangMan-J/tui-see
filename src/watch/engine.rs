//! The engine core (entrant spec section 5): calls the six slots in order, keeps per-cell history,
//! the pending set, transients, the rate floor, the cap, armed wakes, and renders deliveries.
//! Slots only answer their question; every rule the spec says "the harness checks" is checked here,
//! and a violation substitutes the null answer (section 7).

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::eye::{SubWindowTracker, VelocityChange};
use crate::screen::{Cell, Screen};
use crate::watch::entrant::{keyframe_budget, Entrant, Limits};
use crate::watch::null;
use crate::watch::presets::{self, AdaptiveState, LoopingState, RecurrenceState};

pub const CAP_NS: u64 = 5_000_000_000;
pub const MAX_TRANSIENTS: usize = 256;
pub const RECENT: usize = 32;
const MAX_ITEM_TEXT: usize = 2000;
const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// One render of the pane: the parsed screen plus the full section 4.1 JSON (every field available).
#[derive(Clone, Debug)]
pub struct Frame {
    pub seq: u64,
    pub t: u64,
    pub screen: Screen,
    pub json: Value,
}

impl Frame {
    /// The frame as one entrant requested it: unrequested optional fields are omitted.
    pub fn view(&self, inputs: &HashSet<String>) -> Value {
        let mut out = Map::new();
        for k in ["seq", "t", "cols", "rows", "cursor"] {
            out.insert(k.into(), self.json.get(k).cloned().unwrap_or(Value::Null));
        }
        if inputs.contains("cells") {
            for k in ["cells", "styles", "style_table"] {
                if let Some(v) = self.json.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
        }
        for k in ["raw", "objects", "pixels"] {
            if inputs.contains(k) {
                if let Some(v) = self.json.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
        }
        Value::Object(out)
    }
}

/// Cell state for comparisons: the grapheme (blank normalised to empty) and effective style.
pub fn sig(c: &Cell) -> Cell {
    Cell { ch: if c.ch == " " { String::new() } else { c.ch.clone() }, width: 1, fg: c.fg, bg: c.bg, bold: c.bold, dim: c.dim, underline: c.underline }
}

pub type Rect = [usize; 4];

fn rect_cells(r: &Rect) -> impl Iterator<Item = (usize, usize)> + '_ {
    (r[0]..=r[2]).flat_map(move |row| (r[1]..=r[3]).map(move |col| (row, col)))
}

fn parse_rect(v: &Value, screen: &Screen) -> Result<Rect, String> {
    let a = v.as_array().ok_or_else(|| format!("rect not an array: {v}"))?;
    if a.len() != 4 || !a.iter().all(Value::is_u64) {
        return Err(format!("rect not four integers: {v}"));
    }
    let r = [a[0].as_u64().unwrap() as usize, a[1].as_u64().unwrap() as usize, a[2].as_u64().unwrap() as usize, a[3].as_u64().unwrap() as usize];
    if !(r[0] <= r[2] && r[2] < screen.rows && r[1] <= r[3] && r[3] < screen.cols) {
        return Err(format!("rect out of bounds: {v}"));
    }
    Ok(r)
}

/// Merge a set of cells into row-wise rectangles of consecutive columns.
pub fn cells_to_rects(cells: &BTreeSet<(usize, usize)>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for &(r, c) in cells {
        match out.last_mut() {
            Some(last) if last[0] == r && last[3] + 1 == c => last[3] = c,
            _ => out.push([r, c, r, c]),
        }
    }
    out
}

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub text: String,
    pub rect: Option<Rect>,
    pub state: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Transient {
    pub rect: Rect,
    pub text: String,
    pub from_t: u64,
    pub to_t: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct PendingSummary {
    pub cells: usize,
    pub touched: usize,
    pub first_t: Option<u64>,
    pub last_t: Option<u64>,
    pub frames: usize,
    pub transients: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct Delivery {
    pub n: usize,
    pub t: u64,
    pub seq: u64,
    pub trigger: String,
    pub keyframe: bool,
    pub forced_keyframe: bool,
    pub settled: bool,
    pub reason: Option<String>,
    pub header: String,
    pub items: Vec<Item>,
    pub items_composed: usize,
    pub text: String,
    pub bytes: usize,
    pub image_bytes: u64,
    pub pending: PendingSummary,
    pub transients: Vec<Transient>,
    pub transients_dropped: usize,
    pub animations: Vec<Rect>,
    pub since_baseline_ns: u64,
    pub at_floor: bool,
    pub frames_folded: usize,
    pub subframe_motion: Value,
    pub velocity: Value,
    pub velocity_changes: Vec<VelocityChange>,
}

struct Hist {
    base: Cell,
    /// (state, time it started); the last entry is the current state.
    states: Vec<(Cell, u64)>,
}

pub struct Slots {
    pub detect: Entrant,
    pub separate: Entrant,
    pub decide: Entrant,
    pub refresh: Entrant,
    pub compose: Entrant,
    pub rank: Entrant,
}

impl Slots {
    /// Built-in native Rust slot presets requiring zero external subprocesses.
    pub fn preset() -> Slots {
        Slots {
            detect: Entrant::builtin("detect", "exact").unwrap(),
            separate: Entrant::builtin("separate", "looping").unwrap(),
            decide: Entrant::builtin("decide", "adaptive").unwrap(),
            refresh: Entrant::builtin("refresh", "cadence").unwrap(),
            compose: Entrant::builtin("compose", "objects").unwrap(),
            rank: Entrant::builtin("rank", "state-priority").unwrap(),
        }
    }
    pub fn all(&self) -> [&Entrant; 6] {
        [&self.detect, &self.separate, &self.decide, &self.refresh, &self.compose, &self.rank]
    }
    pub fn all_mut(&mut self) -> [&mut Entrant; 6] {
        [&mut self.detect, &mut self.separate, &mut self.decide, &mut self.refresh, &mut self.compose, &mut self.rank]
    }
    pub fn label(&self) -> String {
        self.all().iter().map(|e| format!("{}={}", e.slot, e.label())).collect::<Vec<_>>().join(" ")
    }
    pub fn violations(&self) -> usize {
        self.all().iter().map(|e| e.violations.len()).sum()
    }
}

pub struct Engine {
    pub slots: Slots,
    pub limits: Limits,
    pub pane: String,
    pub theme: Value,
    pub seed: u64,
    pub mode: String,
    pub focus: Option<String>,
    cols: usize,
    rows: usize,
    prev: Option<Frame>,
    cur: Option<Frame>,
    animations: Vec<Value>,
    anim_rects: BTreeSet<Rect>,
    // watch state
    baseline: Option<Frame>,
    baseline_t: u64,
    pub deliveries: Vec<Delivery>,
    pending: HashMap<(usize, usize), Hist>,
    first_t: Option<u64>,
    last_t: Option<u64>,
    frames_since: usize,
    recent_frames: VecDeque<u64>,
    recent_changes: VecDeque<u64>,
    pub wake_t: Option<u64>,
    last_delivery_anim: BTreeSet<Rect>,
    pub deferred: usize,
    force_keyframe: bool,
    last_keyframe_t: Option<u64>,
    deliveries_since_keyframe: usize,
    /// Harness-level violations (the cap), not attributed to one entrant.
    pub cap_violations: Vec<(u64, u64)>,
    pub last_seq: u64,
    recurrence_state: RecurrenceState,
    looping_state: LoopingState,
    adaptive_state: AdaptiveState,
    subwindow: Option<SubWindowTracker>,
}

impl Engine {
    pub fn new(slots: Slots, pane: &str, theme: Value, seed: u64, mode: &str, cols: usize, rows: usize) -> Engine {
        let recurrence_state = RecurrenceState::from_params(&slots.separate.params);
        let looping_state = LoopingState::from_params(&slots.separate.params);
        Engine {
            slots,
            limits: Limits::for_grid(cols, rows),
            pane: pane.to_string(),
            theme,
            seed,
            mode: mode.to_string(),
            focus: None,
            cols,
            rows,
            prev: None,
            cur: None,
            animations: Vec::new(),
            anim_rects: BTreeSet::new(),
            baseline: None,
            baseline_t: 0,
            deliveries: Vec::new(),
            pending: HashMap::new(),
            first_t: None,
            last_t: None,
            frames_since: 0,
            recent_frames: VecDeque::new(),
            recent_changes: VecDeque::new(),
            wake_t: None,
            last_delivery_anim: BTreeSet::new(),
            deferred: 0,
            force_keyframe: true,
            last_keyframe_t: None,
            deliveries_since_keyframe: 0,
            cap_violations: Vec::new(),
            last_seq: 0,
            recurrence_state,
            looping_state,
            adaptive_state: AdaptiveState::default(),
            subwindow: None,
        }
    }

    /// Start every entrant process and exchange `hello`/`ready`.
    pub fn start(&mut self, source: &str) -> Result<(), String> {
        let (seed, mode, pane, cols, rows, theme, limits) = (self.seed, self.mode.clone(), self.pane.clone(), self.cols, self.rows, self.theme.clone(), self.limits.clone());
        for e in self.slots.all_mut() {
            e.start(seed, &mode, source, &pane, cols, rows, &theme, &limits)?;
        }
        Ok(())
    }

    fn simple(e: &mut Entrant, msg: &Value, expect: &str, call_ms: u64) {
        if let Some(resp) = e.call(msg, call_ms) {
            if resp.get("type").and_then(Value::as_str) != Some(expect) {
                e.violation(format!("expected {expect}, got {}", resp["type"]), msg);
            }
        }
    }

    /// Section 3.4 `reset`, then (unless `closed`) the caller sends `prime`. Spec v4 section 5:
    /// pending and the armed wake are cleared, no delivery, and the next delivery is a forced keyframe.
    pub fn reset(&mut self, t: u64, reason: &str, cols: usize, rows: usize) {
        let msg = json!({"type": "reset", "t": t, "reason": reason, "cols": cols, "rows": rows});
        let call_ms = self.limits.call_ms;
        for e in self.slots.all_mut() {
            Self::simple(e, &msg, "ok", call_ms);
        }
        if cols != self.cols || rows != self.rows {
            self.cols = cols;
            self.rows = rows;
            self.limits.keyframe_budget_bytes = keyframe_budget(cols, rows);
        }
        self.pending.clear();
        self.first_t = None;
        self.last_t = None;
        self.frames_since = 0;
        self.wake_t = None;
        self.force_keyframe = true;
        self.animations.clear();
        self.anim_rects.clear();
        self.recurrence_state.reset();
        self.looping_state.reset();
        self.adaptive_state.reset();
        self.subwindow = None;
    }

    /// The reference frame after a reset. It becomes the watch's baseline.
    pub fn prime(&mut self, frame: Frame) {
        let call_ms = self.limits.call_ms;
        for e in self.slots.all_mut() {
            let msg = json!({"type": "prime", "frame": frame.view(&e.inputs)});
            Self::simple(e, &msg, "ok", call_ms);
        }
        self.recurrence_state.prime(&frame.screen);
        self.subwindow = Some(SubWindowTracker::new(frame.screen.clone(), frame.t / 1_000_000));
        self.last_seq = frame.seq;
        self.recent_frames.push_back(frame.t);
        if self.recent_frames.len() > RECENT {
            self.recent_frames.pop_front();
        }
        self.baseline_t = frame.t;
        self.baseline = Some(frame.clone());
        self.prev = Some(frame.clone());
        self.cur = Some(frame);
    }

    /// Fire armed wakes that fall strictly before `t` (a frame at `t` cancels a wake at `t`).
    pub fn run_wakes_before(&mut self, t: u64) {
        while let Some(wt) = self.wake_t {
            if wt >= t {
                break;
            }
            self.wake_t = None;
            self.cap_check(wt);
            self.decide(wt, "wake");
        }
    }

    /// Fire the armed wake if it is due at or before `t`.
    pub fn run_wake_due(&mut self, t: u64) -> bool {
        match self.wake_t {
            Some(wt) if wt <= t => {
                self.wake_t = None;
                self.cap_check(wt);
                self.decide(wt, "wake");
                true
            }
            _ => false,
        }
    }

    /// Time keeps passing after the last frame: fire wakes until the entrant stops arming them, bounded.
    pub fn finish(&mut self, t_end: u64, horizon_ns: u64) {
        let limit = t_end + horizon_ns;
        while let Some(wt) = self.wake_t {
            if wt > limit {
                break;
            }
            self.wake_t = None;
            self.cap_check(wt);
            self.decide(wt, "wake");
        }
        for e in self.slots.all_mut() {
            e.stop();
        }
    }

    /// Section 5: detect, separate, fold, cap, decide.
    pub fn frame(&mut self, frame: Frame) {
        self.run_wakes_before(frame.t);
        self.wake_t = None; // a frame cancels the armed wake
        let t = frame.t;
        self.last_seq = frame.seq;
        self.recent_frames.push_back(t);
        if self.recent_frames.len() > RECENT {
            self.recent_frames.pop_front();
        }
        self.frames_since += 1;
        match &mut self.subwindow {
            Some(sw) => { sw.step(&frame.screen, t / 1_000_000); }
            None => { self.subwindow = Some(SubWindowTracker::new(frame.screen.clone(), t / 1_000_000)); }
        }
        let changes = self.detect(&frame);
        let (significant, anims) = self.separate(&frame, &changes);
        self.animations = anims;
        self.anim_rects = self.animations.iter().filter_map(|a| a.get("rect")).filter_map(|r| parse_rect(r, &frame.screen).ok()).collect();
        // Fold significant cells into the pending set.
        let mut changed = false;
        let base_screen = self.baseline.as_ref().map(|b| b.screen.clone());
        for (r, c) in significant {
            let cur = sig(frame.screen.at(r, c));
            let base = base_screen.as_ref().and_then(|b| if r < b.rows && c < b.cols { Some(sig(b.at(r, c))) } else { None }).unwrap_or_default();
            let last = self.pending.get(&(r, c)).map(|h| h.states.last().map(|(s, _)| s.clone()).unwrap_or_else(|| h.base.clone())).unwrap_or_else(|| base.clone());
            if cur != last {
                self.pending.entry((r, c)).or_insert_with(|| Hist { base, states: Vec::new() }).states.push((cur, t));
                changed = true;
            }
        }
        if changed {
            self.recent_changes.push_back(t);
            if self.recent_changes.len() > RECENT {
                self.recent_changes.pop_front();
            }
            self.first_t.get_or_insert(t);
            self.last_t = Some(t);
        }
        self.prev = self.cur.take();
        self.cur = Some(frame);
        self.cap_check(t);
        self.decide(t, "frame");
    }

    fn detect(&mut self, frame: &Frame) -> Vec<(Rect, String)> {
        // C-W1: dispatch the built-in before building any request or scanning for identity.
        if self.slots.detect.builtin.as_deref() == Some("exact") {
            return exact_detect(self.cur.as_ref().map(|p| &p.screen), &frame.screen);
        }
        let e = &mut self.slots.detect;
        let req = json!({"type": "detect", "frame": frame.view(&e.inputs)});
        let identical = self.cur.as_ref().is_some_and(|p| p.screen.rows == frame.screen.rows && p.screen.cols == frame.screen.cols && p.screen.cells.iter().zip(&frame.screen.cells).all(|(a, b)| sig(a) == sig(b)));
        let null = || if identical { Vec::new() } else { vec![([0, 0, frame.screen.rows - 1, frame.screen.cols - 1], "unknown".to_string())] };
        let Some(resp) = e.call(&req, self.limits.call_ms) else { return null() };
        if resp["type"] != "changes" || resp.get("seq").and_then(Value::as_u64) != Some(frame.seq) {
            e.violation("bad type or seq mismatch", &req);
            return null();
        }
        let Some(list) = resp.get("changes").and_then(Value::as_array) else {
            e.violation("changes is not a list", &req);
            return null();
        };
        let mut out = Vec::new();
        for ch in list {
            let rect = match ch.get("rect").map(|r| parse_rect(r, &frame.screen)) {
                Some(Ok(r)) => r,
                _ => {
                    e.violation("malformed change rect", &req);
                    return null();
                }
            };
            let kind = ch.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
            if !["glyph", "style", "both", "unknown"].contains(&kind.as_str()) {
                e.violation("unknown change kind", &req);
                return null();
            }
            out.push((rect, kind));
        }
        if identical && !out.is_empty() {
            e.violation("identical frame reported as changed", &req);
            return Vec::new();
        }
        out
    }

    /// Returns the significant cells and the animations list (validated), per section 6.2.
    fn separate(&mut self, frame: &Frame, changes: &[(Rect, String)]) -> (BTreeSet<(usize, usize)>, Vec<Value>) {
        let changed: BTreeSet<(usize, usize)> = changes.iter().flat_map(|(r, _)| rect_cells(r)).collect();
        let e = &mut self.slots.separate;
        if e.builtin.as_deref() == Some("recurrence") {
            return self.recurrence_state.separate(frame.t, &frame.screen, &changed);
        }
        if e.builtin.as_deref() == Some("looping") {
            return self.looping_state.separate(frame.t, &frame.screen, &changed);
        }
        let change_json: Vec<Value> = changes.iter().map(|(r, k)| json!({"rect": r, "kind": k, "mag": null})).collect();
        let req = json!({"type": "separate", "frame": frame.view(&e.inputs), "changes": change_json});
        let null = |c: &BTreeSet<(usize, usize)>| (c.clone(), Vec::new());
        let Some(resp) = e.call(&req, self.limits.call_ms) else { return null(&changed) };
        if resp["type"] != "separated" || resp.get("seq").and_then(Value::as_u64) != Some(frame.seq) {
            e.violation("bad type or seq mismatch", &req);
            return null(&changed);
        }
        let parse_list = |v: Option<&Value>, key: Option<&str>| -> Result<BTreeSet<(usize, usize)>, String> {
            let mut out = BTreeSet::new();
            for item in v.and_then(Value::as_array).ok_or("missing list")? {
                let r = match key {
                    Some(k) => item.get(k).ok_or("missing rect")?,
                    None => item,
                };
                out.extend(rect_cells(&parse_rect(r, &frame.screen)?));
                if let Some(label) = item.get("label") {
                    if label.as_str().is_none_or(|s| s.chars().count() > 40) {
                        return Err("label over 40 characters".into());
                    }
                }
            }
            Ok(out)
        };
        let sig_cells = match parse_list(resp.get("significant"), None) {
            Ok(s) => s,
            Err(err) => {
                e.violation(format!("malformed separated: {err}"), &req);
                return null(&changed);
            }
        };
        let sup = match parse_list(resp.get("suppressed"), Some("rect")) {
            Ok(s) => s,
            Err(err) => {
                e.violation(format!("malformed separated: {err}"), &req);
                return null(&changed);
            }
        };
        let mut anims = Vec::new();
        for a in resp.get("animations").and_then(Value::as_array).cloned().unwrap_or_default() {
            if a.get("rect").map(|r| parse_rect(r, &frame.screen)).is_none_or(|r| r.is_err()) {
                e.violation("malformed animation rect", &req);
                return null(&changed);
            }
            anims.push(json!({"rect": a["rect"], "rate_hz": a.get("rate_hz").cloned().unwrap_or(Value::Null), "since_t": a.get("since_t").cloned().unwrap_or(Value::Null)}));
        }
        if sig_cells.intersection(&sup).next().is_some() {
            e.violation("cell in both significant and suppressed", &req);
            return null(&changed);
        }
        let union: BTreeSet<_> = sig_cells.union(&sup).cloned().collect();
        if union != changed {
            let extra = union.difference(&changed).count();
            let miss = changed.difference(&union).count();
            e.violation(format!("classification does not partition input ({extra} outside, {miss} missing)"), &req);
            return null(&changed);
        }
        (sig_cells, anims)
    }

    /// Every state a cell showed since the baseline that is not its current state, merged across
    /// adjacent cells whose runs start and end together. Oldest first.
    fn transients(&self) -> Vec<Transient> {
        let mut runs: HashMap<(usize, u64, u64), Vec<(usize, String)>> = HashMap::new();
        for (&(r, c), h) in &self.pending {
            let Some((cur, _)) = h.states.last() else { continue };
            for i in 0..h.states.len() - 1 {
                let (s, start) = &h.states[i];
                if s != cur {
                    let end = h.states[i + 1].1;
                    runs.entry((r, *start, end)).or_default().push((c, if s.ch.is_empty() { " ".into() } else { s.ch.clone() }));
                }
            }
        }
        let mut out = Vec::new();
        for ((r, start, end), mut cols) in runs {
            cols.sort();
            let mut i = 0;
            while i < cols.len() {
                let mut j = i;
                let mut text = cols[i].1.clone();
                while j + 1 < cols.len() && cols[j + 1].0 == cols[j].0 + 1 {
                    j += 1;
                    text.push_str(&cols[j].1);
                }
                out.push(Transient { rect: [r, cols[i].0, r, cols[j].0], text, from_t: start, to_t: end });
                i = j + 1;
            }
        }
        out.sort_by_key(|t| (t.from_t, t.to_t, t.rect));
        out
    }

    fn pending_summary(&self) -> PendingSummary {
        PendingSummary {
            cells: self.pending.values().filter(|h| h.states.last().is_some_and(|(s, _)| *s != h.base)).count(),
            touched: self.pending.len(),
            first_t: self.first_t,
            last_t: self.last_t,
            frames: self.frames_since,
            transients: self.transients().len(),
        }
    }

    fn cap_check(&mut self, t: u64) {
        if let Some(first) = self.first_t {
            if t.saturating_sub(first) >= CAP_NS && self.pending_summary().cells > 0 {
                self.cap_violations.push((t, self.last_seq));
                self.deliver(t, Some("cap".into()), false, "cap");
            }
        }
    }

    fn decide(&mut self, t: u64, trigger: &str) {
        let pend = self.pending_summary();
        let animations_changed = self.anim_rects != self.last_delivery_anim;
        let allowed = pend.cells > 0 || pend.transients > 0 || animations_changed;
        let e = &mut self.slots.decide;
        let mut req = json!({
            "type": "decide", "t": t, "trigger": trigger, "seq": self.last_seq, "pending": pend,
            "baseline_t": self.baseline_t, "deliveries": self.deliveries.len(),
            "recent_frames_t": self.recent_frames, "recent_changes_t": self.recent_changes,
            "animations": self.animations, "animations_changed": animations_changed,
        });
        if !e.inputs.is_empty() {
            if let Some(cur) = &self.cur {
                req["frame"] = cur.view(&e.inputs);
            }
        }
        let resp = if e.builtin.as_deref() == Some("quiet") {
            presets::decide_quiet(&e.params, t, self.baseline_t, self.limits.min_delivery_ms, pend.cells, pend.transients, pend.first_t, pend.last_t, animations_changed)
        } else if e.builtin.as_deref() == Some("adaptive") {
            self.adaptive_state.decide(&e.params, &presets::AdaptiveInput {
                t,
                baseline_t: self.baseline_t,
                deliveries: self.deliveries.len(),
                min_delivery_ms: self.limits.min_delivery_ms,
                pending_cells: pend.cells,
                pending_transients: pend.transients,
                first_t: pend.first_t,
                last_t: pend.last_t,
                recent_frames: &self.recent_frames,
                animations: &self.animations,
                animations_changed,
            })
        } else {
            e.call(&req, self.limits.call_ms).unwrap_or_else(|| null::decide(allowed))
        };
        match resp["type"].as_str() {
            Some("hold") => {
                let wt = resp.get("wake_t").cloned().unwrap_or(Value::Null);
                if wt.is_null() {
                    self.wake_t = None;
                } else if let Some(w) = wt.as_u64().filter(|w| *w > t) {
                    self.wake_t = Some(w);
                } else {
                    e.violation("wake_t not in the future", &req);
                    self.wake_t = None;
                }
            }
            Some("deliver") => {
                let mut reason = resp.get("reason").cloned().unwrap_or(Value::Null);
                if !reason.is_null() && reason.as_str().is_none_or(|s| s.chars().count() > 80) {
                    e.violation("reason not a string of at most 80 characters", &req);
                    reason = Value::Null;
                }
                if !allowed {
                    e.violation("deliver with nothing pending and no animation change", &req);
                    self.wake_t = None;
                    return;
                }
                let floor = self.baseline_t + self.limits.min_delivery_ms * 1_000_000;
                if t < floor {
                    // Rate floor (section 5): not a violation; ask again when it passes.
                    self.deferred += 1;
                    self.wake_t = Some(floor);
                    return;
                }
                let settled = resp.get("settled").and_then(Value::as_bool).unwrap_or(false);
                self.deliver(t, reason.as_str().map(str::to_string), settled, trigger);
            }
            other => {
                e.violation(format!("unknown decide response type {other:?}"), &req);
            }
        }
    }

    fn significant_rects(&self) -> Vec<Rect> {
        let cells: BTreeSet<(usize, usize)> = self.pending.iter().filter(|(_, h)| h.states.last().is_some_and(|(s, _)| *s != h.base)).map(|(k, _)| *k).collect();
        cells_to_rects(&cells)
    }

    /// Section 5, "when decide answers deliver": refresh, compose, rank, render, new baseline.
    fn deliver(&mut self, t: u64, reason: Option<String>, settled: bool, trigger: &str) {
        let Some(cur) = self.cur.clone() else { return };
        let call_ms = self.limits.call_ms;
        let pend = self.pending_summary();
        let since_baseline = t.saturating_sub(self.baseline_t);
        let n = self.deliveries.len() + 1;
        let forced = self.force_keyframe;
        // 1. keyframe or diff
        let keyframe = if forced {
            true
        } else {
            let e = &mut self.slots.refresh;
            if e.builtin.as_deref() == Some("cadence") {
                presets::refresh_cadence(
                    &e.params,
                    self.last_keyframe_t.map_or(0, |k| t.saturating_sub(k)),
                    self.deliveries_since_keyframe,
                    pend.cells,
                    cur.screen.cols * cur.screen.rows,
                )
            } else {
                let req = json!({
                    "type": "refresh", "t": t,
                    "since_keyframe_ns": self.last_keyframe_t.map_or(0, |k| t.saturating_sub(k)),
                    "deliveries_since_keyframe": self.deliveries_since_keyframe,
                    "changed_cells": pend.cells, "settled": settled,
                    "total_cells": cur.screen.cols * cur.screen.rows,
                });
                match e.call(&req, call_ms) {
                    None => true,
                    Some(resp) => match (resp["type"].as_str(), resp.get("keyframe").and_then(Value::as_bool)) {
                        (Some("refresh"), Some(k)) => k,
                        _ => {
                            e.violation("malformed refresh", &req);
                            true
                        }
                    },
                }
            }
        };
        let budget = if keyframe { self.limits.keyframe_budget_bytes } else { self.limits.budget_bytes };
        // 2. compose
        let mut transients = self.transients();
        let dropped = transients.len().saturating_sub(MAX_TRANSIENTS);
        if dropped > 0 {
            transients.drain(0..dropped);
        }
        let significant = self.significant_rects();
        let (items, image_bytes) = {
            let e = &mut self.slots.compose;
            if e.builtin.as_deref() == Some("objects") {
                (
                    presets::compose_objects(
                        keyframe,
                        budget,
                        self.baseline.as_ref().map(|b| &b.screen),
                        &cur.screen,
                        &significant,
                        &transients,
                        &self.animations,
                    ),
                    0u64,
                )
            } else {
                let req = json!({
                    "type": "compose", "t": t, "keyframe": keyframe, "budget_bytes": budget,
                    "baseline": self.baseline.as_ref().map(|b| b.view(&e.inputs)),
                    "current": cur.view(&e.inputs),
                    "significant": significant, "transients": transients, "transients_dropped": dropped,
                    "animations": self.animations, "focus": self.focus,
                    "settled": settled, "since_baseline_ns": since_baseline, "frames_folded": pend.frames,
                });
                let null = || (null::compose(&cur.screen), 0u64);
                match e.call(&req, call_ms) {
                    None => null(),
                    Some(resp) => match validate_composed(&resp, &cur.screen, keyframe, e.scratch_dir()) {
                        Ok(v) => v,
                        Err(err) => {
                            e.violation(err, &req);
                            null()
                        }
                    },
                }
            }
        };
        let composed = items.len();
        // 3. rank
        let kind = if keyframe { "keyframe" } else { "diff" };
        let since = if n > 1 { format!("+{:.2} s since delivery {}", since_baseline as f64 / 1e9, n - 1) } else { format!("+{:.2} s since start", since_baseline as f64 / 1e9) };
        let settled_text = match (&reason, settled) {
            (Some(r), true) => format!("settled: {r}"),
            (Some(r), false) => format!("unsettled: {r}"),
            (None, true) => "settled".into(),
            (None, false) => "unsettled".into(),
        };
        let header = format!("{} · delivery {n} · {kind} · {since} · {} frames · {settled_text}", self.pane, pend.frames);
        let kept = {
            let e = &mut self.slots.rank;
            let mut req = json!({
                "type": "rank", "t": t, "keyframe": keyframe, "budget_bytes": budget, "header": header,
                "items": items, "focus": self.focus,
            });
            if !e.inputs.is_empty() {
                req["frame"] = cur.view(&e.inputs);
            }
            let mut keep = if e.builtin.as_deref() == Some("state-priority") {
                presets::rank_state_priority(&e.params, &items, keyframe, budget)
            } else {
                match e.call(&req, call_ms) {
                    None => null::rank(&items, budget),
                    Some(resp) => match validate_ranked(&resp, &items, keyframe) {
                        Ok(k) => k,
                        Err(err) => {
                            e.violation(err, &req);
                            null::rank(&items, budget)
                        }
                    },
                }
            };
            // Over budget: drop from the end and record a violation.
            let mut over = false;
            while text_bytes(&items, &keep) > budget as usize && !keep.is_empty() {
                keep.pop();
                over = true;
            }
            if over {
                e.violation("over budget", &req);
            }
            keep
        };
        let kept_items: Vec<Item> = kept.iter().map(|&i| items[i].clone()).collect();
        // 4. render
        let mut text = header.clone();
        for it in &kept_items {
            text.push('\n');
            text.push_str(&it.text);
        }
        let bytes = text.len();
        let anim_rects: Vec<Rect> = self.anim_rects.iter().cloned().collect();
        let (subframe_motion, velocity, velocity_changes) = match &mut self.subwindow {
            Some(sw) => {
                let summary = sw.summary();
                let vel = summary.get("velocity").cloned().unwrap_or(Value::Null);
                let vc = sw.velocity_changes.clone();
                sw.advance_baseline();
                (summary, vel, vc)
            }
            None => (Value::Null, Value::Null, Vec::new()),
        };
        self.deliveries.push(Delivery {
            n,
            t,
            seq: cur.seq,
            trigger: trigger.to_string(),
            keyframe,
            forced_keyframe: forced,
            settled,
            reason,
            header,
            items: kept_items,
            items_composed: composed,
            text,
            bytes,
            image_bytes,
            pending: pend.clone(),
            transients,
            transients_dropped: dropped,
            animations: anim_rects,
            since_baseline_ns: since_baseline,
            at_floor: since_baseline == self.limits.min_delivery_ms * 1_000_000,
            frames_folded: pend.frames,
            subframe_motion,
            velocity,
            velocity_changes,
        });
        // 5. new baseline
        self.baseline = Some(cur);
        self.baseline_t = t;
        self.pending.clear();
        self.first_t = None;
        self.last_t = None;
        self.frames_since = 0;
        self.last_delivery_anim = self.anim_rects.clone();
        self.wake_t = None;
        self.force_keyframe = false;
        if keyframe {
            self.last_keyframe_t = Some(t);
            self.deliveries_since_keyframe = 0;
        } else {
            self.deliveries_since_keyframe += 1;
        }
    }

    /// An agent's explicit request: the next delivery is a keyframe.
    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }
}

/// The `sig` grapheme without cloning: a blank `" "` normalises to empty.
#[inline]
fn nch(c: &Cell) -> &str {
    if c.ch == " " { "" } else { c.ch.as_str() }
}

#[inline]
fn style_of(c: &Cell) -> (crate::screen::Rgb, crate::screen::Rgb, bool, bool, bool) {
    (c.fg, c.bg, c.bold, c.dim, c.underline)
}

/// Normalized (`sig`) equality of row `r` in two screens of equal width, without allocating.
#[inline]
fn row_equal(p: &Screen, cur: &Screen, r: usize) -> bool {
    let w = cur.cols;
    let (pr, cr) = (&p.cells[r * w..(r + 1) * w], &cur.cells[r * w..(r + 1) * w]);
    // Bit-identical cells are normalized-equal; only a differing cell needs the normalized comparison.
    pr == cr || pr.iter().zip(cr).all(|(a, b)| a == b || (nch(a) == nch(b) && style_of(a) == style_of(b)))
}

/// Built-in `detect=exact`: per-cell comparison with the previous frame, merged into row rectangles of one kind.
/// C-W1: rows that are normalized-equal to the previous frame are skipped by a borrow-only comparison,
/// so an unchanged frame costs no allocation. Output is identical to the per-cell `sig` scan.
pub fn exact_detect(prev: Option<&Screen>, cur: &Screen) -> Vec<(Rect, String)> {
    let mut out: Vec<(Rect, String)> = Vec::new();
    for r in 0..cur.rows {
        if let Some(p) = prev
            && p.cols == cur.cols
            && r < p.rows
            && row_equal(p, cur, r)
        {
            continue;
        }
        for c in 0..cur.cols {
            let now = cur.at(r, c);
            let kind = match prev.filter(|p| r < p.rows && c < p.cols).map(|p| p.at(r, c)) {
                None => "unknown",
                Some(b) => {
                    let glyph = nch(b) != nch(now);
                    let style = style_of(b) != style_of(now);
                    match (glyph, style) {
                        (false, false) => continue,
                        (true, true) => "both",
                        (true, false) => "glyph",
                        (false, true) => "style",
                    }
                }
            };
            match out.last_mut() {
                Some((rect, k)) if rect[0] == r && rect[3] + 1 == c && k == kind => rect[3] = c,
                _ => out.push(([r, c, r, c], kind.to_string())),
            }
        }
    }
    out
}

fn text_bytes(items: &[Item], keep: &[usize]) -> usize {
    let total: usize = keep.iter().map(|&i| items[i].text.len()).sum();
    total + keep.len().saturating_sub(1)
}

fn validate_composed(resp: &Value, screen: &Screen, keyframe: bool, scratch: &std::path::Path) -> Result<(Vec<Item>, u64), String> {
    if resp["type"] != "composed" {
        return Err(format!("expected composed, got {}", resp["type"]));
    }
    let list = resp.get("items").and_then(Value::as_array).ok_or("items is not a list")?;
    let mut items = Vec::with_capacity(list.len());
    for it in list {
        let text = it.get("text").and_then(Value::as_str).ok_or("item text is not a string")?;
        if text.len() > MAX_ITEM_TEXT {
            return Err(format!("item text over {MAX_ITEM_TEXT} bytes"));
        }
        if text.chars().any(|c| c.is_control() && c != '\n') {
            return Err("item text has a control character".into());
        }
        let rect = match it.get("rect") {
            None | Some(Value::Null) => None,
            Some(r) => Some(parse_rect(r, screen)?),
        };
        let state = it.get("state").and_then(Value::as_str).ok_or("item state missing")?;
        if !["current", "gone", "transient", "motion", "other"].contains(&state) {
            return Err(format!("unknown item state {state:?}"));
        }
        items.push(Item { text: text.to_string(), rect, state: state.to_string() });
    }
    let image_bytes = match resp.get("image") {
        None | Some(Value::Null) => 0,
        Some(p) => {
            let path = std::path::Path::new(p.as_str().ok_or("image is not a path")?);
            let canon = path.canonicalize().map_err(|_| "image file does not exist")?;
            if !canon.starts_with(scratch.canonicalize().unwrap_or_else(|_| scratch.to_path_buf())) {
                return Err("image outside scratch_dir".into());
            }
            let len = std::fs::metadata(&canon).map(|m| m.len()).unwrap_or(0);
            if len > MAX_IMAGE_BYTES {
                return Err("image over 8 MiB".into());
            }
            len
        }
    };
    if keyframe {
        check_keyframe(screen, &items)?;
    }
    Ok((items, image_bytes))
}

fn is_exempt(ch: &str) -> bool {
    ch.chars().next().is_some_and(|c| ('\u{2500}'..='\u{259F}').contains(&c))
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Section 6.5 keyframe rules on `cells` sources.
pub fn check_keyframe(screen: &Screen, items: &[Item]) -> Result<(), String> {
    let current: Vec<(&Item, Rect)> = items.iter().filter(|i| i.state == "current").filter_map(|i| i.rect.map(|r| (i, r))).collect();
    let contains = |r: &Rect, row: usize, c0: usize, c1: usize| r[0] <= row && row <= r[2] && r[1] <= c0 && c1 <= r[3];
    for row in 0..screen.rows {
        let mut c = 0;
        while c < screen.cols {
            let ch = screen.at(row, c).ch.as_str();
            let blank = ch.is_empty() || ch == " " || screen.at(row, c).width == 0;
            if blank {
                c += 1;
                continue;
            }
            if !current.iter().any(|(_, r)| contains(r, row, c, c)) {
                return Err(format!("keyframe leaves cell r{row} c{c} {ch:?} outside every current item"));
            }
            if is_exempt(ch) {
                c += 1;
                continue;
            }
            // A run: maximal non-blank, non-exempt cells.
            let start = c;
            let mut run = String::new();
            while c < screen.cols {
                let cell = screen.at(row, c);
                if cell.ch.is_empty() || cell.ch == " " || cell.width == 0 || is_exempt(&cell.ch) {
                    break;
                }
                run.push_str(&cell.ch);
                c += 1;
            }
            let end = c - 1;
            let smallest = current.iter().filter(|(_, r)| contains(r, row, start, end)).min_by_key(|(_, r)| (r[2] - r[0] + 1) * (r[3] - r[1] + 1));
            match smallest {
                None => return Err(format!("keyframe run r{row} c{start}-{end} {run:?} is not inside one current item")),
                Some((item, _)) => {
                    if !collapse_ws(&item.text).contains(&collapse_ws(&run)) {
                        return Err(format!("keyframe run r{row} c{start}-{end} {run:?} is not in the text of its smallest current item"));
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_ranked(resp: &Value, items: &[Item], keyframe: bool) -> Result<Vec<usize>, String> {
    if resp["type"] != "ranked" {
        return Err(format!("expected ranked, got {}", resp["type"]));
    }
    let list = resp.get("keep").and_then(Value::as_array).ok_or("keep is not a list")?;
    let mut keep = Vec::with_capacity(list.len());
    let mut seen = HashSet::new();
    for v in list {
        let i = v.as_u64().ok_or("keep index is not an integer")? as usize;
        if i >= items.len() {
            return Err(format!("keep index {i} out of range"));
        }
        if !seen.insert(i) {
            return Err(format!("keep index {i} repeated"));
        }
        keep.push(i);
    }
    if keyframe {
        for (i, it) in items.iter().enumerate() {
            if it.state == "current" && !seen.contains(&i) {
                return Err(format!("keyframe dropped current item {i}"));
            }
        }
    }
    Ok(keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(rows: &[&str]) -> Screen {
        Screen::from_ansi_rows(&rows.join("\n"), 12, rows.len())
    }

    #[test]
    fn keyframe_checker_accepts_row_items_and_rejects_uncovered_or_missing_text() {
        let s = screen(&["Jobs  RUN", "┌──┐ ok", ""]);
        let rows = null::compose(&s);
        assert_eq!(rows.len(), 2);
        assert!(check_keyframe(&s, &rows).is_ok());
        // Box characters are exempt from the text test but must be covered.
        let title_only = vec![Item { text: "Jobs RUN".into(), rect: Some([0, 0, 0, 11]), state: "current".into() }, Item { text: "ok".into(), rect: Some([1, 0, 1, 11]), state: "current".into() }];
        assert!(check_keyframe(&s, &title_only).is_ok());
        let missing_text = vec![Item { text: "Jobs".into(), rect: Some([0, 0, 0, 11]), state: "current".into() }, Item { text: "ok".into(), rect: Some([1, 0, 1, 11]), state: "current".into() }];
        assert!(check_keyframe(&s, &missing_text).unwrap_err().contains("\"RUN\""));
        let uncovered = vec![rows[0].clone()];
        assert!(check_keyframe(&s, &uncovered).unwrap_err().contains("r1"));
    }

    #[test]
    fn null_rank_keeps_items_in_order_until_the_budget() {
        let items: Vec<Item> = ["aaaa", "bbbb", "cccc"].iter().map(|t| Item { text: (*t).into(), rect: None, state: "other".into() }).collect();
        assert_eq!(null::rank(&items, 9), vec![0, 1]); // 4 + 1 + 4 = 9 fits; the third needs 14
        assert_eq!(null::rank(&items, 3), Vec::<usize>::new());
    }

    #[test]
    fn cells_merge_into_row_rects() {
        let cells: BTreeSet<(usize, usize)> = [(1, 3), (1, 4), (1, 5), (1, 7), (2, 0)].into_iter().collect();
        assert_eq!(cells_to_rects(&cells), vec![[1, 3, 1, 5], [1, 7, 1, 7], [2, 0, 2, 0]]);
    }

    #[test]
    fn exact_detect_classifies_glyph_and_style_changes() {
        let a = screen(&["RUN", "x"]);
        let b = screen(&["RDY", "\x1b[33mx\x1b[0m"]);
        let changes = exact_detect(Some(&a), &b);
        assert_eq!(changes, vec![([0, 1, 0, 2], "glyph".to_string()), ([1, 0, 1, 0], "style".to_string())]);
        assert!(exact_detect(Some(&b), &b).is_empty());
    }
}
