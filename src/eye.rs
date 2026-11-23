//! Exact terminal-cell observations, without rendering or application-specific parsing.
use std::{hash::{DefaultHasher, Hash, Hasher}, fs::{self, File, OpenOptions}, os::{fd::AsRawFd, unix::fs::{DirBuilderExt, OpenOptionsExt}}, path::PathBuf};
use serde_json::{json, Value};
use crate::{look, screen::{Screen, DEFAULT_BG}, shapes::{Kind, Zones}, zellij};

pub fn observe(session: Option<&str>, pane: &str) -> Result<Value, String> {
    let p = zellij::find_pane(session, pane)?;
    let id = p.id;
    if p.cols == 0 || p.rows == 0 { return Err(format!("pane {id} has no viewport")); }
    let session_key = session.map(str::to_owned).or_else(|| std::env::var("ZELLIJ_SESSION_NAME").ok()).ok_or("explicit session required outside Zellij")?;
    let path = state_path(&session_key, &id)?;
    // Serialize observation/dump/update across both CLI and MCP processes.
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).mode(0o600)
        .open(path.with_extension("lock")).map_err(|e| e.to_string())?;
    let _guard = StateLock::new(lock)?;
    let previous: Option<Saved> = match fs::read(&path) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|e| format!("invalid eye state: {e}"))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    let dump = zellij::dump(session, &id)?;
    let mut screen = Screen::from_ansi_rows(&dump, p.cols, p.rows);
    screen.cursor = p.cursor;
    let mut h = DefaultHasher::new();
    dump.hash(&mut h);
    let mut value = describe_state(&screen, previous.as_ref().map(|s| &s.screen), previous.as_ref().map(|s| &s.observation));
    let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_millis() as u64;
    add_timing(&mut value, previous.as_ref().map(|p| at_ms.saturating_sub(p.at_ms)));
    let saved = Saved { screen: screen.clone(), observation: value.clone(), at_ms };
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    use std::io::Write;
    let mut file = OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
    file.write_all(&serde_json::to_vec(&saved).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    // Also feed intermediate frame observations into the pane's 5 Hz delta tracker if active.
    let _ = crate::delta::ingest_from_eye(&session_key, &id, &screen, at_ms);
    value["pane"] = json!(id);
    value["session"] = json!(session.map(str::to_owned).or_else(|| std::env::var("ZELLIJ_SESSION_NAME").ok()));
    value["snapshot"] = json!(format!("{:016x}", h.finish()));
    Ok(value)
}

pub fn describe(screen: &Screen) -> Value {
    describe_with_prev(screen, None)
}

/// Pure two-frame observation. Stateful observe also retains allocated IDs across calls.
pub fn describe_with_prev(screen: &Screen, prev_screen: Option<&Screen>) -> Value {
    let prev = prev_screen.map(|s| describe_state(s, None, None));
    describe_state(screen, prev_screen, prev.as_ref())
}

/// Stateful single-step observation with timing applied.
pub fn describe_step(screen: &Screen, prev_screen: Option<&Screen>, prev_obs: Option<&Value>, dt_ms: Option<u64>) -> Value {
    let mut v = describe_state(screen, prev_screen, prev_obs);
    add_timing(&mut v, dt_ms);
    v
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VelocityChange {
    pub marker_id: String,
    pub glyph: String,
    pub from_velocity: Option<[i64; 2]>,
    pub to_velocity: [i64; 2],
    pub from_pos: [usize; 2],
    pub at_pos: [usize; 2],
    pub at_ms: u64,
    pub velocity_step_dt_ms: Option<u64>,
    pub reversal: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MarkerSubWindow {
    pub marker_id: String,
    pub glyph: String,
    pub fg: crate::screen::Rgb,
    pub bg: crate::screen::Rgb,
    pub baseline_pos: [usize; 2],
    pub pos: [usize; 2],
    pub prev_pos: Option<[usize; 2]>,
    pub net_delta: [i64; 2],
    pub step_delta: [i64; 2],
    pub velocity: Option<[i64; 2]>,
    pub velocity_step_dt_ms: Option<u64>,
    pub velocity_age_ms: Option<u64>,
    pub peak_displacement: [i64; 2],
    pub peak_manhattan: u64,
    pub total_path_cells: u64,
    pub direction_reversals: usize,
    pub bounced: bool,
    pub wall_dist: Value,
    pub state: String,
    pub path: Vec<Value>,
}

/// Tracks marker trajectories, velocity changes, bounces/reversals, and occlusions across
/// intermediate frames between two rate-limited (e.g. 5 Hz / 200 ms) deliveries.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SubWindowTracker {
    pub baseline_screen: Screen,
    pub baseline_obs: Value,
    pub baseline_at_ms: u64,
    pub last_screen: Screen,
    pub last_obs: Value,
    pub last_at_ms: u64,
    pub frames_folded: usize,
    pub markers: std::collections::BTreeMap<String, MarkerSubWindow>,
    pub velocity_changes: Vec<VelocityChange>,
    pub occluded: Vec<Value>,
    pub touched_cells: std::collections::BTreeSet<(usize, usize)>,
}

impl SubWindowTracker {
    pub fn new(screen: Screen, at_ms: u64) -> Self {
        let mut obs = describe_state(&screen, None, None);
        add_timing(&mut obs, None);
        let markers = Self::init_markers(&obs, at_ms);
        Self {
            baseline_screen: screen.clone(),
            baseline_obs: obs.clone(),
            baseline_at_ms: at_ms,
            last_screen: screen,
            last_obs: obs,
            last_at_ms: at_ms,
            frames_folded: 0,
            markers,
            velocity_changes: Vec::new(),
            occluded: Vec::new(),
            touched_cells: std::collections::BTreeSet::new(),
        }
    }

    fn init_markers(obs: &Value, at_ms: u64) -> std::collections::BTreeMap<String, MarkerSubWindow> {
        let mut map = std::collections::BTreeMap::new();
        for m in obs["markers"].as_array().into_iter().flatten() {
            if m["state"] == "occluded" { continue; }
            let Some(id) = m["marker_id"].as_str() else { continue };
            let pos = position(m);
            let vel = vector(&m["velocity"]);
            let fg: crate::screen::Rgb = serde_json::from_value(m["fg"].clone()).unwrap_or(crate::screen::DEFAULT_FG);
            let bg: crate::screen::Rgb = serde_json::from_value(m["bg"].clone()).unwrap_or(crate::screen::DEFAULT_BG);
            map.insert(id.to_string(), MarkerSubWindow {
                marker_id: id.to_string(),
                glyph: m["glyph"].as_str().unwrap_or(" ").to_string(),
                fg,
                bg,
                baseline_pos: pos,
                pos,
                prev_pos: m["prev_pos"].as_array().and_then(|a| Some([a.first()?.as_u64()? as usize, a.get(1)?.as_u64()? as usize])),
                net_delta: [0, 0],
                step_delta: [0, 0],
                velocity: (vel != [0, 0]).then_some(vel),
                velocity_step_dt_ms: m["velocity_step_dt_ms"].as_u64(),
                velocity_age_ms: m["velocity_age_ms"].as_u64(),
                peak_displacement: [0, 0],
                peak_manhattan: 0,
                total_path_cells: 0,
                direction_reversals: 0,
                bounced: false,
                wall_dist: m["wall_dist"].clone(),
                state: "active".into(),
                path: vec![json!({"pos": pos, "at_ms": at_ms, "step_delta": [0, 0], "dt_ms": null})],
            });
        }
        map
    }

    /// Observe one intermediate (or delivery) frame and accumulate sub-window velocity/bounce metrics.
    pub fn step(&mut self, screen: &Screen, at_ms: u64) -> Value {
        let dt_ms = at_ms.saturating_sub(self.last_at_ms);
        for r in 0..screen.rows.max(self.last_screen.rows) {
            for c in 0..screen.cols.max(self.last_screen.cols) {
                let a = (r < self.last_screen.rows && c < self.last_screen.cols).then(|| self.last_screen.at(r, c));
                let b = (r < screen.rows && c < screen.cols).then(|| screen.at(r, c));
                if a != b {
                    self.touched_cells.insert((r, c));
                }
            }
        }
        let obs = describe_step(screen, Some(&self.last_screen), Some(&self.last_obs), Some(dt_ms));
        self.frames_folded += 1;
        for occ in obs["occluded"].as_array().into_iter().flatten() {
            let mut o = occ.clone();
            o["at_ms"] = json!(at_ms);
            self.occluded.push(o);
        }
        let mut seen_ids = std::collections::BTreeSet::new();
        for m in obs["markers"].as_array().into_iter().flatten() {
            let Some(id) = m["marker_id"].as_str() else { continue };
            seen_ids.insert(id.to_string());
            if m["state"] == "occluded" {
                if let Some(entry) = self.markers.get_mut(id) {
                    entry.state = "occluded".into();
                }
                continue;
            }
            let pos = position(m);
            let step_d = vector(&m["delta"]);
            let vel = vector(&m["velocity"]);
            let fg: crate::screen::Rgb = serde_json::from_value(m["fg"].clone()).unwrap_or(crate::screen::DEFAULT_FG);
            let bg: crate::screen::Rgb = serde_json::from_value(m["bg"].clone()).unwrap_or(crate::screen::DEFAULT_BG);
            let glyph = m["glyph"].as_str().unwrap_or(" ").to_string();
            let entry = self.markers.entry(id.to_string()).or_insert_with(|| MarkerSubWindow {
                marker_id: id.to_string(),
                glyph: glyph.clone(),
                fg,
                bg,
                baseline_pos: pos,
                pos,
                prev_pos: None,
                net_delta: [0, 0],
                step_delta: [0, 0],
                velocity: None,
                velocity_step_dt_ms: None,
                velocity_age_ms: None,
                peak_displacement: [0, 0],
                peak_manhattan: 0,
                total_path_cells: 0,
                direction_reversals: 0,
                bounced: false,
                wall_dist: m["wall_dist"].clone(),
                state: "active".into(),
                path: vec![json!({"pos": pos, "at_ms": at_ms, "step_delta": [0, 0], "dt_ms": dt_ms})],
            });
            let from_pos = entry.pos;
            let disp = [pos[0] as i64 - entry.baseline_pos[0] as i64, pos[1] as i64 - entry.baseline_pos[1] as i64];
            let manhattan = disp[0].unsigned_abs() + disp[1].unsigned_abs();
            if manhattan > entry.peak_manhattan {
                entry.peak_manhattan = manhattan;
                entry.peak_displacement = disp;
            }
            let step_len = step_d[0].unsigned_abs() + step_d[1].unsigned_abs();
            entry.total_path_cells += step_len;
            if step_d != [0, 0] {
                let prev_v = entry.velocity;
                let reversal = prev_v.is_some_and(|pv| pv[0] * step_d[0] < 0 || pv[1] * step_d[1] < 0);
                if prev_v != Some(step_d) {
                    if reversal {
                        entry.direction_reversals += 1;
                        entry.bounced = true;
                    }
                    self.velocity_changes.push(VelocityChange {
                        marker_id: id.to_string(),
                        glyph: glyph.clone(),
                        from_velocity: prev_v,
                        to_velocity: step_d,
                        from_pos,
                        at_pos: pos,
                        at_ms,
                        velocity_step_dt_ms: Some(dt_ms),
                        reversal,
                    });
                }
                entry.velocity = Some(step_d);
                entry.velocity_step_dt_ms = Some(dt_ms);
                entry.velocity_age_ms = Some(0);
            } else {
                if vel != [0, 0] && entry.velocity.is_none() {
                    entry.velocity = Some(vel);
                }
                entry.velocity_age_ms = m["velocity_age_ms"].as_u64();
            }
            entry.glyph = glyph;
            entry.fg = fg;
            entry.bg = bg;
            entry.prev_pos = Some(from_pos);
            entry.pos = pos;
            entry.net_delta = disp;
            entry.step_delta = step_d;
            entry.wall_dist = m["wall_dist"].clone();
            entry.state = "active".into();
            entry.path.push(json!({"pos": pos, "at_ms": at_ms, "step_delta": step_d, "dt_ms": dt_ms}));
        }
        self.last_screen = screen.clone();
        self.last_obs = obs.clone();
        self.last_at_ms = at_ms;
        obs
    }

    /// Build the sub-window velocity & motion summary for a delivery.
    pub fn summary(&self) -> Value {
        let mut peak_disp = [0i64, 0i64];
        let mut peak_m = 0u64;
        let mut total_reversals = 0usize;
        let mut vel_list = Vec::new();
        let markers: Vec<&MarkerSubWindow> = self.markers.values().collect();
        for m in &markers {
            if m.peak_manhattan > peak_m {
                peak_m = m.peak_manhattan;
                peak_disp = m.peak_displacement;
            }
            total_reversals += m.direction_reversals;
            if m.velocity.is_some() || m.peak_manhattan > 0 || m.bounced {
                vel_list.push(json!({
                    "marker_id": m.marker_id,
                    "glyph": m.glyph,
                    "baseline_pos": m.baseline_pos,
                    "pos": m.pos,
                    "net_delta": m.net_delta,
                    "velocity": m.velocity,
                    "velocity_step_dt_ms": m.velocity_step_dt_ms,
                    "velocity_age_ms": m.velocity_age_ms,
                    "peak_displacement": m.peak_displacement,
                    "direction_reversals": m.direction_reversals,
                    "bounced": m.bounced,
                    "wall_dist": m.wall_dist,
                }));
            }
        }
        // The per-marker blob is omitted unless some marker is actually tracked (moved or has a velocity);
        // on an ordinary agent pane it is hundreds of idle markers (~98% of a watch/delta line).
        let tracked: Vec<&&MarkerSubWindow> = markers.iter().filter(|m| m.velocity.is_some() || m.peak_manhattan > 0 || m.bounced).collect();
        let mut out = json!({
            "frames_folded": self.frames_folded,
            "window_dt_ms": self.last_at_ms.saturating_sub(self.baseline_at_ms),
            "peak_displacement": peak_disp,
            "direction_reversals": total_reversals,
            "bounced": total_reversals > 0,
            "velocity": vel_list,
            "velocity_changes": self.velocity_changes,
            "occluded": self.occluded,
        });
        if !tracked.is_empty() {
            out["markers"] = json!(tracked);
        }
        out
    }

    /// Advance the baseline to the latest observed screen after a 5 Hz delivery, retaining marker IDs and velocities.
    pub fn advance_baseline(&mut self) {
        self.baseline_screen = self.last_screen.clone();
        self.baseline_obs = self.last_obs.clone();
        self.baseline_at_ms = self.last_at_ms;
        self.frames_folded = 0;
        self.velocity_changes.clear();
        self.occluded.clear();
        self.touched_cells.clear();
        let mut next_markers = Self::init_markers(&self.last_obs, self.last_at_ms);
        for (id, m) in &mut next_markers {
            if let Some(old) = self.markers.get(id) {
                if m.velocity.is_none() {
                    m.velocity = old.velocity;
                    m.velocity_step_dt_ms = old.velocity_step_dt_ms;
                    m.velocity_age_ms = old.velocity_age_ms;
                }
            }
        }
        self.markers = next_markers;
    }
}

fn describe_state(screen: &Screen, prev_screen: Option<&Screen>, prev: Option<&Value>) -> Value {
    let objs = look::screen_objects(screen, &Zones::new(1, 1, screen.rows, screen.cols));
    let boxes: Vec<Value> = objs.iter().filter(|o| o.kind == Kind::Box).map(|o| {
        let [r0,c0,r1,c1] = o.cells;
        let mut rows = Vec::new();
        let mut cells = Vec::new();
        if r1 > r0 + 1 && c1 > c0 + 1 {
            for r in r0+1..r1 {
                rows.push(screen.text(r,c0+1,c1-1));
                cells.push((c0+1..c1).map(|c| {
                    let cell = screen.at(r,c);
                    if cell.width == 0 { String::new() } else if cell.ch.is_empty() { " ".into() } else { cell.ch.clone() }
                }).collect::<Vec<_>>());
            }
        }
        json!({"id":o.id,"rect":o.cells,"interior_rect":[r0+1,c0+1,r1.saturating_sub(1),c1.saturating_sub(1)],"interior_rows":rows,"interior_cells":cells})
    }).collect();
    // Grid lookups replacing per-cell linear scans: a busy agent pane marks thousands of cells as
    // chips (every non-default background cell), so scanning the chip/object/marker lists per cell
    // is quadratic in screen size and dominated real --once looks on large panes.
    let (rows, cols) = (screen.rows, screen.cols);
    let mut chip_cell = vec![false; rows * cols];
    for o in objs.iter().filter(|o| o.kind == Kind::Chip) {
        for r in o.cells[0]..=o.cells[2].min(rows.saturating_sub(1)) {
            for c in o.cells[1]..=o.cells[3].min(cols.saturating_sub(1)) {
                chip_cell[r * cols + c] = true;
            }
        }
    }
    // Smallest box strictly enclosing each cell (first wins on ties, as min_by_key did).
    let boxed: Vec<&crate::shapes::Obj> = objs.iter().filter(|o| o.kind == Kind::Box).collect();
    let mut enclosing_idx = vec![usize::MAX; rows * cols];
    let mut enclosing_area = vec![usize::MAX; rows * cols];
    for (bi, b) in boxed.iter().enumerate() {
        let [r0, c0, r1, c1] = b.cells;
        let area = (r1 - r0) * (c1 - c0);
        for r in (r0 + 1)..r1.min(rows) {
            for c in (c0 + 1)..c1.min(cols) {
                let i = r * cols + c;
                if area < enclosing_area[i] {
                    enclosing_area[i] = area;
                    enclosing_idx[i] = bi;
                }
            }
        }
    }
    let mut chips = Vec::new();
    for r in 0..rows { for c in 0..cols {
        let cell = screen.at(r,c);
        if cell.bg != DEFAULT_BG || chip_cell[r * cols + c] {
            chip_cell[r * cols + c] = true;
            chips.push(json!({"rect":[r,c,r,c],"glyph":if cell.ch.is_empty() {" "} else {&cell.ch},"fg":cell.fg,"bg":cell.bg}));
        }
    }}
    let mut markers = Vec::new();
    for r in 0..rows { for c in 0..cols {
        let cell = screen.at(r,c);
        if cell.width == 0 { continue; }
        let is_chip = chip_cell[r * cols + c];
        let enc = enclosing_idx[r * cols + c];
        if !is_chip && (enc == usize::MAX || cell.ch.trim().is_empty()) { continue; }
        let mut m = json!({"glyph":if cell.ch.is_empty() {" "} else {&cell.ch},"fg":cell.fg,"bg":cell.bg,"pos":[r,c],"prev_pos":null,"delta":null,"velocity":null,"velocity_age_ms":null,"velocity_step_dt_ms":null,"wall_dist":null,"state":"active","appearance_change":null});
        if enc != usize::MAX {
            let [r0,c0,r1,c1] = boxed[enc].cells;
            m["wall_dist"] = json!({"up":r-r0-1,"down":r1-1-r,"left":c-c0-1,"right":c1-1-c,"along_delta":null,"along_velocity":null});
        }
        markers.push(m);
    }}
    let old = prev.and_then(|v| v["markers"].as_array()).cloned().unwrap_or_default();
    let mut next = prev.and_then(|v| v["next_marker_id"].as_u64()).unwrap_or(1);
    // Global predicted-proximity pairs, one-to-one; appearance only breaks ties. Only same-glyph
    // candidates can pair, so group the previous markers by glyph instead of scanning them all
    // per marker (thousands of markers made this quadratic per frame).
    let mut pairs = Vec::new();
    let mut old_by_glyph: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (j, p) in old.iter().enumerate() {
        if p["state"] != "occluded" {
            old_by_glyph.entry(p["glyph"].as_str().unwrap_or("")).or_default().push(j);
        }
    }
    for (i,m) in markers.iter().enumerate() {
        for &j in old_by_glyph.get(m["glyph"].as_str().unwrap_or("")).map(Vec::as_slice).unwrap_or(&[]) {
            let p = &old[j];
            let a = position(m); let b = position(p);
            let heading = if vector(&p["delta"]) != [0,0] { vector(&p["delta"]) } else { vector(&p["velocity"]) };
            let predicted = [b[0] as i64 + heading[0], b[1] as i64 + heading[1]];
            let distance = (a[0] as i64).abs_diff(predicted[0]) + (a[1] as i64).abs_diff(predicted[1]);
            let color_mismatch = u8::from(m["fg"] != p["fg"] || m["bg"] != p["bg"]);
            pairs.push((distance,color_mismatch,i,j));
        }
    }
    pairs.sort_unstable();
    let mut used = vec![false; old.len()];
    for (_,_,i,j) in pairs {
        if markers[i].get("marker_id").is_some() || used[j] { continue; }
        used[j] = true;
        let p = position(&old[j]); let a = position(&markers[i]);
        let d = [a[0] as i64-p[0] as i64,a[1] as i64-p[1] as i64];
        markers[i]["marker_id"] = old[j]["marker_id"].clone();
        markers[i]["prev_pos"] = json!(p);
        markers[i]["delta"] = json!(d);
        if markers[i]["fg"] != old[j]["fg"] || markers[i]["bg"] != old[j]["bg"] {
            markers[i]["appearance_change"] = json!({"prev_fg":old[j]["fg"],"prev_bg":old[j]["bg"]});
        }
        if d != [0,0] {
            markers[i]["velocity"] = json!(d);
            markers[i]["velocity_age_ms"] = json!(0);
        } else {
            for key in ["velocity", "velocity_age_ms", "velocity_step_dt_ms"] {
                markers[i][key] = old[j][key].clone();
            }
        }
        if markers[i]["wall_dist"].is_object() {
            let velocity = vector(&markers[i]["velocity"]);
            markers[i]["wall_dist"]["along_delta"] = json!(along_ray(&markers[i]["wall_dist"], d));
            markers[i]["wall_dist"]["along_velocity"] = json!(along_ray(&markers[i]["wall_dist"], velocity));
        }
    }
    for m in &mut markers { if m.get("marker_id").is_none() { m["marker_id"] = json!(format!("m{next}")); next += 1; } }
    // Position index for O(1) marker lookup (first marker at a position, as find returned).
    let mut marker_at: std::collections::HashMap<(usize, usize), usize> = std::collections::HashMap::new();
    for (i, m) in markers.iter().enumerate() {
        let p = position(m);
        marker_at.entry((p[0], p[1])).or_insert(i);
    }
    // Keep existing chip fields while exposing the same continuity contract there.
    for chip in &mut chips {
        let key = (chip["rect"][0].as_u64().unwrap_or(0) as usize, chip["rect"][1].as_u64().unwrap_or(0) as usize);
        if let Some(&mi) = marker_at.get(&key) {
            let m = &markers[mi];
            for key in ["marker_id","pos","prev_pos","delta","velocity","velocity_age_ms","velocity_step_dt_ms","wall_dist","state","appearance_change"] { chip[key] = m[key].clone(); }
        }
    }
    // (position, glyph) index into the previous markers, for the occlusion retention lookup.
    let mut prior_at: std::collections::HashMap<((usize, usize), &str), usize> = std::collections::HashMap::new();
    for (j, m) in old.iter().enumerate() {
        if m["state"] != "occluded" {
            let p = position(m);
            prior_at.entry(((p[0], p[1]), m["glyph"].as_str().unwrap_or(""))).or_insert(j);
        }
    }
    let mut occluded = Vec::new();
    if let Some(p) = prev_screen {
        for r in 0..p.rows.min(screen.rows) { for c in 0..p.cols.min(screen.cols) {
            let before = p.at(r,c); let after = screen.at(r,c);
            if before.width != 0 && after.width != 0 && !before.ch.trim().is_empty() && !after.ch.trim().is_empty() && before.ch != after.ch {
                let by_id = marker_at.get(&(r, c)).map(|&mi| markers[mi]["marker_id"].clone()).unwrap_or(Value::Null);
                occluded.push(json!({"cell":[r,c],"prev_glyph":before.ch,"prev_fg":before.fg,"by_glyph":after.ch,"by_marker":by_id}));
                if let Some(&pi) = prior_at.get(&((r, c), before.ch.as_str())) {
                    let prior = &old[pi];
                    let mut retained = prior.clone();
                    retained["state"] = json!("occluded");
                    retained["pos"] = json!([r,c]);
                    retained["prev_pos"] = json!([r,c]);
                    retained["delta"] = json!([0,0]);
                    retained["appearance_change"] = Value::Null;
                    retained["occluded_by"] = by_id;
                    retained["by_glyph"] = json!(after.ch);
                    markers.push(retained);
                }
            }
        }}
    }
    json!({"cols":screen.cols,"rows":screen.rows,"cursor":screen.cursor,"boxes":boxes,"chips":chips,"markers":markers,"occluded":occluded,"next_marker_id":next})
}

fn vector(v: &Value) -> [i64; 2] {
    [v[0].as_i64().unwrap_or(0), v[1].as_i64().unwrap_or(0)]
}

// Distance in cells to the interior edge along a displacement/velocity ray.
fn along_ray(w: &Value, d: [i64; 2]) -> Option<u64> {
    let mut distances = Vec::new();
    let steps = d[0].unsigned_abs() + d[1].unsigned_abs();
    for (axis, negative, positive) in [(0,"up","down"), (1,"left","right")] {
        if d[axis] != 0 {
            distances.push(w[if d[axis]<0 {negative} else {positive}].as_u64()? as f64 * steps as f64 / d[axis].unsigned_abs() as f64);
        }
    }
    distances.into_iter().reduce(f64::min).map(|n| n.floor() as u64)
}

fn position(v: &Value) -> [usize; 2] {
    [v["pos"][0].as_u64().unwrap() as usize, v["pos"][1].as_u64().unwrap() as usize]
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved { screen: Screen, observation: Value, #[serde(default)] at_ms: u64 }

fn add_timing(value: &mut Value, dt_ms: Option<u64>) {
    value["dt_ms"] = json!(dt_ms);
    for list in ["markers", "chips"] {
        for m in value[list].as_array_mut().into_iter().flatten() {
            let moving = vector(&m["delta"]) != [0,0];
            let velocity = vector(&m["velocity"]);
            if moving {
                m["velocity_step_dt_ms"] = json!(dt_ms);
                m["velocity_age_ms"] = json!(0);
            } else if velocity != [0,0] {
                m["velocity_age_ms"] = json!(m["velocity_age_ms"].as_u64().unwrap_or(0).saturating_add(dt_ms.unwrap_or(0)));
            }
            let d = if moving { vector(&m["delta"]) } else { velocity };
            let steps = d[0].unsigned_abs() + d[1].unsigned_abs();
            let dt = if moving { dt_ms } else { m["velocity_step_dt_ms"].as_u64() };
            let distance = m["wall_dist"][if moving { "along_delta" } else { "along_velocity" }].as_u64();
            let time = dt.filter(|dt| *dt > 0).zip(distance)
                .filter(|_| steps > 0).map(|(dt, dist)| dist.saturating_mul(dt) / steps);
            if m["wall_dist"].is_object() { m["wall_dist"]["time_to_wall_ms"] = json!(time); }
        }
    }
}

struct StateLock(File);
impl StateLock {
    fn new(file: File) -> Result<Self, String> {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 { return Err(std::io::Error::last_os_error().to_string()); }
        Ok(Self(file))
    }
}
impl Drop for StateLock {
    fn drop(&mut self) { unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN); } }
}

fn state_path(session: &str, pane: &str) -> Result<PathBuf, String> {
    let root = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })))
        .join("tuisee");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&root).map_err(|e| e.to_string())?;
    // Hex escaping is reversible and avoids both path traversal and key collisions.
    let key = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() || b == b'_' { (b as char).to_string() } else { format!("~{b:02x}") }).collect::<String>();
    Ok(root.join(format!("state-{}-{}.json", key(session), key(pane))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colored_row_cells_remain_markers_without_a_box() {
        let screen = Screen::from_ansi_rows("\x1b[44mABCDEFGHIJKLMNOPQRST\x1b[0m", 20, 2);
        let objects = look::screen_objects(&screen, &Zones::new(1, 1, 2, 20));
        assert!(!objects.iter().any(|o| o.kind == Kind::Chip || o.kind == Kind::Box));
        let state = describe(&screen);
        for col in 0..20 {
            assert!(state["chips"].as_array().unwrap().iter().any(|c| c["rect"] == json!([0,col,0,col])));
            assert!(state["markers"].as_array().unwrap().iter().any(|m| m["pos"] == json!([0,col])), "missing colored cell {col}");
        }
    }
    fn arena(col: usize, food: bool) -> Screen {
        let mut rows = vec![vec![' ';82];29];
        rows[3][0]='┌'; rows[3][81]='┐'; rows[28][0]='└'; rows[28][81]='┘';
        for c in 1..81 { rows[3][c]='─'; rows[28][c]='─'; }
        for r in 4..28 { rows[r][0]='│'; rows[r][81]='│'; }
        if food { rows[24][80]='%'; } rows[24][col]='r';
        Screen::from_ansi_rows(&rows.into_iter().map(|r| r.into_iter().collect::<String>()).collect::<Vec<_>>().join("\n"),82,29)
    }
    fn colored_pickup(after: bool) -> Screen {
        let mut rows = vec![vec![" ".to_string();82];29];
        rows[3][0]="┌".into(); rows[3][81]="┐".into(); rows[28][0]="└".into(); rows[28][81]="┘".into();
        for c in 1..81 { rows[3][c]="─".into(); rows[28][c]="─".into(); }
        for r in 4..28 { rows[r][0]="│".into(); rows[r][81]="│".into(); }
        if after { rows[24][35]="\x1b[34;7mr\x1b[0m".into(); }
        else { rows[24][34]="\x1b[33;7mr\x1b[0m".into(); rows[24][35]="\x1b[34m%\x1b[0m".into(); }
        Screen::from_ansi_rows(&rows.into_iter().map(|r| r.concat()).collect::<Vec<_>>().join("\n"),82,29)
    }
    #[test]
    fn velocity_survives_stationary_sub_tick_polls() {
        let a = arena(79,false); let b = arena(80,false);
        let va = describe(&a);
        let mut moved = describe_state(&b,Some(&a),Some(&va));
        add_timing(&mut moved,Some(100));
        let r = |v: &Value| v["markers"].as_array().unwrap().iter().find(|m| m["glyph"]=="r").unwrap().clone();
        assert_eq!(r(&moved)["delta"],json!([0,1]));
        assert_eq!(r(&moved)["velocity"],json!([0,1]));
        assert_eq!(r(&moved)["wall_dist"]["along_velocity"],0);
        let mut poll = describe_state(&b,Some(&b),Some(&moved));
        add_timing(&mut poll,Some(20));
        let m = r(&poll);
        assert_eq!(m["delta"],json!([0,0]));
        assert_eq!(m["velocity"],json!([0,1]));
        assert_eq!(m["velocity_age_ms"],20);
        assert_eq!(m["velocity_step_dt_ms"],100);
        assert!(m["wall_dist"]["along_delta"].is_null());
        assert_eq!(m["wall_dist"]["along_velocity"],0);
        assert_eq!(m["wall_dist"]["time_to_wall_ms"],0);
        let mut again = describe_state(&b,Some(&b),Some(&poll));
        add_timing(&mut again,Some(30));
        assert_eq!(r(&again)["velocity_age_ms"],50);
        // Away from the edge, retained velocity also preserves time-to-wall.
        let mut moving = describe_state(&a,Some(&b),Some(&again));
        add_timing(&mut moving,Some(100));
        let mut stationary = describe_state(&a,Some(&a),Some(&moving));
        add_timing(&mut stationary,Some(20));
        assert_eq!(r(&stationary)["wall_dist"]["along_velocity"],78);
        assert_eq!(r(&stationary)["wall_dist"]["time_to_wall_ms"],7800);
    }
    #[test]
    fn colored_pickup_preserves_identity_and_in_stream_food() {
        let a = colored_pickup(false); let b = colored_pickup(true);
        let va = describe(&a); let mut vb = describe_state(&b,Some(&a),Some(&va));
        add_timing(&mut vb, Some(100));
        let marker = |v: &Value, glyph: &str| v["markers"].as_array().unwrap().iter().find(|m| m["glyph"]==glyph).unwrap().clone();
        let r = marker(&vb,"r"); let food = marker(&vb,"%");
        assert_eq!(r["marker_id"],marker(&va,"r")["marker_id"]);
        assert_eq!(r["prev_pos"],json!([24,34])); assert_eq!(r["delta"],json!([0,1]));
        assert_eq!(r["state"],"active");
        assert_eq!(r["appearance_change"]["prev_bg"],json!([205,205,0]));
        assert_eq!(r["bg"],json!([0,0,238]));
        assert_eq!(r["wall_dist"]["along_delta"],45);
        assert_eq!(r["wall_dist"]["time_to_wall_ms"],4500);
        assert_eq!(vb["dt_ms"],100);
        for key in ["velocity", "velocity_age_ms", "velocity_step_dt_ms", "wall_dist"] {
            assert_eq!(vb["chips"][0][key],r[key]);
        }
        let mut stationary = describe_state(&b,Some(&b),Some(&vb));
        add_timing(&mut stationary,Some(20));
        for key in ["velocity", "velocity_age_ms", "velocity_step_dt_ms", "wall_dist"] {
            assert_eq!(stationary["chips"][0][key],marker(&stationary,"r")[key]);
        }
        assert_eq!(stationary["chips"][0]["velocity_age_ms"],20);
        assert_eq!(stationary["chips"][0]["wall_dist"]["time_to_wall_ms"],4500);
        assert_eq!(food["state"],"occluded"); assert_eq!(food["pos"],json!([24,35]));
        assert_eq!(food["marker_id"],marker(&va,"%")["marker_id"]);
        assert_eq!(food["occluded_by"],r["marker_id"]);
        let vc = describe_state(&b,Some(&b),Some(&vb));
        assert!(!vc["markers"].as_array().unwrap().iter().any(|m| m["glyph"]=="%"));
        println!("{}", json!({"r":r,"food":food}));
    }
    #[test]
    fn trajectory_outranks_color_and_ties_prefer_color() {
        let a=colored_pickup(false); let b=colored_pickup(true);
        let mut va=describe(&a);
        let original=va["markers"].as_array().unwrap().iter().find(|m| m["glyph"]=="r").unwrap().clone();
        let mut decoy=original.clone();
        decoy["marker_id"]=json!("decoy"); decoy["pos"]=json!([24,40]);
        decoy["bg"]=json!([0,0,238]);
        va["markers"].as_array_mut().unwrap().push(decoy.clone());
        let vb=describe_state(&b,Some(&a),Some(&va));
        assert_eq!(vb["chips"][0]["marker_id"],original["marker_id"]);
        // Equal predicted distance: the appearance-matching candidate wins.
        decoy["pos"]=json!([24,36]);
        *va["markers"].as_array_mut().unwrap().last_mut().unwrap()=decoy;
        let vb=describe_state(&b,Some(&a),Some(&va));
        assert_eq!(vb["chips"][0]["marker_id"],"decoy");
        // Predicted trajectory takes priority over that appearance tie-break.
        va["markers"][0]["delta"]=json!([0,1]);
        let mut vb=describe_state(&b,Some(&a),Some(&va));
        assert_eq!(vb["chips"][0]["marker_id"],original["marker_id"]);
        add_timing(&mut vb,Some(0));
        assert!(vb["chips"][0]["wall_dist"]["time_to_wall_ms"].is_null());
        va["markers"][0]["delta"]=json!([0,0]);
        va["markers"][0]["velocity"]=json!([0,1]);
        let retained = describe_state(&b,Some(&a),Some(&va));
        assert_eq!(retained["chips"][0]["marker_id"],original["marker_id"]);
    }
    #[test]
    fn food_overwrite_at_right_edge() {
        let prev = arena(79,true); let now = arena(80,false);
        let v = describe_with_prev(&now,Some(&prev));
        let r = v["markers"].as_array().unwrap().iter().find(|m| m["glyph"] == "r").unwrap();
        assert_eq!(r["delta"],json!([0,1]));
        assert_eq!(r["prev_pos"],json!([24,79]));
        assert_eq!(r["wall_dist"]["right"],0);
        assert_eq!(r["wall_dist"]["along_delta"],0);
        let o = &v["occluded"][0];
        assert_eq!(o["cell"],json!([24,80])); assert_eq!(o["prev_glyph"],"%"); assert_eq!(o["by_glyph"],"r");
        assert_eq!(o["by_marker"],r["marker_id"]);
        println!("{}",json!({"marker":r,"occluded":v["occluded"]}));
    }
    #[test]
    fn ids_persist_and_new_ids_are_not_reused() {
        let a = arena(79,true); let b = arena(80,false); let c = arena(79,true);
        let va = describe(&a); let vb = describe_state(&b,Some(&a),Some(&va));
        let vc = describe_state(&c,Some(&b),Some(&vb));
        let marker = |v: &Value,g: &str| v["markers"].as_array().unwrap().iter().find(|m| m["glyph"]==g).unwrap()["marker_id"].clone();
        assert_eq!(marker(&va,"r"),marker(&vc,"r"));
        assert_ne!(marker(&va,"%"),marker(&vc,"%"));
        let stable = describe_with_prev(&c,Some(&c));
        assert!(stable["occluded"].as_array().unwrap().is_empty());
    }
    #[test]
    fn exact_rows_and_effective_inverse_colors() {
        let screen = Screen::from_ansi_rows("┌─────┐\n│ a  b│\n│\x1b[7m.\x1b[0m    │\n└─────┘", 7,4);
        let value = describe(&screen);
        assert_eq!(value["boxes"][0]["interior_rows"], json!([" a  b", ".    "]));
        assert_eq!(value["boxes"][0]["interior_cells"][0], json!([" ","a"," "," ","b"]));
        assert_eq!(value["chips"][0]["rect"],json!([2,1,2,1]));
        assert_eq!(value["chips"][0]["bg"],json!(crate::screen::DEFAULT_FG));
        assert_eq!(value["cursor"],Value::Null);
    }
}
