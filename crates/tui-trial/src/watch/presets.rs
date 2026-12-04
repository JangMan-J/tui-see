//! Native Rust slot presets inspired by the winning contest algorithms:
//! - `separate=recurrence`: per-cell recurrence/spinner filtering (`n=3`, `window_ms=2000`)
//! - `separate=looping`: word-expanded, predecessor-keyed change-set loops (default; keeps counter values)
//! - `decide=adaptive`: burst-adaptive quiet/cap windows (default)
//! - `decide=quiet`: quiet-window settlement with 200 ms rate floor (5 Hz ceiling) and 5 s cap
//! - `refresh=cadence`: periodic / count / density (>50%) keyframe refresh
//! - `compose=objects`: object-aware composition with cell-based coverage repair
//! - `rank=state-priority`: state-prioritized item ranking within byte budget

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use serde_json::{json, Map, Value};

use tui_see::look;
use tui_see::screen::{Cell, Screen};
use tui_see::shapes::{Obj, Zones};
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


/// Style tuple used for comparing effective styles.
type StyleKey = ([u8; 3], [u8; 3], bool, bool, bool);

fn style_key(c: &Cell) -> StyleKey {
    ([c.fg.0, c.fg.1, c.fg.2], [c.bg.0, c.bg.1, c.bg.2], c.bold, c.dim, c.underline)
}

/// A blank cell (not the right half of a wide character).
fn is_space(c: &Cell) -> bool {
    c.ch == " " || (c.ch.is_empty() && c.width != 0)
}

fn glyph_of(c: &Cell) -> String {
    if is_space(c) { " ".to_string() } else { c.ch.clone() }
}

type Part = (usize, usize, usize, Vec<String>, Vec<StyleKey>);
type ChangeSet = std::rc::Rc<BTreeSet<Part>>;
type LoopKey = (BTreeSet<Option<ChangeSet>>, ChangeSet);

/// Group sorted cells into per-row runs of adjacent columns.
pub fn row_runs<'a>(cells: impl IntoIterator<Item = &'a (usize, usize)>) -> Vec<Rect> {
    let mut sorted: Vec<(usize, usize)> = cells.into_iter().copied().collect();
    sorted.sort_unstable();
    let mut out: Vec<Rect> = Vec::new();
    for (r, c) in sorted {
        match out.last_mut() {
            Some(l) if l[0] == r && l[3] + 1 == c => l[3] = c,
            Some(l) if l[0] == r && l[3] == c => {}
            _ => out.push([r, c, r, c]),
        }
    }
    out
}

/// Built-in `separate=looping` (port of entrants/separate/looping): changed cells are grouped into
/// word-expanded, 8-adjacent regions; a region is suppressed when its (predecessor change sets,
/// change set) key was already produced inside `window_ms`. A counter that shows new values stays
/// significant; a spinner or clock that repeats the same change sets is suppressed.
#[derive(Clone, Debug)]
pub struct LoopingState {
    pub window_ns: u64,
    history: VecDeque<(u64, Vec<LoopKey>)>,
    seen: BTreeMap<LoopKey, u64>,
    looping: HashMap<(usize, usize), (u64, u64)>,
    change_t: HashMap<(usize, usize), VecDeque<u64>>,
    last_key: HashMap<(usize, usize), ChangeSet>,
}

impl LoopingState {
    pub fn from_params(params: &Map<String, Value>) -> Self {
        let window_ms = params.get("window_ms").and_then(Value::as_u64).unwrap_or(2000).max(1);
        Self { window_ns: window_ms * 1_000_000, history: VecDeque::new(), seen: BTreeMap::new(), looping: HashMap::new(), change_t: HashMap::new(), last_key: HashMap::new() }
    }

    pub fn reset(&mut self) {
        self.history.clear();
        self.seen.clear();
        self.looping.clear();
        self.change_t.clear();
        self.last_key.clear();
    }

    fn prune(&mut self, t: u64) {
        let lo = t.saturating_sub(self.window_ns);
        while self.history.front().is_some_and(|(ht, _)| *ht < lo) {
            let (old_t, keys) = self.history.pop_front().unwrap();
            for k in keys {
                if self.seen.get(&k) == Some(&old_t) {
                    self.seen.remove(&k);
                }
            }
        }
        self.looping.retain(|_, (_, last)| *last >= lo);
        self.change_t.retain(|_, q| q.back().is_some_and(|b| *b >= lo));
    }

    pub fn separate(&mut self, t: u64, screen: &Screen, changed: &BTreeSet<(usize, usize)>) -> (BTreeSet<(usize, usize)>, Vec<Value>) {
        self.prune(t);
        let cols = screen.cols;
        let mut changed_cols: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for &(r, c) in changed {
            if r < screen.rows && c < cols {
                changed_cols.entry(r).or_default().insert(c);
            }
        }

        // Segments: per row, changed cells joined by horizontal adjacency or a shared word.
        struct Seg { row: usize, members: Vec<usize>, hi: usize, lo: usize }
        let mut segs: Vec<Seg> = Vec::new();
        let mut row_index: HashMap<usize, HashMap<usize, usize>> = HashMap::new();
        for (&r, cs) in &changed_cols {
            let index = row_index.entry(r).or_default();
            let mut cur: Option<usize> = None;
            for &c in cs {
                let (a, b) = if is_space(screen.at(r, c)) {
                    (c, c)
                } else {
                    let mut a = c;
                    while a > 0 && !is_space(screen.at(r, a - 1)) { a -= 1; }
                    let mut b = c;
                    while b + 1 < cols && !is_space(screen.at(r, b + 1)) { b += 1; }
                    (a, b)
                };
                match cur {
                    Some(i) if c <= segs[i].hi || c == *segs[i].members.last().unwrap() + 1 => {
                        segs[i].members.push(c);
                        segs[i].hi = segs[i].hi.max(b);
                    }
                    _ => {
                        segs.push(Seg { row: r, members: vec![c], lo: a, hi: b });
                        cur = Some(segs.len() - 1);
                    }
                }
                index.insert(c, cur.unwrap());
            }
        }

        // Regions: segments joined when member cells on adjacent rows are 8-adjacent.
        let mut parent: Vec<usize> = (0..segs.len()).collect();
        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }
        for (i, seg) in segs.iter().enumerate() {
            let r = seg.row;
            if r == 0 { continue; }
            let Some(above) = row_index.get(&(r - 1)) else { continue };
            for &c in &seg.members {
                for cc in [c.wrapping_sub(1), c, c + 1] {
                    if let Some(&j) = above.get(&cc) {
                        let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                        if a != b {
                            parent[a.max(b)] = a.min(b);
                        }
                    }
                }
            }
        }
        let mut regions: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in 0..segs.len() {
            let root = find(&mut parent, i);
            regions.entry(root).or_default().push(i);
        }

        let mut significant: Vec<(usize, usize)> = Vec::new();
        let mut suppressed: Vec<(usize, usize)> = Vec::new();
        let mut keys: Vec<LoopKey> = Vec::new();
        let mut cell_sets: Vec<(Vec<(usize, usize)>, ChangeSet)> = Vec::new();
        for ids in regions.values() {
            let mut runs: Vec<[usize; 3]> = Vec::new();
            for &i in ids {
                let s = &segs[i];
                match runs.last_mut() {
                    Some(l) if l[0] == s.row && l[2] + 1 == s.lo => l[2] = s.hi,
                    _ => runs.push([s.row, s.lo, s.hi]),
                }
            }
            let parts: BTreeSet<Part> = runs
                .iter()
                .map(|&[r, lo, hi]| {
                    let cells: Vec<&Cell> = (lo..=hi).map(|c| screen.at(r, c)).collect();
                    (r, lo, hi, cells.iter().map(|c| glyph_of(c)).collect(), cells.iter().map(|c| style_key(c)).collect())
                })
                .collect();
            let cset: ChangeSet = std::rc::Rc::new(parts);
            let members: Vec<(usize, usize)> = ids.iter().flat_map(|&i| { let sg = &segs[i]; sg.members.iter().map(move |&c| (sg.row, c)) }).collect();
            let preds: BTreeSet<Option<ChangeSet>> = members.iter().map(|m| self.last_key.get(m).cloned()).collect();
            let key: LoopKey = (preds, cset.clone());
            if self.seen.contains_key(&key) {
                suppressed.extend(&members);
            } else {
                significant.extend(&members);
            }
            keys.push(key);
            cell_sets.push((members, cset));
        }
        for (members, cset) in cell_sets {
            for m in members {
                self.last_key.insert(m, cset.clone());
            }
        }
        for k in &keys {
            self.seen.insert(k.clone(), t);
        }
        self.history.push_back((t, keys));

        let lo_t = t.saturating_sub(self.window_ns);
        for (&r, cs) in &changed_cols {
            for &c in cs {
                let q = self.change_t.entry((r, c)).or_default();
                q.push_back(t);
                while q.front().is_some_and(|f| *f < lo_t) {
                    q.pop_front();
                }
            }
        }
        for cell in &significant {
            self.looping.remove(cell);
        }
        for cell in &suppressed {
            self.looping.entry(*cell).and_modify(|e| e.1 = t).or_insert((t, t));
        }

        let mut animations = Vec::new();
        let loop_cells: Vec<(usize, usize)> = self.looping.keys().copied().collect();
        for run in row_runs(&loop_cells) {
            let [r, c0, _, c1] = run;
            let mut since = u64::MAX;
            let mut times: BTreeSet<u64> = BTreeSet::new();
            for c in c0..=c1 {
                if let Some(e) = self.looping.get(&(r, c)) {
                    since = since.min(e.0);
                }
                if let Some(q) = self.change_t.get(&(r, c)) {
                    times.extend(q.iter().filter(|u| **u >= lo_t));
                }
            }
            let rate = if times.len() >= 2 && times.last() > times.first() {
                let span = (times.last().unwrap() - times.first().unwrap()) as f64;
                Some(((times.len() - 1) as f64 * 1e9 / span * 1000.0).round() / 1000.0)
            } else {
                None
            };
            animations.push(json!({"rect": run, "rate_hz": rate, "since_t": since}));
        }
        let sig_set: BTreeSet<(usize, usize)> = significant.into_iter().collect();
        (sig_set, animations)
    }
}

/// Inputs for `decide=adaptive`.
pub struct AdaptiveInput<'a> {
    pub t: u64,
    pub baseline_t: u64,
    pub deliveries: usize,
    pub min_delivery_ms: u64,
    pub pending_cells: usize,
    pub pending_transients: usize,
    pub first_t: Option<u64>,
    pub last_t: Option<u64>,
    pub recent_frames: &'a VecDeque<u64>,
    pub animations: &'a [Value],
    pub animations_changed: bool,
}

/// Ceiling on the effective cap window: stays inside the harness's 5 s cap with 500 ms to spare.
const ADAPTIVE_CAP_CEILING_NS: i64 = 4_500_000_000;

/// Built-in `decide=adaptive` (port of entrants/decide/adaptive): quiet/cap windows double for each
/// consecutive frame interval shorter than `fast_ms`; only an animation that LEFT the list counts as
/// deliverable activity.
#[derive(Clone, Debug, Default)]
pub struct AdaptiveState {
    epoch: Option<(u64, usize)>,
    prev_anims: Option<BTreeSet<Vec<i64>>>,
    anim_first_t: Option<i64>,
    anim_last_t: Option<i64>,
}

impl AdaptiveState {
    pub fn reset(&mut self) {
        self.epoch = None;
        self.anim_first_t = None;
        self.anim_last_t = None;
    }

    pub fn decide(&mut self, params: &Map<String, Value>, i: &AdaptiveInput) -> Value {
        const MS: i64 = 1_000_000;
        let p = |k: &str| params.get(k).and_then(Value::as_i64);
        let quiet_ns = p("quiet_ms").unwrap_or(200).clamp(0, 5_000) * MS;
        let cap_ns = p("cap_ms").unwrap_or(1_000).clamp(10, 5_000) * MS;
        let fast_ns = p("fast_ms").unwrap_or(50).clamp(1, 1_000) * MS;
        let floor_ns = i.min_delivery_ms as i64 * MS;
        let t = i.t as i64;
        let baseline_t = i.baseline_t as i64;
        let windows = |n: u32| (quiet_ns.saturating_mul(1i64 << n), cap_ns.saturating_mul(1i64 << n).min(ADAPTIVE_CAP_CEILING_NS));
        let hold = |w: i64| json!({"type": "hold", "wake_t": w});

        let anims: BTreeSet<Vec<i64>> = i
            .animations
            .iter()
            .filter_map(|a| a.get("rect")?.as_array().map(|r| r.iter().filter_map(Value::as_i64).collect()))
            .collect();
        let epoch = (i.baseline_t, i.deliveries);
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.anim_first_t = None;
            self.anim_last_t = None;
        }
        if i.animations_changed {
            let stopped = self.prev_anims.as_ref().is_some_and(|p| p.iter().any(|r| !anims.contains(r)));
            if stopped {
                self.anim_first_t.get_or_insert(t);
                self.anim_last_t = Some(t);
            }
        } else {
            self.anim_first_t = None;
            self.anim_last_t = None;
        }
        self.prev_anims = Some(anims);

        if !(i.pending_cells > 0 || i.pending_transients > 0 || self.anim_first_t.is_some()) {
            return json!({"type": "hold", "wake_t": null});
        }
        let start = [i.first_t.map(|v| v as i64), self.anim_first_t].into_iter().flatten().min().unwrap_or(t);
        let last = [i.last_t.map(|v| v as i64), self.anim_last_t].into_iter().flatten().max().unwrap_or(t);

        let frames: Vec<i64> = i.recent_frames.iter().map(|v| *v as i64).collect();
        let last_frame = frames.last().copied();
        let n: u32 = match last_frame {
            None => 0,
            Some(lf) if t - lf >= fast_ns => 0,
            Some(_) => (frames.windows(2).rev().take_while(|w| w[1] - w[0] < fast_ns).count() as u32).min(32),
        };
        let (quiet, cap) = windows(n);
        let quiet_hit = t - last >= quiet;
        let cap_hit = t - start >= cap;
        let floor = baseline_t.saturating_add(floor_ns);
        if quiet_hit || cap_hit {
            if t < floor {
                return hold(floor.max(t + 1));
            }
            let scale = if n > 0 { format!(", x{} (frames <{} ms apart)", 1u64 << n.min(62), fast_ns / MS) } else { String::new() };
            let reason = if quiet_hit { format!("quiet {} ms{}", quiet / MS, scale) } else { format!("cap {} ms{}", cap / MS, scale) };
            return json!({"type": "deliver", "settled": quiet_hit, "reason": reason});
        }
        let deadline = |(q, c): (i64, i64)| last.saturating_add(q).min(start.saturating_add(c));
        let mut next = deadline((quiet, cap));
        if n > 0 {
            let slow = last_frame.unwrap_or(t).saturating_add(fast_ns);
            next = next.min(slow.max(deadline(windows(0))));
        }
        hold(next.max(floor).max(t + 1))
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
