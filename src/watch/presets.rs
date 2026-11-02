//! Native Rust slot presets inspired by the winning contest algorithms:
//! - `separate=recurrence`: per-cell recurrence/spinner filtering (`n=3`, `window_ms=2000`)
//! - `decide=quiet`: quiet-window settlement with 200 ms rate floor (5 Hz ceiling) and 5 s cap
//! - `refresh=cadence`: periodic / count / density (>50%) keyframe refresh
//! - `compose=objects`: object-aware composition with cell-based coverage repair
//! - `rank=state-priority`: state-prioritized item ranking within byte budget

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use serde_json::{json, Map, Value};

use crate::look;
use crate::screen::{Cell, Screen};
use crate::shapes::{Obj, Zones};
use crate::watch::engine::{cells_to_rects, sig, Item, Rect, Transient, CAP_NS};
use crate::watch::null;

/// Merge a set of `(row, col)` cells horizontally, then merge identical column spans on consecutive rows.
pub fn merge_2d_rects(cells: &BTreeSet<(usize, usize)>) -> Vec<Rect> {
    let mut by_row: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &(r, c) in cells {
        by_row.entry(r).or_default().push(c);
    }
    let mut result: Vec<Rect> = Vec::new();
    let mut prev: HashMap<(usize, usize), usize> = HashMap::new();
    for (r, cols) in by_row {
        let mut spans = Vec::new();
        let mut start = cols[0];
        let mut end = cols[0];
        for &c in &cols[1..] {
            if c == end + 1 {
                end = c;
            } else {
                spans.push((start, end));
                start = c;
                end = c;
            }
        }
        spans.push((start, end));
        let mut cur = HashMap::new();
        for (s, e) in spans {
            if let Some(&idx) = prev.get(&(s, e)) {
                if result[idx][2] == r - 1 {
                    result[idx][2] = r;
                    cur.insert((s, e), idx);
                    continue;
                }
            }
            let idx = result.len();
            result.push([r, s, r, e]);
            cur.insert((s, e), idx);
        }
        prev = cur;
    }
    result
}

/// Built-in `separate=recurrence`: filters high-frequency recurring cell states (spinners, clocks).
#[derive(Clone, Debug)]
pub struct RecurrenceState {
    pub n: usize,
    pub window_ns: u64,
    previous: Option<Screen>,
    history: HashMap<(usize, usize), VecDeque<(u64, Cell)>>,
}

impl Default for RecurrenceState {
    fn default() -> Self {
        Self {
            n: 3,
            window_ns: 2_000_000_000,
            previous: None,
            history: HashMap::new(),
        }
    }
}

impl RecurrenceState {
    pub fn from_params(params: &Map<String, Value>) -> Self {
        let n = params.get("n").and_then(Value::as_u64).unwrap_or(3).max(2) as usize;
        let window_ms = params.get("window_ms").and_then(Value::as_u64).unwrap_or(2000).max(1);
        Self {
            n,
            window_ns: window_ms * 1_000_000,
            previous: None,
            history: HashMap::new(),
        }
    }

    pub fn reset(&mut self) {
        self.previous = None;
        self.history.clear();
    }

    pub fn prime(&mut self, screen: &Screen) {
        self.previous = Some(screen.clone());
        self.history.clear();
    }

    pub fn separate(&mut self, t: u64, screen: &Screen, changed: &BTreeSet<(usize, usize)>) -> (BTreeSet<(usize, usize)>, Vec<Value>) {
        let cutoff = t.saturating_sub(self.window_ns);
        self.history.retain(|_, events| {
            while events.front().is_some_and(|(ev_t, _)| *ev_t <= cutoff) {
                events.pop_front();
            }
            !events.is_empty()
        });

        let mut suppressed_meta: HashMap<(usize, usize), (usize, u64)> = HashMap::new();
        if let Some(prev) = &self.previous {
            for r in 0..screen.rows.min(prev.rows) {
                for c in 0..screen.cols.min(prev.cols) {
                    let old = sig(prev.at(r, c));
                    let new = sig(screen.at(r, c));
                    if old == new {
                        continue;
                    }
                    let events = self.history.entry((r, c)).or_default();
                    let recurs = events.iter().any(|(_, st)| *st == new);
                    events.push_back((t, old));
                    if changed.contains(&(r, c)) && recurs && events.len() >= self.n {
                        let since_t = events.front().map(|(ts, _)| *ts).unwrap_or(t);
                        suppressed_meta.insert((r, c), (events.len(), since_t));
                    }
                }
            }
        }
        self.previous = Some(screen.clone());

        let suppressed_cells: BTreeSet<(usize, usize)> = suppressed_meta.keys().copied().collect();
        let significant: BTreeSet<(usize, usize)> = changed.difference(&suppressed_cells).copied().collect();
        let sup_rects = merge_2d_rects(&suppressed_cells);
        let mut animations = Vec::new();
        for rect in sup_rects {
            let [r0, c0, r1, c1] = rect;
            let mut total_count = 0usize;
            let mut min_since = u64::MAX;
            let mut cell_count = 0usize;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    if let Some(&(cnt, since)) = suppressed_meta.get(&(r, c)) {
                        total_count += cnt;
                        min_since = min_since.min(since);
                        cell_count += 1;
                    }
                }
            }
            let rate_hz = if cell_count > 0 && self.window_ns > 0 {
                (total_count as f64 * 1_000_000_000.0) / (cell_count as f64 * self.window_ns as f64)
            } else {
                0.0
            };
            animations.push(json!({
                "rect": rect,
                "rate_hz": rate_hz,
                "since_t": if min_since == u64::MAX { t } else { min_since },
            }));
        }
        (significant, animations)
    }
}

/// Built-in `decide=quiet`: quiet window + 200 ms rate floor (5 Hz ceiling) + 5 s cap.
pub fn decide_quiet(
    params: &Map<String, Value>,
    t: u64,
    baseline_t: u64,
    min_delivery_ms: u64,
    pending_cells: usize,
    pending_transients: usize,
    first_t: Option<u64>,
    last_t: Option<u64>,
    animations_changed: bool,
) -> Value {
    if !(pending_cells > 0 || pending_transients > 0 || animations_changed) {
        return json!({"type": "hold", "wake_t": null});
    }
    let quiet_ms = params.get("quiet_ms").and_then(Value::as_u64).unwrap_or(200);
    let cap_ms = params.get("cap_ms").and_then(Value::as_u64).unwrap_or(0);
    let floor_ns = min_delivery_ms * 1_000_000;

    let quiet_t = last_t.unwrap_or(baseline_t) + quiet_ms * 1_000_000;
    let cap_info = first_t.map(|first| {
        let mut ct = first + CAP_NS - 1;
        let mut reason = "protocol cap 5000 ms".to_string();
        if cap_ms > 0 && first + cap_ms * 1_000_000 < ct {
            ct = first + cap_ms * 1_000_000;
            reason = format!("cap {cap_ms} ms");
        }
        (ct, reason)
    });

    let deadline = cap_info.as_ref().map_or(quiet_t, |(ct, _)| quiet_t.min(*ct));
    let wake_t = (baseline_t + floor_ns).max(deadline);
    if t < wake_t {
        return json!({"type": "hold", "wake_t": wake_t});
    }
    if let Some((ct, reason)) = cap_info {
        if t >= ct {
            return json!({"type": "deliver", "settled": false, "reason": reason});
        }
    }
    json!({"type": "deliver", "settled": true, "reason": format!("quiet {quiet_ms} ms")})
}

/// Built-in `refresh=cadence`: keyframe every `period_ms` (default 5000 ms), `every_n` diffs, or >50% changed cells.
pub fn refresh_cadence(
    params: &Map<String, Value>,
    since_keyframe_ns: u64,
    deliveries_since_keyframe: usize,
    changed_cells: usize,
    total_cells: usize,
) -> bool {
    let period_ms = params.get("period_ms").and_then(Value::as_u64).unwrap_or(5000);
    let every_n = params.get("every_n").and_then(Value::as_u64).unwrap_or(25) as usize;
    let max_density_pct = params.get("max_density_pct").and_then(Value::as_u64).unwrap_or(50) as usize;

    let by_time = period_ms > 0 && since_keyframe_ns >= period_ms * 1_000_000;
    let by_count = every_n > 0 && deliveries_since_keyframe >= every_n;
    let by_density = max_density_pct > 0 && total_cells > 0 && changed_cells * 100 > total_cells * max_density_pct;
    by_time || by_count || by_density
}

fn is_exempt(ch: &str) -> bool {
    ch.chars().next().is_some_and(|c| ('\u{2500}'..='\u{259F}').contains(&c))
}

fn sanitize_text(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect()
}

fn coords(r: &Rect) -> String {
    let rows = if r[0] == r[2] { format!("r{}", r[0]) } else { format!("r{}-{}", r[0], r[2]) };
    let cols = if r[1] == r[3] { format!("c{}", r[1]) } else { format!("c{}-{}", r[1], r[3]) };
    format!("{rows} {cols}")
}

/// Built-in `compose=objects`: object-aware composition for keyframes and diffs.
pub fn compose_objects(
    keyframe: bool,
    budget_bytes: u64,
    baseline: Option<&Screen>,
    current: &Screen,
    significant: &[Rect],
    transients: &[Transient],
    animations: &[Value],
) -> Vec<Item> {
    let zones = Zones::new(3, 4, current.rows.max(1), current.cols.max(1));
    let objs = look::screen_objects(current, &zones);

    if keyframe || baseline.is_none() {
        let mut items = compose_keyframe_objects(current, &objs);
        let total_bytes: usize = items.iter().map(|i| i.text.len() + 1).sum();
        if total_bytes > budget_bytes as usize || crate::watch::engine::check_keyframe(current, &items).is_err() {
            items = null::compose(current);
        }
        items.extend(compose_transient_items(transients));
        items.extend(compose_motion_items(animations, current));
        return items;
    }

    let base = baseline.unwrap();
    let mut items = Vec::new();
    let changed_cells: BTreeSet<(usize, usize)> = significant
        .iter()
        .flat_map(|r| (r[0]..=r[2]).flat_map(move |row| (r[1]..=r[3]).map(move |col| (row, col))))
        .collect();

    // Group changed cells by intersecting 1-row objects or row-wise spans.
    let mut covered: BTreeSet<(usize, usize)> = BTreeSet::new();
    for o in &objs {
        let [r0, c0, r1, c1] = o.cells;
        if r0 == r1 && (c0..=c1).any(|c| changed_cells.contains(&(r0, c))) {
            for c in c0..=c1 {
                covered.insert((r0, c));
            }
            let now_txt = sanitize_text(current.text(r0, c0, c1).trim());
            let was_txt = if r0 < base.rows && c1 < base.cols {
                sanitize_text(base.text(r0, c0, c1).trim())
            } else {
                String::new()
            };
            let text = if now_txt.is_empty() && !was_txt.is_empty() {
                format!("gone {} {} {:?} (now blank)", o.kind.as_str(), coords(&o.cells), was_txt)
            } else if was_txt.is_empty() || was_txt == now_txt {
                format!("current #{} {} {} {:?}", o.id, o.kind.as_str(), coords(&o.cells), now_txt)
            } else {
                format!("current #{} {} {} {:?}; baseline {:?}", o.id, o.kind.as_str(), coords(&o.cells), now_txt, was_txt)
            };
            let state = if now_txt.is_empty() && !was_txt.is_empty() { "gone" } else { "current" };
            if text.len() <= 1900 {
                items.push(Item { text, rect: Some(o.cells), state: state.into() });
            }
        }
    }

    let rem: BTreeSet<(usize, usize)> = changed_cells.difference(&covered).copied().collect();
    for rect in cells_to_rects(&rem) {
        let [r0, c0, _r1, c1] = rect;
        let now_txt = sanitize_text(current.text(r0, c0, c1).trim());
        let was_txt = if r0 < base.rows && c1 < base.cols {
            sanitize_text(base.text(r0, c0, c1).trim())
        } else {
            String::new()
        };
        let (state, text) = if now_txt.is_empty() && !was_txt.is_empty() {
            ("gone", format!("gone cells {} {:?} (now blank)", coords(&rect), was_txt))
        } else if !was_txt.is_empty() && was_txt != now_txt {
            ("current", format!("current cells {} {:?}; baseline {:?}", coords(&rect), now_txt, was_txt))
        } else {
            ("current", format!("current cells {} {:?}", coords(&rect), now_txt))
        };
        if text.len() <= 1900 {
            items.push(Item { text, rect: Some(rect), state: state.into() });
        }
    }

    items.extend(compose_transient_items(transients));
    items.extend(compose_motion_items(animations, current));
    items
}

fn compose_keyframe_objects(screen: &Screen, objs: &[Obj]) -> Vec<Item> {
    // Emit one current item per non-blank row, enriched with object annotations on that row,
    // which satisfies spec 6.5 (every non-blank run is inside its smallest current item and appears in its text).
    let mut items = Vec::new();
    for r in 0..screen.rows {
        let raw = screen.text(r, 0, screen.cols.saturating_sub(1));
        let trimmed = raw.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        // Check if non-exempt runs exist on this row.
        let mut c = 0;
        let mut first_non_blank = None;
        let mut last_non_blank = 0;
        while c < screen.cols {
            let ch = screen.at(r, c).ch.as_str();
            if !ch.is_empty() && ch != " " && screen.at(r, c).width > 0 {
                first_non_blank.get_or_insert(c);
                last_non_blank = c;
            }
            c += 1;
        }
        let Some(c0) = first_non_blank else { continue };
        let c1 = last_non_blank;
        let row_objs: Vec<String> = objs
            .iter()
            .filter(|o| o.cells[0] == r && o.cells[2] == r && !is_exempt(o.text.as_deref().unwrap_or("")))
            .take(4)
            .map(|o| format!("#{} {}", o.id, o.kind.as_str()))
            .collect();
        let prefix = if row_objs.is_empty() {
            format!("r{r} c{c0}-{c1}: ")
        } else {
            format!("r{r} c{c0}-{c1} [{}]: ", row_objs.join(", "))
        };
        let slice = sanitize_text(&screen.text(r, c0, c1));
        let full = format!("{prefix}{slice}");
        let text = if full.len() <= 1950 { full } else { slice.chars().take(1950).collect() };
        items.push(Item {
            text,
            rect: Some([r, c0, r, c1]),
            state: "current".into(),
        });
    }
    items
}

fn compose_transient_items(transients: &[Transient]) -> Vec<Item> {
    transients
        .iter()
        .take(32)
        .map(|tr| {
            let dur_ms = tr.to_t.saturating_sub(tr.from_t) / 1_000_000;
            let txt = sanitize_text(&tr.text);
            Item {
                text: format!("transient {} {:?} ({dur_ms} ms)", coords(&tr.rect), txt).chars().take(1900).collect(),
                rect: Some(tr.rect),
                state: "transient".into(),
            }
        })
        .collect()
}

fn compose_motion_items(animations: &[Value], screen: &Screen) -> Vec<Item> {
    let mut out = Vec::new();
    for a in animations {
        let Some(arr) = a.get("rect").and_then(Value::as_array) else { continue };
        if arr.len() != 4 {
            continue;
        }
        let rect = [
            arr[0].as_u64().unwrap_or(0) as usize,
            arr[1].as_u64().unwrap_or(0) as usize,
            arr[2].as_u64().unwrap_or(0) as usize,
            arr[3].as_u64().unwrap_or(0) as usize,
        ];
        if rect[2] >= screen.rows || rect[3] >= screen.cols {
            continue;
        }
        let rate = a.get("rate_hz").and_then(Value::as_f64).map(|h| format!(" at {h:.1} Hz")).unwrap_or_default();
        out.push(Item {
            text: format!("motion {} ongoing animation{rate}", coords(&rect)),
            rect: Some(rect),
            state: "motion".into(),
        });
    }
    out
}

/// Built-in `rank=state-priority`: mandatory `current` items on keyframes, then priority order within budget.
pub fn rank_state_priority(params: &Map<String, Value>, items: &[Item], keyframe: bool, budget: u64) -> Vec<usize> {
    let stop_on_nonfit = params.get("stop_on_nonfit").and_then(Value::as_bool).unwrap_or(false);
    let mut keep = Vec::new();
    let mut used = 0u64;

    if keyframe {
        for (idx, it) in items.iter().enumerate() {
            if it.state == "current" {
                let cost = it.text.len() as u64 + u64::from(!keep.is_empty());
                if used + cost <= budget {
                    used += cost;
                    keep.push(idx);
                }
            }
        }
    }

    let order: &[&str] = if keyframe {
        &["other", "transient", "gone", "motion"]
    } else {
        &["other", "transient", "gone", "current", "motion"]
    };

    for &state in order {
        for (idx, it) in items.iter().enumerate() {
            if it.state != state {
                continue;
            }
            let cost = it.text.len() as u64 + u64::from(!keep.is_empty());
            if used + cost <= budget {
                used += cost;
                keep.push(idx);
            } else if stop_on_nonfit {
                return keep;
            }
        }
    }
    keep
}
