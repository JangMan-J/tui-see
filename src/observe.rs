//! Observe: a compact, bounded NDJSON view of one pane's state (CONTRACT section 1).
//!
//! One process per triggered look. The Zellij subscribe stream feeds the watch engine with the named
//! combo "preset"; when the stream is silent for --poll-ms one dump-screen is fed to the same
//! engine instead, and list-panes / list-tabs supply pane facts and the cursor. Nothing here writes an
//! image, sends input or focuses anything.
//!
//! A summary carries `tail_line`/`lines` (content above the footer band) and, separately, `footer`: the
//! non-blank lines of the footer band itself (input-box rules, prompt, status rows), which hosts match
//! for per-harness idle/blocked markers. Footer lines never affect the state and never appear in
//! `tail_line`/`lines`.
//!
//! [Tracker] is the pure core (injected clock in milliseconds); [run] and [once] do the I/O.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::frames::{self, Subscriber};
use crate::screen::Screen;
use crate::watch::combo;
use crate::watch::engine::{Delivery, Engine, Frame};
use crate::zellij;

/// A summary line never exceeds this many bytes.
pub const MAX_LINE_BYTES: usize = 4096;
const MAX_TEXT_CHARS: usize = 200;
const MAX_CHANGES: usize = 8;
const MAX_ANIMATIONS: usize = 8;
/// Footer lines in a summary: at most this many non-blank rows of the footer band (the bottom-most,
/// where the status markers the host matches live), top to bottom.
const MAX_FOOTER_LINES: usize = 4;
/// Slow (poll-rate) animation filter: a cell that changed this often inside the window is an animation.
const SLOW_ANIM_CHANGES: usize = 3;
const SLOW_ANIM_WINDOW_MS: u64 = 10_000;

#[derive(Clone, Debug)]
pub struct Config {
    pub session: String,
    pub pane: String,
    pub poll_ms: u64,
    pub heartbeat_ms: u64,
    pub lines: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Stream,
    Poll,
}

#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub exited: bool,
    pub exit_status: Option<i64>,
    pub command: Option<String>,
    pub title: String,
    pub tab: String,
    pub tab_active: bool,
    pub rows: usize,
    pub cols: usize,
    pub is_plugin: bool,
    pub suppressed: bool,
    pub cursor: Option<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Moving,
    Animating,
    Still,
    Blind,
    Exited,
    Gone,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Moving => "moving",
            State::Animating => "animating",
            State::Still => "still",
            State::Blind => "blind",
            State::Exited => "exited",
            State::Gone => "gone",
        }
    }
}

#[derive(Clone, Debug)]
struct Change {
    row: usize,
    text: String,
    was: String,
}

// ---------------------------------------------------------------------------------------------
// Footer / content lines
// ---------------------------------------------------------------------------------------------

fn row_text(s: &Screen, r: usize) -> String {
    if s.cols == 0 {
        return String::new();
    }
    s.text(r, 0, s.cols - 1).trim_end().to_string()
}

fn clip(s: &str, max: usize) -> String {
    let t = s.trim_end();
    if t.chars().count() <= max { t.to_string() } else { t.chars().take(max).collect() }
}

const RULE_CHARS: &str = "─━═╌╍┄┅┈┉╭╮╰╯";

/// A horizontal rule or box border (possibly with a short title inside): at least 12 rule characters
/// making up most of the row's non-blank characters.
fn is_rule(row: &str) -> bool {
    let (mut rule, mut other) = (0usize, 0usize);
    for ch in row.chars().filter(|c| !c.is_whitespace()) {
        if RULE_CHARS.contains(ch) { rule += 1 } else { other += 1 }
    }
    rule >= 12 && rule * 10 >= (rule + other) * 6
}

/// First row of the footer: the bottom static band at and below the last input box / rule. None when
/// the screen has no such band (a dialog, a plain shell).
pub fn footer_start(rows: &[String]) -> Option<usize> {
    let n = rows.len();
    let near = n.saturating_sub(14);
    // Rule-bounded input box (Pi, Claude, Kimi): the last rule, and the rule that opens the box above it.
    if let Some(l) = (near..n).rev().find(|&r| is_rule(&rows[r])) {
        let upper = (l.saturating_sub(10)..l).rev().find(|&r| is_rule(&rows[r]));
        return Some(upper.unwrap_or(l));
    }
    // Codex: a prompt line with a few lines of status below it.
    // A selection list ("› 1. Yes" followed by more options) is a dialog, not a prompt: the row below
    // the prompt is blank.
    let is_prompt = |r: usize| {
        let t = rows[r].trim_start();
        t.starts_with('›') && rows.get(r + 1).is_none_or(|s| s.trim().is_empty())
    };
    let below_non_blank = |r: usize| rows[r + 1..].iter().filter(|s| !s.trim().is_empty()).count();
    (n.saturating_sub(8)..n).rev().find(|&r| is_prompt(r) && below_non_blank(r) <= 4)
}

/// (tail_line, lines): content lines above the footer, oldest first, blank lines skipped, each
/// clipped and right-trimmed. Never the footer itself.
pub fn content_lines(screen: &Screen, max_lines: usize) -> (Option<String>, Vec<String>) {
    let rows: Vec<String> = (0..screen.rows).map(|r| row_text(screen, r)).collect();
    let end = footer_start(&rows).unwrap_or(rows.len());
    let mut lines: Vec<String> = rows[..end].iter().filter(|s| !s.trim().is_empty()).map(|s| clip(s, MAX_TEXT_CHARS)).collect();
    if lines.len() > max_lines {
        lines.drain(..lines.len() - max_lines);
    }
    (lines.last().cloned(), lines)
}

/// Non-blank lines of the footer band (the same band content_lines excludes), top to bottom, at most
/// [MAX_FOOTER_LINES] (the bottom-most rows are kept; the status markers the host matches live there).
/// Empty when there is no footer band (a dialog, a plain shell).
pub fn footer_lines(screen: &Screen) -> Vec<String> {
    let rows: Vec<String> = (0..screen.rows).map(|r| row_text(screen, r)).collect();
    let Some(start) = footer_start(&rows) else { return Vec::new() };
    let out: Vec<String> = rows[start..].iter().filter(|s| !s.trim().is_empty()).map(|s| clip(s, MAX_TEXT_CHARS)).collect();
    if out.len() > MAX_FOOTER_LINES {
        out[out.len() - MAX_FOOTER_LINES..].to_vec()
    } else {
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Tracker
// ---------------------------------------------------------------------------------------------

/// A cell the separator recognised as an animation; kept alive while it keeps changing.
#[derive(Clone, Debug)]
struct Anim {
    hz: Option<f64>,
    seen_ms: u64,
}

/// One poll-frame sample of a cell: (time, glyph, row text).
type SlowSample = (u64, String, String);

pub struct Tracker {
    cfg: Config,
    wall0_ms: u64,
    start_ms: u64,
    engine: Option<Engine>,
    dims: (usize, usize),
    seq: u64,
    delivered: usize,
    cur: Option<Screen>,
    reported: Option<Screen>,
    last_frame_ms: Option<u64>,
    source: Option<Source>,
    baseline_ms: Option<u64>,
    last_change_ms: Option<u64>,
    last_anim_ms: Option<u64>,
    known: BTreeMap<(usize, usize), Anim>,
    pending: Vec<Change>,
    dirty: bool,
    facts: Option<Facts>,
    gone: bool,
    /// Per-cell poll-frame samples, for the slow animation filter.
    slow: BTreeMap<(usize, usize), VecDeque<SlowSample>>,
    /// Change times per cell (last 10 s), for animation rates.
    hist: BTreeMap<(usize, usize), VecDeque<u64>>,
    /// Cells that changed in a frame and are not yet part of any delivery: (change time).
    unclaimed: BTreeMap<(usize, usize), u64>,
    /// Cells whose change was delivered as a significant value (a `changes` entry): (delivery
    /// time). A cell delivered as a value inside the animation evidence window is content, never
    /// an animation — a "Progress: NN%" counter must not also be reported as motion.
    values: BTreeMap<(usize, usize), u64>,
    last_emit_ms: Option<u64>,
    last_state: Option<State>,
    pub done: bool,
}

fn rate(h: &VecDeque<u64>) -> Option<f64> {
    if h.len() < 2 {
        return None;
    }
    let span = (h.back().unwrap() - h.front().unwrap()).max(1) as f64 / 1000.0;
    Some((h.len() - 1) as f64 / span)
}

#[allow(dead_code)]
fn parse_hz(text: &str) -> Option<f64> {
    let head = text.split(" Hz").next()?;
    if head.len() == text.len() {
        return None;
    }
    head.rsplit(' ').next()?.parse().ok()
}

fn norm(ch: &str) -> &str {
    if ch == " " { "" } else { ch }
}

impl Tracker {
    pub fn new(cfg: Config, wall0_ms: u64, now_ms: u64) -> Tracker {
        Tracker {
            cfg,
            wall0_ms,
            start_ms: now_ms,
            engine: None,
            dims: (0, 0),
            seq: 0,
            delivered: 0,
            cur: None,
            reported: None,
            last_frame_ms: None,
            source: None,
            baseline_ms: None,
            last_change_ms: None,
            last_anim_ms: None,
            known: BTreeMap::new(),
            pending: Vec::new(),
            dirty: false,
            facts: None,
            gone: false,
            slow: BTreeMap::new(),
            hist: BTreeMap::new(),
            unclaimed: BTreeMap::new(),
            values: BTreeMap::new(),
            last_emit_ms: None,
            last_state: None,
            done: false,
        }
    }

    fn window_ms(&self) -> u64 {
        2000.max(self.cfg.poll_ms + 250)
    }

    fn blind_after_ms(&self) -> u64 {
        (2 * self.cfg.poll_ms).max(5000)
    }

    /// How long a delivered value keeps a cell out of the animation inference: the change window.
    fn value_window_ms(&self) -> u64 {
        self.window_ms()
    }

    /// A cell delivered as a value inside that window is content, never an animation.
    fn value_fresh(&self, now: u64, cell: &(usize, usize)) -> bool {
        self.values.get(cell).is_some_and(|t| now.saturating_sub(*t) < self.value_window_ms())
    }

    pub fn facts(&mut self, f: Facts) {
        self.facts = Some(f);
    }

    pub fn mark_gone(&mut self) {
        self.gone = true;
    }

    /// Milliseconds timestamp at which the engine wants to run next, if it armed a wake.
    pub fn next_wake_ms(&self) -> Option<u64> {
        self.engine.as_ref().and_then(|e| e.wake_t).map(|ns| ns / 1_000_000)
    }

    /// Time since the newest frame of either source (or since start when none).
    pub fn quiet_ms(&self, now: u64) -> u64 {
        now.saturating_sub(self.last_frame_ms.unwrap_or(self.start_ms))
    }

    /// The newest frame, as parsed cells.
    pub fn screen(&self) -> Option<&Screen> {
        self.cur.as_ref()
    }

    /// Whether the separator has recognised this cell as an ongoing animation (separate=looping).
    pub fn animated(&self, row: usize, col: usize) -> bool {
        self.known.contains_key(&(row, col))
    }

    /// The pane's facts as last read.
    pub fn pane_facts(&self) -> Option<&Facts> {
        self.facts.as_ref()
    }

    pub fn have_frame(&self) -> bool {
        self.last_frame_ms.is_some()
    }

    fn new_engine(&mut self, cols: usize, rows: usize) -> Result<(), String> {
        let slots = combo::load("preset", Path::new("/nonexistent-entrants"), &std::env::temp_dir())?;
        let mut e = Engine::new(slots, &self.cfg.pane, json!({"fg": "#cccccc", "bg": "#1c1c1e"}), 1, "live", cols, rows);
        e.start("cells")?;
        self.engine = Some(e);
        self.dims = (cols, rows);
        self.reported = None;
        self.delivered = 0;
        Ok(())
    }

    /// Feed one frame (ANSI viewport text). Returns true when it differs from the previous frame.
    pub fn frame(&mut self, now: u64, source: Source, text: &str) -> bool {
        let (cols, rows) = match &self.facts {
            Some(f) if f.cols > 0 && f.rows > 0 => (f.cols, f.rows),
            _ => (text.lines().map(|l| l.chars().count()).max().unwrap_or(80).max(20), text.lines().count().max(1)),
        };
        let screen = Screen::from_ansi_rows(text, cols, rows);
        if self.engine.is_none() || self.dims != (cols, rows) {
            if self.new_engine(cols, rows).is_err() {
                return false;
            }
            self.cur = None;
        }
        let differs = self.cur.as_ref().is_none_or(|p| !same_chars(p, &screen));
        if let Some(prev) = self.cur.as_ref().filter(|p| p.rows == screen.rows && p.cols == screen.cols) {
            let changed: Vec<usize> = prev.cells.iter().zip(&screen.cells).enumerate().filter(|(_, (a, b))| norm(&a.ch) != norm(&b.ch)).map(|(i, _)| i).collect();
            // A redraw or scroll (a quarter of the screen) is content, not an animation: do not track it.
            let track = changed.len() * 4 <= screen.cols * screen.rows;
            let mut row_texts: BTreeMap<usize, String> = BTreeMap::new();
            for i in changed {
                let cell = (i / screen.cols, i % screen.cols);
                if source == Source::Poll {
                    let row_text = row_texts.entry(cell.0).or_insert_with(|| row_text(&screen, cell.0)).clone();
                    self.slow.entry(cell).or_default().push_back((now, norm(&screen.cells[i].ch).to_string(), row_text));
                }
                if !track {
                    continue;
                }
                let h = self.hist.entry(cell).or_default();
                h.push_back(now);
                while h.front().is_some_and(|t| now.saturating_sub(*t) > SLOW_ANIM_WINDOW_MS) {
                    h.pop_front();
                }
                // A recognised animation cell that changed again is still ongoing.
                if let Some(a) = self.known.get_mut(&cell) {
                    a.seen_ms = now;
                    a.hz = rate(h);
                    self.last_anim_ms = Some(now);
                } else {
                    self.unclaimed.entry(cell).or_insert(now);
                }
            }
        }
        let t = now * 1_000_000 + 1;
        let json = json!({"seq": self.seq, "t": t, "cols": cols, "rows": rows, "cursor": null});
        let frame = Frame { seq: self.seq, t, screen: screen.clone(), json };
        self.seq += 1;
        let eng = self.engine.as_mut().unwrap();
        if self.cur.is_none() {
            eng.reset(t, "start", cols, rows);
            eng.prime(frame);
            self.reported = Some(screen.clone());
            self.baseline_ms = Some(now);
            self.last_change_ms = Some(now);
        } else {
            eng.frame(frame);
        }
        self.cur = Some(screen);
        self.last_frame_ms = Some(now);
        self.source = Some(source);
        differs
    }

    fn slow_cells(&mut self, now: u64) -> BTreeMap<(usize, usize), f64> {
        let mut out = BTreeMap::new();
        self.slow.retain(|_, q| {
            while q.front().is_some_and(|(t, _, _)| now.saturating_sub(*t) > SLOW_ANIM_WINDOW_MS) {
                q.pop_front();
            }
            !q.is_empty()
        });
        for (cell, q) in &self.slow {
            // A spinner or blink revisits glyphs AND its row cycles back to an earlier text; a
            // counter or clock only moves on, its row keeps presenting new values, and is reported
            // as values (a wrapping "NN%" counter revisits digit glyphs but never row texts).
            let distinct = q.iter().map(|(_, v, _)| v.as_str()).collect::<BTreeSet<_>>().len();
            let texts = q.iter().map(|(_, _, t)| t.as_str()).collect::<BTreeSet<_>>();
            if q.len() >= SLOW_ANIM_CHANGES && distinct < q.len() && texts.len() < q.len() {
                let span = (q.back().unwrap().0 - q.front().unwrap().0).max(1) as f64 / 1000.0;
                out.insert(*cell, (q.len() - 1) as f64 / span);
            }
        }
        out
    }

    fn absorb(&mut self, now: u64) {
        let Some(eng) = self.engine.as_mut() else { return };
        let new: Vec<Delivery> = eng.deliveries[self.delivered..].to_vec();
        self.delivered = eng.deliveries.len();
        // Bound memory: keep delivery headers only.
        for d in eng.deliveries.iter_mut() {
            d.subframe_motion = Value::Null;
            d.velocity = Value::Null;
        }
        if new.is_empty() {
            return;
        }
        let slow = self.slow_cells(now);
        let keep = SLOW_ANIM_WINDOW_MS.max(2 * self.cfg.poll_ms);
        for d in new {
            let t_ms = d.t / 1_000_000;
            self.known.retain(|_, a| now.saturating_sub(a.seen_ms) <= keep);
            self.values.retain(|_, t| now.saturating_sub(*t) <= keep);
            // Rects the engine delivered as content. Changed cells before this delivery that it left out
            // were separated as animation; cells it covered are content.
            let rects: Vec<[usize; 4]> = d.items.iter().filter(|i| i.state != "motion").filter_map(|i| i.rect).collect();
            let whole_screen = d.items.iter().any(|i| i.state != "motion" && i.rect.is_none());
            let covered = |(r, c): (usize, usize)| whole_screen || rects.iter().any(|q| r >= q[0] && r <= q[2] && c >= q[1] && c <= q[3]);
            // Cells the engine itself separated as motion: its motion items and its animation rects.
            // A genuine spinner next to a counter stays an animation even on a row of delivered values.
            let motion: BTreeSet<(usize, usize)> = d
                .items
                .iter()
                .filter(|i| i.state == "motion")
                .filter_map(|i| i.rect)
                .chain(d.animations.iter().copied())
                .flat_map(rect_cells)
                .collect();
            let row_delivered = |r: usize| whole_screen || rects.iter().any(|q| r >= q[0] && r <= q[2]);
            // Cells covered by delivered changes are values, not animations: drop them from the
            // animation book-keeping before the slow heuristic can claim them.
            if let (Some(p), Some(c)) = (&self.reported, &self.cur) {
                for cell in value_cells(p, c, &motion, row_delivered) {
                    self.known.remove(&cell);
                    self.unclaimed.remove(&cell);
                    self.values.insert(cell, t_ms);
                }
            }
            let settled: Vec<(usize, usize)> = self.unclaimed.iter().filter(|(_, t)| **t <= t_ms).map(|(c, _)| *c).collect();
            for cell in settled {
                let t = self.unclaimed.remove(&cell).unwrap_or(t_ms);
                if covered(cell) || self.value_fresh(now, &cell) {
                    self.known.remove(&cell);
                } else {
                    self.known.insert(cell, Anim { hz: self.hist.get(&cell).and_then(rate), seen_ms: t });
                    self.last_anim_ms = Some(self.last_anim_ms.map_or(t, |x| x.max(t)));
                }
            }
            // The slow filter itself separates values from animations (a cell whose row keeps
            // presenting new text values is a counter, never an animation), so it is not gated on
            // value freshness here: a not-yet-claimed spinner's row is delivered as values until it
            // is claimed, which would otherwise refresh its value stamp forever.
            for (cell, hz) in &slow {
                self.known.entry(*cell).and_modify(|a| a.hz = Some(*hz)).or_insert(Anim { hz: Some(*hz), seen_ms: now });
                self.last_anim_ms = Some(self.last_anim_ms.map_or(now, |x| x.max(now)));
            }
            let anim_cells: BTreeSet<(usize, usize)> = self.known.keys().copied().collect();
            let changes = match (&self.reported, &self.cur) {
                (Some(p), Some(c)) => diff(p, c, &anim_cells, row_delivered),
                _ => Vec::new(),
            };
            if !changes.is_empty() {
                self.last_change_ms = Some(t_ms);
                self.pending.extend(changes);
                self.dirty = true;
            }
            self.reported = self.cur.clone();
        }
    }

    fn state_at(&self, now: u64) -> State {
        if self.gone {
            return State::Gone;
        }
        if self.facts.as_ref().is_some_and(|f| f.exited) {
            return State::Exited;
        }
        // Silence is never still (CONTRACT section 1): a run that has obtained no frame at all is
        // blind from its first summary, never "still".
        if self.last_frame_ms.is_none() {
            return State::Blind;
        }
        if self.quiet_ms(now) >= self.blind_after_ms() {
            return State::Blind;
        }
        let win = self.window_ms();
        let recent = |t: Option<u64>| t.is_some_and(|t| now.saturating_sub(t) < win);
        // The first frame is a baseline, not a change.
        if self.last_change_ms != self.baseline_ms && recent(self.last_change_ms) {
            State::Moving
        } else if recent(self.last_anim_ms) {
            State::Animating
        } else {
            State::Still
        }
    }

    fn advance(&mut self, now: u64) {
        let ns = now * 1_000_000;
        if let Some(e) = self.engine.as_mut() {
            while e.wake_t.is_some_and(|w| w <= ns) {
                e.run_wake_due(ns);
            }
        }
        self.absorb(now);
        self.suppress_stale(now);
    }

    /// Changed cells the engine has not delivered for longer than a settle window were separated as
    /// animation (the engine delivers nothing for them): they become known animations.
    fn suppress_stale(&mut self, now: u64) {
        let margin = 1500u64;
        let stale: Vec<((usize, usize), u64)> = self.unclaimed.iter().filter(|(_, t)| now.saturating_sub(**t) > margin).map(|(c, t)| (*c, *t)).collect();
        for (cell, t) in stale {
            self.unclaimed.remove(&cell);
            // A cell delivered as a value is content, not an animation, however long it went
            // undelivered by the engine before that.
            if self.value_fresh(now, &cell) {
                continue;
            }
            self.known.insert(cell, Anim { hz: self.hist.get(&cell).and_then(rate), seen_ms: t });
            self.last_anim_ms = Some(self.last_anim_ms.map_or(t, |x| x.max(t)));
        }
    }

    /// Advance the engine to now and return the summary lines due (state change, settled significant
    /// change, heartbeat, or the final gone line).
    pub fn tick(&mut self, now: u64) -> Vec<String> {
        if self.done {
            return Vec::new();
        }
        self.advance(now);
        let state = self.state_at(now);
        let due = self.last_state != Some(state)
            || self.dirty
            || self.last_emit_ms.is_none_or(|t| now.saturating_sub(t) >= self.cfg.heartbeat_ms);
        let mut out = Vec::new();
        if due {
            out.push(self.emit(now, state));
        }
        if state == State::Gone {
            self.done = true;
        }
        out
    }

    /// One summary now, regardless of schedule (the final line of a bounded run).
    pub fn final_line(&mut self, now: u64) -> String {
        self.advance(now);
        let state = self.state_at(now);
        self.emit(now, state)
    }

    fn emit(&mut self, now: u64, state: State) -> String {
        let v = self.summary(now, state);
        self.last_emit_ms = Some(now);
        self.last_state = Some(state);
        self.dirty = false;
        self.pending.clear();
        fit(v)
    }

    pub fn summary(&self, now: u64, state: State) -> Value {
        let wall = |t: u64| self.wall0_ms + t.saturating_sub(self.start_ms);
        let (tail, lines, footer) = match &self.cur {
            Some(s) => {
                let (tail, lines) = content_lines(s, self.cfg.lines);
                (tail, lines, footer_lines(s))
            }
            None => (None, Vec::new(), Vec::new()),
        };
        let win = self.window_ms();
        // Ongoing animations, one entry per row (its leftmost cell).
        let mut live_anims: Vec<(usize, usize, Option<f64>)> = Vec::new();
        for ((r, c), a) in &self.known {
            if now.saturating_sub(a.seen_ms) < win && !live_anims.iter().any(|(lr, _, _)| lr == r) {
                live_anims.push((*r, *c, a.hz));
            }
        }
        let round = |h: f64| (h * 10.0).round() / 10.0;
        let hz = live_anims.iter().filter_map(|a| a.2).fold(None, |m: Option<f64>, h| Some(m.map_or(h, |x| x.max(h))));
        let blind_ms = if state == State::Blind { self.quiet_ms(now) } else { 0 };
        let changes: Vec<Value> = self.pending.iter().take(MAX_CHANGES).map(|c| json!({"row": c.row, "text": clip(&c.text, MAX_TEXT_CHARS), "was": clip(&c.was, MAX_TEXT_CHARS)})).collect();
        let f = self.facts.as_ref();
        json!({
            "v": 1,
            "session": self.cfg.session,
            "pane": self.cfg.pane,
            "t_ms": wall(now),
            "state": state.as_str(),
            "source": match self.source { Some(Source::Stream) => "stream", Some(Source::Poll) => "poll", None => "none" },
            "still_ms": self.last_change_ms.map(|t| now.saturating_sub(t)),
            "last_change_ms": self.last_change_ms.map(wall),
            "last_frame_ms": self.last_frame_ms.map(wall),
            "blind_ms": blind_ms,
            "animation_hz": hz.map(round),
            "animations": live_anims.iter().take(MAX_ANIMATIONS).map(|(r, c, h)| json!({"row": r, "col": c, "hz": h.map(round)})).collect::<Vec<_>>(),
            "changes": changes,
            "cursor": f.and_then(|f| f.cursor).map(|(r, c)| json!([r, c])),
            "tail_line": tail,
            "lines": lines,
            "footer": footer,
            "pane_facts": f.map(|f| json!({
                "exited": f.exited, "exit_status": f.exit_status, "command": f.command, "title": f.title,
                "tab": f.tab, "tab_active": f.tab_active, "rows": f.rows, "cols": f.cols, "is_plugin": f.is_plugin,
                "suppressed": f.suppressed,
            })),
        })
    }
}

fn same_chars(a: &Screen, b: &Screen) -> bool {
    a.rows == b.rows && a.cols == b.cols && a.cells.iter().zip(&b.cells).all(|(x, y)| norm(&x.ch) == norm(&y.ch))
}

fn rect_cells(q: [usize; 4]) -> impl Iterator<Item = (usize, usize)> {
    (q[0]..=q[2]).flat_map(move |row| (q[1]..=q[3]).map(move |col| (row, col)))
}

/// Cells whose change was delivered as content on a delivered row: changed, outside the footer, on
/// a row the engine delivered, and not itself marked motion by the engine (a genuine spinner sharing
/// a row with a delivered counter stays an animation).
fn value_cells(
    prev: &Screen,
    cur: &Screen,
    motion: &BTreeSet<(usize, usize)>,
    row_delivered: impl Fn(usize) -> bool,
) -> BTreeSet<(usize, usize)> {
    let mut out = BTreeSet::new();
    if prev.rows != cur.rows || prev.cols != cur.cols {
        return out;
    }
    let rows_of = |s: &Screen| (0..s.rows).map(|r| row_text(s, r)).collect::<Vec<_>>();
    let (pr, cr) = (rows_of(prev), rows_of(cur));
    let limit = [footer_start(&pr), footer_start(&cr)].into_iter().flatten().min().unwrap_or(cur.rows);
    for r in (0..limit).filter(|&r| row_delivered(r)) {
        for c in 0..cur.cols {
            let cell = (r, c);
            if motion.contains(&cell) || norm(&prev.at(r, c).ch) == norm(&cur.at(r, c).ch) {
                continue;
            }
            out.insert(cell);
        }
    }
    out
}

/// Rows whose characters differ outside skip cells and outside the footer (typing in the input box and
/// statusline counters are not content movement).
fn diff(prev: &Screen, cur: &Screen, skip: &BTreeSet<(usize, usize)>, row_delivered: impl Fn(usize) -> bool) -> Vec<Change> {
    if prev.rows != cur.rows || prev.cols != cur.cols {
        return Vec::new();
    }
    let rows_of = |s: &Screen| (0..s.rows).map(|r| row_text(s, r)).collect::<Vec<_>>();
    let (pr, cr) = (rows_of(prev), rows_of(cur));
    let limit = [footer_start(&pr), footer_start(&cr)].into_iter().flatten().min().unwrap_or(cur.rows);
    let mut out = Vec::new();
    for r in (0..limit).filter(|&r| row_delivered(r)) {
        let changed = (0..cur.cols).any(|c| !skip.contains(&(r, c)) && norm(&prev.at(r, c).ch) != norm(&cur.at(r, c).ch));
        if changed {
            out.push(Change { row: r, text: cr[r].clone(), was: pr[r].clone() });
        }
    }
    out
}

/// Serialise within [MAX_LINE_BYTES], shedding the least valuable parts first.
fn fit(mut v: Value) -> String {
    let size = |v: &Value| v.to_string().len();
    if size(&v) <= MAX_LINE_BYTES {
        return v.to_string();
    }
    if let Some(a) = v["changes"].as_array_mut() {
        for c in a {
            for k in ["text", "was"] {
                let t = clip(c[k].as_str().unwrap_or(""), 80);
                c[k] = json!(t);
            }
        }
    }
    while size(&v) > MAX_LINE_BYTES && v["changes"].as_array().is_some_and(|a| !a.is_empty()) {
        v["changes"].as_array_mut().unwrap().pop();
    }
    while size(&v) > MAX_LINE_BYTES && v["lines"].as_array().is_some_and(|a| a.len() > 1) {
        v["lines"].as_array_mut().unwrap().remove(0);
    }
    // The footer outranks the older `lines` (dropped above) and is outranked by tail_line: it is
    // dropped top-first before the tail_line is ever clipped.
    while size(&v) > MAX_LINE_BYTES && v["footer"].as_array().is_some_and(|a| !a.is_empty()) {
        v["footer"].as_array_mut().unwrap().remove(0);
    }
    if size(&v) > MAX_LINE_BYTES {
        if let Some(t) = v["tail_line"].as_str() {
            v["tail_line"] = json!(clip(t, 100));
        }
        v["lines"] = json!([]);
        if v["pane_facts"].is_object() {
            v["pane_facts"]["title"] = json!("");
        }
    }
    v.to_string()
}

// ---------------------------------------------------------------------------------------------
// I/O
// ---------------------------------------------------------------------------------------------

static TERM: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    TERM.store(true, Ordering::SeqCst);
}

/// Ok(None) means the pane is not listed (gone); Err means the read failed.
pub fn read_facts(session: &str, pane: &str) -> Result<Option<Facts>, String> {
    let raw = zellij::zellij(Some(session), &["action", "list-panes", "--all", "--json"])?;
    let tabs = zellij::zellij(Some(session), &["action", "list-tabs", "--json"]).ok();
    parse_facts(&raw, tabs.as_deref(), pane)
}

pub fn parse_facts(raw_panes: &str, raw_tabs: Option<&str>, pane: &str) -> Result<Option<Facts>, String> {
    let id = zellij::normalize(pane);
    let panes = zellij::parse_panes(raw_panes, None)?;
    let values: Vec<Value> = serde_json::from_str(raw_panes).map_err(|e| e.to_string())?;
    // A suppressed pane (e.g. collapsed in a stack) still exists and dump-screen works on it;
    // `gone` only when the pane id is absent from the list-panes output.
    let Some(i) = panes.iter().position(|p| p.id == id) else { return Ok(None) };
    let (p, v) = (&panes[i], &values[i]);
    let tab_id = v.get("tab_id").and_then(Value::as_u64);
    let tab_active = raw_tabs
        .and_then(|t| serde_json::from_str::<Vec<Value>>(t).ok())
        .and_then(|tabs| tabs.into_iter().find(|t| t.get("tab_id").and_then(Value::as_u64) == tab_id).map(|t| t["active"].as_bool().unwrap_or(false)))
        .unwrap_or(false);
    Ok(Some(Facts {
        exited: p.exited,
        exit_status: v.get("exit_status").and_then(Value::as_i64),
        command: p.command.clone(),
        title: clip(&p.title, 100),
        tab: clip(&p.tab, 100),
        tab_active,
        rows: p.rows,
        cols: p.cols,
        is_plugin: p.is_plugin,
        suppressed: p.is_suppressed,
        cursor: p.cursor,
    }))
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn write_line(line: &str) -> bool {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").and_then(|_| out.flush()).is_ok()
}

/// --once: dump-screen, list-panes and list-tabs in parallel; one summary.
pub fn once(cfg: Config) -> Result<(), String> {
    let t0 = Instant::now();
    let (dump, facts) = std::thread::scope(|s| {
        let d = s.spawn(|| zellij::dump(Some(&cfg.session), &cfg.pane));
        let f = s.spawn(|| read_facts(&cfg.session, &cfg.pane));
        (d.join().unwrap(), f.join().unwrap())
    });
    let mut tr = Tracker::new(cfg, wall_ms(), 0);
    let now = t0.elapsed().as_millis() as u64;
    match facts {
        Ok(Some(f)) => tr.facts(f),
        Ok(None) => tr.mark_gone(),
        Err(_) => {}
    }
    if let Ok(text) = dump {
        tr.frame(now, Source::Poll, &text);
    }
    let mut v: Value = serde_json::from_str(&tr.final_line(now)).map_err(|e| e.to_string())?;
    // A single frame has no change history: still_ms and last_change_ms are unknown, not zero.
    v["still_ms"] = Value::Null;
    v["last_change_ms"] = Value::Null;
    write_line(&fit(v));
    Ok(())
}

/// Whether stdin can meaningfully deliver an EOF that ends the watch: a pipe/FIFO or a socket.
/// A closed /dev/null, a regular file or a tty reads EOF (or nothing) immediately, which must not
/// end a bounded look before it began (real checks 2026-11-08: with stdin closed the run exited
/// after ~5 ms with one frameless summary, --max-ms ignored).
fn stdin_signals_eof() -> bool {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat on our own file descriptor 0 with a valid, zeroed stat buffer.
    if unsafe { libc::fstat(0, &mut st) } != 0 {
        return false;
    }
    matches!(st.st_mode & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK)
}

/// The long-running mode. Exits 0 on gone, SIGTERM, stdin EOF (pipe/socket stdin only) or max_ms
/// (a final summary first).
pub fn run(cfg: Config, max_ms: Option<u64>) -> Result<(), String> {
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
    }
    let eof = std::sync::Arc::new(AtomicBool::new(false));
    if stdin_signals_eof() {
        let eof = eof.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            let mut stdin = std::io::stdin().lock();
            while std::io::Read::read(&mut stdin, &mut buf).is_ok_and(|n| n > 0) {}
            eof.store(true, Ordering::SeqCst);
        });
    }
    let t0 = Instant::now();
    let t0_ns = frames::monotonic_ns();
    let now = || t0.elapsed().as_millis() as u64;
    let (session, pane) = (cfg.session.clone(), zellij::normalize(&cfg.pane));
    let poll_ms = cfg.poll_ms;
    let mut tr = Tracker::new(cfg, wall_ms(), 0);
    let mut sub = Subscriber::start(Some(&session), &pane).ok();
    let mut last_facts: Option<u64> = None;
    let mut last_poll: Option<u64> = None;

    loop {
        let n = now();
        if TERM.load(Ordering::SeqCst) || eof.load(Ordering::SeqCst) || max_ms.is_some_and(|m| n >= m) {
            write_line(&tr.final_line(n));
            break;
        }
        // Pane facts (also the gone/exited authority) at poll rate.
        if last_facts.is_none_or(|t| n.saturating_sub(t) >= poll_ms) {
            last_facts = Some(n);
            match read_facts(&session, &pane) {
                Ok(Some(f)) => tr.facts(f),
                Ok(None) => tr.mark_gone(),
                Err(_) => {}
            }
        }
        // Poll fallback: nothing from either source for poll_ms.
        if !tr.done && (tr.quiet_ms(now()) >= poll_ms || !tr.have_frame()) && last_poll.is_none_or(|t| now().saturating_sub(t) >= poll_ms) {
            last_poll = Some(now());
            if let Ok(text) = zellij::dump(Some(&session), &pane) {
                let changed = tr.frame(now(), Source::Poll, &text);
                if changed {
                    // Confirm: a half-painted synchronized-output frame is replaced by the full one.
                    std::thread::sleep(Duration::from_millis(120));
                    if let Ok(text) = zellij::dump(Some(&session), &pane) {
                        tr.frame(now(), Source::Poll, &text);
                    }
                }
            }
        }
        if !tr.tick(now()).iter().all(|l| write_line(l)) || tr.done {
            break;
        }
        // Wait for stream frames or the next deadline (<= 250 ms, so changes by time are prompt).
        let mut wait = 250u64;
        if let Some(w) = tr.next_wake_ms() {
            wait = wait.min(w.saturating_sub(now()).max(1));
        }
        match sub.as_ref() {
            Some(s) => match s.rx.recv_timeout(Duration::from_millis(wait)) {
                Ok((at, vp)) => {
                    tr.frame(at.saturating_sub(t0_ns) / 1_000_000, Source::Stream, &vp.join("\n"));
                    while let Ok((at, vp)) = s.rx.try_recv() {
                        tr.frame(at.saturating_sub(t0_ns) / 1_000_000, Source::Stream, &vp.join("\n"));
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => sub = None,
            },
            None => std::thread::sleep(Duration::from_millis(wait)),
        }
    }
    drop(sub);
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn screen(text: &str) -> Screen {
        let rows = text.lines().count();
        Screen::from_ansi_rows(text, 100, rows)
    }

    fn tail(text: &str) -> (Option<String>, Vec<String>) {
        content_lines(&screen(text), 12)
    }

    fn footer(text: &str) -> Vec<String> {
        footer_lines(&screen(text))
    }

    const PI: &str = include_str!("../tests/data/observe/pi-idle.ansi");
    const LIVE_72X127: &str = include_str!("../tests/data/observe/live-72x127.ansi");
    const LIVE_DIRECTOR: &str = include_str!("../tests/data/observe/live-director.ansi");

    /// A tracker with the pane facts of a real 72-row x 127-column agent pane (or the given dims).
    fn live_tracker(rows: usize, cols: usize) -> Tracker {
        let mut t = Tracker::new(cfg(), 1_000_000, 0);
        t.facts(Facts { rows, cols, ..facts(false) });
        t
    }

    #[test]
    fn live_pi_fixture_tail_is_content_and_statusline_is_footer() {
        // A real 72x127 agent pane (saved from dump-screen --ansi): the summary's tail_line is the
        // last content line above the footer band, and the footer holds the Pi statusline rows.
        let mut t = live_tracker(72, 127);
        t.frame(1000, Source::Poll, LIVE_72X127);
        let v: Value = serde_json::from_str(&t.final_line(1000)).unwrap();
        assert_eq!(v["state"], "still");
        assert_eq!(v["tail_line"], " Elapsed 24m 5s");
        let f = v["footer"].as_array().unwrap();
        assert_eq!(f.len(), 4, "{f:?}");
        assert!(f[0].as_str().unwrap().chars().all(|c| c == '─'), "{f:?}");
        assert!(f.iter().any(|l| l.as_str().unwrap().contains("~/scratch")), "{f:?}");
        assert!(f.iter().any(|l| l.as_str().unwrap().contains("10.0%/1.0M (auto)") && l.as_str().unwrap().contains("z-ai/glm-5.3-flash")), "{f:?}");
        assert!(v["lines"].as_array().unwrap().iter().all(|l| !l.as_str().unwrap().contains("10.0%/1.0M") && !l.as_str().unwrap().contains("glm-5.3-flash")), "{:?}", v["lines"]);
    }

    #[test]
    fn live_director_fixture_footer_holds_rule_and_statusline() {
        let mut t = live_tracker(75, 127);
        t.frame(1000, Source::Poll, LIVE_DIRECTOR);
        let v: Value = serde_json::from_str(&t.final_line(1000)).unwrap();
        assert_eq!(v["state"], "still");
        assert!(v["tail_line"].as_str().unwrap().starts_with('│'), "{}", v["tail_line"]);
        let f = v["footer"].as_array().unwrap();
        assert_eq!(f.len(), 2, "{f:?}");
        assert!(f[0].as_str().unwrap().starts_with('╰') && f[0].as_str().unwrap().contains('╯'), "{f:?}");
        assert!(f[1].as_str().unwrap().contains("28.6%/1.0M") && f[1].as_str().unwrap().contains("99.7%"), "{f:?}");
        assert!(v["lines"].as_array().unwrap().iter().all(|l| !l.as_str().unwrap().contains("28.6%/1.0M")), "{:?}", v["lines"]);
    }

    #[test]
    fn once_pipeline_on_the_big_live_fixture_is_bounded() {
        // Regression guard for the describe_state quadratics (per-cell scans over thousands of
        // chip/marker JSON entries): one --once on this fixture took ~21 s in release and made
        // every live look report blind. The grid/hash lookups keep it at milliseconds; 2 s also
        // admits a debug build.
        let t0 = Instant::now();
        let mut t = live_tracker(72, 127);
        t.frame(1000, Source::Poll, LIVE_72X127);
        let line = t.final_line(1000);
        assert!(t0.elapsed() < Duration::from_secs(2), "first frame + summary took {:?}", t0.elapsed());
        assert!(line.len() <= MAX_LINE_BYTES, "{}", line.len());
        // A window look folds frames at poll rate: per-frame cost must stay bounded too.
        let t1 = Instant::now();
        for i in 1..=5u64 {
            t.frame(1000 + i * 500, Source::Poll, LIVE_72X127);
            t.tick(1000 + i * 500 + 100);
        }
        assert!(t1.elapsed() < Duration::from_secs(2), "5 folded frames took {:?}", t1.elapsed());
    }
    const KIMI: &str = include_str!("../tests/data/observe/kimi-idle.ansi");
    const CODEX: &str = include_str!("../tests/data/observe/codex-idle.ansi");
    const CLAUDE_DIALOG: &str = include_str!("../tests/data/observe/claude-idle.ansi");
    const CLAUDE_IDLE: &str = include_str!("../tests/data/observe/claude-bypass-idle.synthetic.ansi");

    #[test]
    fn pi_statusline_is_never_the_tail_and_is_the_footer() {
        let (t, lines) = tail(PI);
        let t = t.unwrap();
        assert!(t.contains("playback") || t.contains("bridge"), "{t}");
        assert!(!lines.iter().any(|l| l.contains("[░") || l.contains("Muse Wonder") || l.starts_with(" /tmp") || l.trim_start().starts_with("/tmp [")), "{lines:?}");
        let f = footer(PI);
        assert_eq!(f.len(), 4, "{f:?}");
        assert!(f[0].contains("Muse Wonder Full"), "{f:?}");
        assert!(f.last().unwrap().contains("/tmp [") && f.last().unwrap().contains("0.0%/1.0M"), "{f:?}");
        assert!(!t.contains("/tmp ["), "{t}");
    }

    #[test]
    fn kimi_no_session_line_is_content_and_footer_is_cut() {
        let (t, lines) = tail(KIMI);
        assert!(lines.iter().any(|l| l.contains("No session yet — one will be created on your first message.")), "{lines:?}");
        assert!(t.unwrap().contains("No session yet"));
        assert!(!lines.iter().any(|l| l.contains("/model: switch model") || l.contains("context:")), "{lines:?}");
        let f = footer(KIMI);
        assert!(f.iter().any(|l| l.contains("/model: switch model")), "{f:?}");
        assert!(f.iter().any(|l| l.contains("context: 0%")), "{f:?}");
        assert!(!f.iter().any(|l| l.contains("No session yet")), "{f:?}");
    }

    #[test]
    fn codex_prompt_and_status_are_footer() {
        let (t, lines) = tail(CODEX);
        assert!(t.unwrap().contains("/review - review any changes"));
        assert!(!lines.iter().any(|l| l.contains("Ask Codex") || l.contains("for shortcuts") || l.contains("GPT-")), "{lines:?}");
        let f = footer(CODEX);
        assert_eq!(f.len(), 3, "{f:?}");
        assert!(f[0].contains("Ask Codex"), "{f:?}");
        assert!(f[1].contains("GPT-"), "{f:?}");
        assert!(f[2].contains("? for shortcuts"), "{f:?}");
    }

    #[test]
    fn claude_idle_box_and_status_are_footer() {
        let (t, lines) = tail(CLAUDE_IDLE);
        assert_eq!(t.as_deref(), Some("✻ Brewed for 4m 51s"));
        assert!(!lines.iter().any(|l| l.contains("bypass permissions") || l.contains("draft")), "{lines:?}");
        let f = footer(CLAUDE_IDLE);
        assert!(f.iter().any(|l| l.contains("❯ draft")), "{f:?}");
        assert!(f.iter().any(|l| l.contains("bypass permissions")), "{f:?}");
    }

    #[test]
    fn dialog_without_input_box_keeps_all_lines() {
        let (t, lines) = tail(CLAUDE_DIALOG);
        assert_eq!(t.as_deref(), Some(" Enter to confirm · Esc to cancel"));
        assert!(lines.iter().any(|l| l.contains("Yes, I trust this folder")));
        // A dialog has no footer band: the footer is empty and nothing was taken from the content.
        assert!(footer(CLAUDE_DIALOG).is_empty());
    }

    #[test]
    fn lines_are_bounded_and_clipped() {
        let long = "x".repeat(300);
        let text = (0..30).map(|i| format!("{i} {long}")).collect::<Vec<_>>().join("\n");
        let (_, lines) = content_lines(&screen(&text), 5);
        assert_eq!(lines.len(), 5);
        assert!(lines.iter().all(|l| l.chars().count() <= 200));
    }

    #[test]
    fn footer_is_bounded_to_four_rows_of_at_most_200_chars() {
        let long = "x".repeat(300);
        let mut text = (0..30).map(|i| format!("{i} work line")).collect::<Vec<_>>().join("\n");
        // A footer band of six rows under the input-box rule: the bottom-most four survive, top to
        // bottom, each clipped to 200 chars.
        text.push_str(&format!("\n{}\n", "\u{2500}".repeat(100)));
        for i in 0..6 {
            text.push_str(&format!("\nfooter row {i} {long}"));
        }
        let n = text.lines().count();
        let f = footer_lines(&Screen::from_ansi_rows(&text, 400, n));
        assert_eq!(f.len(), MAX_FOOTER_LINES, "{f:?}");
        assert_eq!(f[0], format!("footer row 2 {}", "x".repeat(187)));
        assert!(f.last().unwrap().starts_with("footer row 5 "));
        assert!(f.iter().all(|l| l.chars().count() <= 200));
    }

    #[test]
    fn the_summary_carries_the_footer_which_the_tail_excludes() {
        let mut c = cfg();
        let mut f = facts(false);
        f.rows = 40;
        f.cols = 100;
        c.lines = 12;
        let mut t = Tracker::new(c, 0, 0);
        t.facts(f);
        t.frame(100, Source::Poll, PI);
        let v = t.summary(100, State::Still);
        let footer = v["footer"].as_array().expect("footer array");
        assert!(!footer.is_empty(), "{v}");
        assert!(footer.iter().any(|l| l.as_str().unwrap().contains("/tmp [")), "{footer:?}");
        assert!(!v["tail_line"].as_str().unwrap_or_default().contains("/tmp ["));
        assert!(!v["lines"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("/tmp [")), "{v}");
    }

    #[test]
    fn an_oversized_line_drops_older_lines_then_footer_and_never_the_tail_while_those_last() {
        let big = |n: usize| "x".repeat(n);
        // Older lines go first; footer entries are kept longer.
        let v: Value = serde_json::from_str(&fit(json!({
            "tail_line": big(80), "changes": [],
            "lines": [big(1800), big(1800), big(1800)],
            "footer": [big(300), big(300), big(300)],
        }))).unwrap();
        assert_eq!(v["lines"].as_array().unwrap().len(), 1, "{v}");
        assert_eq!(v["footer"].as_array().unwrap().len(), 3, "{v}");
        // With the lines gone, footer entries are dropped top-first while the tail_line stays intact.
        let v: Value = serde_json::from_str(&fit(json!({
            "tail_line": big(80), "changes": [], "lines": [],
            "footer": [big(1500), big(1500), big(1500)],
        }))).unwrap();
        assert_eq!(v["footer"].as_array().unwrap().len(), 2, "{v}");
        assert_eq!(v["footer"].as_array().unwrap()[0], json!(big(1500)));
        assert_eq!(v["tail_line"].as_str().unwrap(), big(80));
        // Last resort: the footer is emptied before the tail_line is clipped.
        let v: Value = serde_json::from_str(&fit(json!({
            "tail_line": big(4500), "changes": [], "lines": [big(1500)],
            "footer": [big(1500), big(1500)],
        }))).unwrap();
        assert!(v["footer"].as_array().unwrap().is_empty(), "{v}");
        assert!(v["tail_line"].as_str().unwrap().chars().count() <= 100, "{v}");
        assert!(v.to_string().len() <= MAX_LINE_BYTES);
    }

    // ---- tracker -------------------------------------------------------------------------

    fn cfg() -> Config {
        Config { session: "s".into(), pane: "terminal_5".into(), poll_ms: 2000, heartbeat_ms: 5000, lines: 12 }
    }

    fn facts(exited: bool) -> Facts {
        Facts { exited, rows: 10, cols: 40, command: Some("pi".into()), tab: "t".into(), tab_active: true, ..Default::default() }
    }

    fn page(progress: &str, clock: &str) -> String {
        format!("build log line one\nProgress: {progress}\nelapsed {clock}s\n\n\n\n\n\n\n")
    }

    fn tracker() -> Tracker {
        let mut t = Tracker::new(cfg(), 1_000_000, 0);
        t.facts(facts(false));
        t
    }

    fn last(lines: &[String]) -> Value {
        serde_json::from_str(lines.last().expect("a line")).unwrap()
    }

    #[test]
    fn first_frame_is_a_baseline_then_still_with_age() {
        let mut t = tracker();
        t.frame(100, Source::Poll, &page("46%", "1"));
        let l = last(&t.tick(100));
        assert_eq!(l["state"], "still");
        assert_eq!(l["source"], "poll");
        assert_eq!(l["still_ms"], 0);
        let l = last(&t.tick(1100).iter().chain(t.tick(5200).iter()).cloned().collect::<Vec<_>>());
        assert_eq!(l["still_ms"], 5100);
        assert_eq!(l["t_ms"], 1_005_200);
    }

    #[test]
    fn significant_change_is_moving_with_text_and_was_then_settles_to_still() {
        let mut t = tracker();
        t.frame(100, Source::Stream, &page("46%", "1"));
        t.tick(100);
        t.frame(1000, Source::Stream, &page("47%", "1"));
        assert!(t.tick(1000).is_empty() || t.tick(1050).is_empty());
        let out = t.tick(1300);
        let l = last(&out);
        assert_eq!(l["state"], "moving", "{l}");
        assert_eq!(l["source"], "stream");
        assert_eq!(l["changes"][0]["text"], "Progress: 47%");
        assert_eq!(l["changes"][0]["was"], "Progress: 46%");
        assert_eq!(l["changes"][0]["row"], 1);
        assert_eq!(l["tail_line"], "elapsed 1s");
        let out = t.tick(1300 + 2300);
        let l = last(&out);
        assert_eq!(l["state"], "still");
        assert_eq!(l["changes"].as_array().unwrap().len(), 0);
        assert!(l["still_ms"].as_u64().unwrap() >= 2000);
    }

    const SPIN: [&str; 4] = ["|", "/", "-", "\\"];

    #[test]
    fn a_stream_spinner_becomes_animating_not_moving() {
        let mut t = tracker();
        t.frame(0, Source::Stream, &page("46%", "0").replace("build log", &format!("{} build log", SPIN[0])));
        let mut last_state = String::new();
        let mut hz = Value::Null;
        for i in 1..=30u64 {
            let now = i * 300;
            t.frame(now, Source::Stream, &page("46%", "0").replace("build log", &format!("{} build log", SPIN[i as usize % 4])));
            for l in t.tick(now + 250) {
                let v: Value = serde_json::from_str(&l).unwrap();
                last_state = v["state"].as_str().unwrap().to_string();
                hz = v["animation_hz"].clone();
            }
        }
        assert_eq!(last_state, "animating", "hz {hz}");
        assert!(hz.as_f64().is_some_and(|h| h > 1.0), "{hz}");
        let v = t.summary(9250, t.state_at(9250));
        assert_eq!(v["animations"][0]["row"], 0);
    }

    #[test]
    fn a_fast_stream_counter_arrives_as_values_not_motion() {
        let mut t = tracker();
        t.frame(0, Source::Stream, &page("0%", "1"));
        t.tick(0);
        let mut texts: Vec<String> = Vec::new();
        for i in 1..=60u64 {
            let now = i * 100;
            t.frame(now, Source::Stream, &page(&format!("{i}%"), "1"));
            for l in t.tick(now + 50) {
                let v: Value = serde_json::from_str(&l).unwrap();
                texts.extend(v["changes"].as_array().unwrap().iter().map(|c| c["text"].as_str().unwrap().to_string()));
            }
        }
        for l in t.tick(6900) {
            let v: Value = serde_json::from_str(&l).unwrap();
            texts.extend(v["changes"].as_array().unwrap().iter().map(|c| c["text"].as_str().unwrap().to_string()));
        }
        assert!(texts.iter().any(|x| x == "Progress: 60%"), "{texts:?}");
        assert!(texts.len() >= 5, "{texts:?}");
        assert!(t.summary(6900, State::Moving)["animations"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_polled_spinner_is_animating_but_a_polled_counter_is_values() {
        let mut t = tracker();
        let mut c = tracker();
        for i in 0..10u64 {
            let now = i * 1500;
            t.frame(now, Source::Poll, &page("46%", "0").replace("build log", &format!("{} build log", SPIN[i as usize % 4])));
            c.frame(now, Source::Poll, &page(&format!("{}%", 40 + i), "0"));
            t.tick(now + 300);
            c.tick(now + 300);
        }
        assert_eq!(t.state_at(14_000), State::Animating);
        assert_eq!(c.state_at(14_000), State::Moving);
        let v = c.summary(14_000, State::Moving);
        assert!(v["animations"].as_array().unwrap().is_empty());
    }

    #[test]
    fn silence_is_blind_not_still() {
        let mut t = tracker();
        t.frame(0, Source::Poll, &page("1%", "1"));
        assert_eq!(last(&t.tick(0))["state"], "still");
        assert_eq!(t.state_at(4999), State::Still);
        let l = last(&t.tick(5000));
        assert_eq!(l["state"], "blind");
        assert_eq!(l["blind_ms"], 5000);
        // a frame ends blindness
        t.frame(6000, Source::Poll, &page("1%", "1"));
        let l = last(&t.tick(6000));
        assert_eq!(l["state"], "still");
        assert_eq!(l["blind_ms"], 0);
    }

    #[test]
    fn never_a_frame_is_blind_with_null_ages() {
        let mut t = tracker();
        // Silence is never still: with no frame at all the first summary is already blind.
        let l = last(&t.tick(100));
        assert_eq!(l["state"], "blind");
        assert_eq!(l["blind_ms"], 100);
        assert_eq!(l["source"], "none");
        let l = last(&t.tick(5200));
        assert_eq!(l["state"], "blind");
        assert!(l["still_ms"].is_null());
        assert!(l["last_frame_ms"].is_null());
        assert_eq!(l["source"], "none");
    }

    #[test]
    fn a_failed_dump_in_once_mode_is_blind_not_still() {
        // A tracker that never received a frame must not report stillness to the host.
        let mut t = tracker();
        let l = last(&[t.final_line(6000)]);
        assert_eq!(l["state"], "blind");
        assert_eq!(l["source"], "none");
        assert!(l["lines"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_polled_counter_with_repeating_digits_is_values_never_animation() {
        // A 10 Hz counter sampled at poll rate: its digit glyphs wrap around and repeat inside the
        // slow-animation window, which must not make the counter an animation (real check (c)).
        let mut t = tracker();
        let mut texts: Vec<String> = Vec::new();
        for i in 0..14u64 {
            let now = i * 1500;
            let pct = (i * 23) % 100;
            t.frame(now, Source::Poll, &page(&format!("{pct}%"), "0"));
            for l in t.tick(now + 400) {
                let v: Value = serde_json::from_str(&l).unwrap();
                texts.extend(v["changes"].as_array().unwrap().iter().map(|c| c["text"].as_str().unwrap().to_string()));
                assert!(v["animations"].as_array().unwrap().is_empty(), "{v}");
                assert!(v["animation_hz"].is_null(), "{v}");
            }
        }
        assert!(texts.iter().any(|x| x.starts_with("Progress: ")), "{texts:?}");
        assert_eq!(t.state_at(21_500), State::Moving);
        let v = t.summary(21_500, State::Moving);
        assert!(v["animations"].as_array().unwrap().is_empty(), "{v}");
        assert!(v["animation_hz"].is_null(), "{v}");
    }

    #[test]
    fn a_spinner_next_to_a_counter_splits_animation_from_values() {
        // Spinner on its own content row, counter on the next row, both changing every poll: the
        // spinner is an animation, the counter only successive values.
        let page_sc = |spin: &str, pct: &str| format!("{spin} working
Progress: {pct}






");
        let mut t = tracker();
        let mut texts: Vec<String> = Vec::new();
        for i in 0..14u64 {
            let now = i * 1500;
            let pct = format!("{}%", 40 + i);
            t.frame(now, Source::Poll, &page_sc(SPIN[i as usize % 4], &pct));
            for l in t.tick(now + 400) {
                let v: Value = serde_json::from_str(&l).unwrap();
                texts.extend(v["changes"].as_array().unwrap().iter().map(|c| c["text"].as_str().unwrap().to_string()));
                let anims = v["animations"].as_array().unwrap();
                assert!(anims.iter().all(|a| a["row"] == 0), "{v}");
            }
        }
        // The counter line arrives as values...
        assert!(texts.iter().any(|x| x.starts_with("Progress: ")), "{texts:?}");
        // ...and the spinner is an ongoing animation at the end, on the spinner's row only.
        let v = t.summary(21_500, t.state_at(21_500));
        let anims = v["animations"].as_array().unwrap();
        assert!(!anims.is_empty(), "{v}");
        assert!(anims.iter().all(|a| a["row"] == 0), "{v}");
    }

    #[test]
    fn blind_threshold_scales_with_poll() {
        let mut c = cfg();
        c.poll_ms = 4000;
        let mut t = Tracker::new(c, 0, 0);
        t.frame(0, Source::Poll, &page("1%", "1"));
        t.tick(0);
        assert_eq!(last(&t.tick(7999))["state"], "still");
        assert_eq!(last(&t.tick(8000))["state"], "blind");
    }

    #[test]
    fn exited_and_gone() {
        let mut t = tracker();
        t.frame(0, Source::Poll, &page("1%", "1"));
        t.tick(0);
        let mut f = facts(true);
        f.exit_status = Some(3);
        t.facts(f);
        let l = last(&t.tick(100));
        assert_eq!(l["state"], "exited");
        assert_eq!(l["pane_facts"]["exit_status"], 3);
        t.mark_gone();
        let l = last(&t.tick(200));
        assert_eq!(l["state"], "gone");
        assert!(t.done);
        assert!(t.tick(300).is_empty());
    }

    #[test]
    fn heartbeat_every_interval_and_not_before() {
        let mut t = tracker();
        t.frame(0, Source::Poll, &page("1%", "1"));
        assert_eq!(t.tick(0).len(), 1);
        assert!(t.tick(1000).is_empty());
        t.frame(2000, Source::Poll, &page("1%", "1"));
        assert!(t.tick(4900).is_empty());
        assert_eq!(t.tick(5000).len(), 1);
    }

    #[test]
    fn typing_in_the_footer_input_is_not_movement() {
        let mut t = Tracker::new(cfg(), 0, 0);
        let mut f = facts(false);
        f.rows = 12;
        f.cols = 100;
        t.facts(f);
        let base = |draft: &str| format!("work done\n\n\n\n\n\n\n{}\n❯ {draft}\n{}\n status\n\n", "─".repeat(100), "─".repeat(100));
        t.frame(0, Source::Poll, &base(""));
        t.tick(0);
        t.frame(1000, Source::Stream, &base("hello"));
        assert!(t.tick(1300).is_empty());
        assert_eq!(t.state_at(1300), State::Still);
    }

    #[test]
    fn summary_lines_obey_the_size_bound() {
        let mut t = Tracker::new(cfg(), 0, 0);
        let mut f = facts(false);
        f.rows = 30;
        f.cols = 100;
        f.title = "t".repeat(500);
        t.facts(f);
        let wide = |c: char| (0..30).map(|i| format!("{i:02} {}", c.to_string().repeat(120))).collect::<Vec<_>>().join("\n");
        t.frame(0, Source::Poll, &wide('a'));
        t.tick(0);
        t.frame(1000, Source::Stream, &wide('b'));
        for l in t.tick(1300) {
            assert!(l.len() <= MAX_LINE_BYTES, "{}", l.len());
            let v: Value = serde_json::from_str(&l).unwrap();
            assert_eq!(v["v"], 1);
        }
        let big = fit(json!({"changes": (0..8).map(|i| json!({"row": i, "text": "é".repeat(200), "was": "é".repeat(200)})).collect::<Vec<_>>(), "lines": vec!["é".repeat(200); 12], "tail_line": "é".repeat(200), "pane_facts": {"title": "x".repeat(900)}}));
        assert!(big.len() <= MAX_LINE_BYTES, "{}", big.len());
    }

    #[test]
    fn facts_parse_tab_activity_exit_status_and_missing_pane() {
        let panes = r#"[{"id":5,"is_plugin":false,"is_suppressed":false,"title":"x","exited":true,"exit_status":3,"pane_content_columns":80,"pane_content_rows":20,"cursor_coordinates_in_pane":[2,7],"terminal_command":"pi","tab_id":4,"tab_name":"dir:x"},
                          {"id":6,"is_plugin":false,"is_suppressed":true,"title":"stacked","exited":false,"pane_content_columns":80,"pane_content_rows":20,"cursor_coordinates_in_pane":[0,0],"terminal_command":"sh","tab_id":4,"tab_name":"dir:x"}]"#;
        let tabs = r#"[{"tab_id":3,"active":true},{"tab_id":4,"active":false}]"#;
        let f = parse_facts(panes, Some(tabs), "terminal_5").unwrap().unwrap();
        assert!(f.exited && !f.tab_active && !f.suppressed);
        assert_eq!(f.exit_status, Some(3));
        assert_eq!(f.cursor, Some((7, 2)));
        // A suppressed pane (collapsed in a stack) is still found, marked suppressed, not gone.
        let s = parse_facts(panes, Some(tabs), "terminal_6").unwrap().unwrap();
        assert!(s.suppressed && !s.exited);
        assert!(parse_facts(panes, Some(tabs), "terminal_7").unwrap().is_none());
        let active = parse_facts(panes, Some(r#"[{"tab_id":4,"active":true}]"#), "5").unwrap().unwrap();
        assert!(active.tab_active);
    }

    #[test]
    fn hz_is_parsed_from_motion_text() {
        assert_eq!(parse_hz("motion r39 c0 ongoing animation at 1.5 Hz"), Some(1.5));
        assert_eq!(parse_hz("motion r39 c0 ongoing animation"), None);
    }
}

