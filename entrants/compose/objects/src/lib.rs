//! tuisee watch `compose` entrant `objects` (protocol 2): deliveries composed around tuisee's
//! geometric objects, with cell-based coverage repair and typed history. See NOTES.md.

pub mod diff;
pub mod grid;
pub mod keyframe;
mod trajectory;

use std::collections::BTreeSet;

use serde_json::{json, Value};

use diff::{Group, Out};
use grid::{coords, Grid, Style};
use keyframe::{Origin, Repair};

pub struct Config {
    pub theme: Style,
    pub repair: Repair,
    pub group: Group,
    /// `missing=error`: a frame without `objects` gets an explicit error response.
    pub missing_error: bool,
    /// `history=object`: transients inside a larger one-row object are described as the object's
    /// reconstructed text when every other cell is known; `history=supplied` keeps supplied rects.
    pub object_history: bool,
}

impl Config {
    pub fn from_hello(hello: &Value) -> (Config, Vec<String>) {
        let mut warn = Vec::new();
        let s = |path: &[&str]| -> Option<String> {
            let mut v = hello;
            for k in path {
                v = v.get(*k)?;
            }
            v.as_str().map(str::to_string)
        };
        let theme = Style { fg: s(&["theme", "fg"]).unwrap_or("#cccccc".into()), bg: s(&["theme", "bg"]).unwrap_or("#1c1c1e".into()), bold: false, dim: false, underline: false };
        let repair = match s(&["params", "repair"]).as_deref() {
            None | Some("rowgap") => Repair::RowGap,
            Some("cluster") => Repair::Cluster,
            Some("none") => Repair::None,
            Some(x) => {
                warn.push(format!("unknown repair {x:?}; using rowgap"));
                Repair::RowGap
            }
        };
        let group = match s(&["params", "group"]).as_deref() {
            None | Some("objects") => Group::Objects,
            Some("cells") => Group::Cells,
            Some(x) => {
                warn.push(format!("unknown group {x:?}; using objects"));
                Group::Objects
            }
        };
        let missing_error = match s(&["params", "missing"]).as_deref() {
            None | Some("cells") => false,
            Some("error") => true,
            Some(x) => {
                warn.push(format!("unknown missing {x:?}; using cells"));
                false
            }
        };
        let object_history = match s(&["params", "history"]).as_deref() {
            None | Some("object") => true,
            Some("supplied") => false,
            Some(x) => {
                warn.push(format!("unknown history {x:?}; using object"));
                true
            }
        };
        (Config { theme, repair, group, missing_error, object_history }, warn)
    }
}

fn other(text: String) -> Out {
    Out { text, rect: None, state: "other" }
}

const LEVELS: [&str; 4] = ["object items with styles", "object items without styles", "one item per row", "one item per row without headers"];

/// Required current items of a keyframe, at the first budget level that fits.
fn keyframe_current(cur: &Grid, cfg: &Config, budget: usize, notes: &mut Vec<Out>, diag: &mut Vec<String>) -> Result<Vec<Out>, String> {
    let (runs, exempt) = keyframe::runs(cur);
    let (mut first_total, mut last_total) = (None, 0);
    for (level, name) in LEVELS.iter().enumerate() {
        let items = if level < 2 {
            let mut items = keyframe::object_items(cur);
            if level == 1 {
                for it in &mut items {
                    it.styles = false;
                    it.fill_bg = None;
                }
            }
            let rep = keyframe::repair(cur, &items, &runs, &exempt, &cfg.repair);
            items.extend(rep);
            items
        } else {
            keyframe::row_items(cur, level == 3)
        };
        let f = keyframe::fit(cur, items, &runs, &exempt, &cfg.theme).map_err(|e| e.0)?;
        let tot = keyframe::total(&f.texts);
        first_total.get_or_insert(tot);
        last_total = tot;
        if tot > budget {
            diag.push(format!("keyframe level {level} ({name}) needs {tot} bytes > budget {budget}"));
            continue;
        }
        if level > 0 {
            notes.push(other(format!("other: keyframe budget {budget} bytes: {} needed {} bytes, so the current content uses {name}", LEVELS[0], first_total.unwrap())));
        }
        let repairs = f.items.iter().filter(|i| i.origin == Origin::Repair).count();
        let chunks = f.items.iter().filter(|i| i.origin == Origin::Chunk).count();
        let bare: Vec<String> = f.items.iter().filter(|i| i.bare && i.origin != Origin::Row).map(|i| coords(&i.rect)).collect();
        diag.push(format!("keyframe level {level}: {} items ({repairs} repair, {chunks} chunk), {tot}/{budget} bytes", f.items.len()));
        if !bare.is_empty() {
            notes.push(other(format!("other: {} current items carry content only, because header plus content would exceed 2000 bytes: {}", bare.len(), bare.join(", "))));
        }
        if f.uncovered_runs + f.uncovered_exempt > 0 {
            notes.push(other(format!("other: repair=none ablation: {} runs and {} box/block cells lie outside every object item", f.uncovered_runs, f.uncovered_exempt)));
        }
        return Ok(f.items.iter().zip(f.texts).map(|(it, text)| Out { text, rect: Some(it.rect), state: "current" }).collect());
    }
    Err(format!("contract infeasible: the required current keyframe content needs {last_total} bytes even as {}, over the keyframe budget of {budget} bytes (spec 6.5); not truncated", LEVELS[3]))
}

/// Section 6.5 `compose`. `Err` is an explicit error response (contract infeasibility or bad input).
pub fn compose(req: &Value, cfg: &Config, diag: &mut Vec<String>) -> Result<Value, String> {
    let cur_v = req.get("current").filter(|v| !v.is_null()).ok_or("compose without a current frame")?;
    let cur = Grid::parse(cur_v, &cfg.theme)?;
    let base = match req.get("baseline") {
        None | Some(Value::Null) => None,
        Some(b) => Some(Grid::parse(b, &cfg.theme)?),
    };
    let keyframe = req.get("keyframe").and_then(Value::as_bool).unwrap_or(true);
    let budget = req.get("budget_bytes").and_then(Value::as_u64).unwrap_or(if keyframe { 16_000 } else { 4_000 }) as usize;
    let mut notes = Vec::new();

    let object_mode = matches!(cfg.group, Group::Objects);
    let mut without = Vec::new();
    for (name, g) in [("current", Some(&cur)), ("baseline", base.as_ref())] {
        let Some(g) = g else { continue };
        if g.objects.is_none() && (name == "current" || object_mode) {
            if cfg.missing_error {
                return Err(format!("the {name} frame has no objects field; this entrant composes from objects and was run with missing=error"));
            }
            without.push(name);
        }
        if g.invalid_objects > 0 {
            notes.push(other(format!("other: {} malformed objects in the {name} frame were ignored; their cells are covered from cells", g.invalid_objects)));
        }
        if let Some(objs) = &g.objects {
            let n = objs
                .iter()
                .filter(|o| o.rect[0] == o.rect[2] && matches!(o.kind.as_str(), "text" | "glyph"))
                .filter(|o| {
                    let cells = g.span_text_escaped(o.rect[0], o.rect[1], o.rect[3]);
                    o.text.as_deref().is_some_and(|t| t.split_whitespace().ne(cells.split_whitespace()))
                })
                .count();
            if n > 0 {
                diag.push(format!("{n} {name} text objects disagree with their cells; item text comes from cells"));
            }
        }
    }
    if !without.is_empty() {
        let (who, verb) = if without.len() == 2 { ("current and baseline frames", "have") } else { (without[0], "has") };
        let who = if without.len() == 2 { who.to_string() } else { format!("{who} frame") };
        notes.insert(0, other(format!("other: the {who} {verb} no object geometry; grouped from cell runs instead (fallback)")));
    }
    if let Some(b) = &base {
        if (b.rows, b.cols) != (cur.rows, cur.cols) {
            notes.push(other(format!("other: the baseline grid is {}x{} and the current grid is {}x{}; cells outside the baseline count as blank", b.cols, b.rows, cur.cols, cur.rows)));
        }
    }

    let mut changed: BTreeSet<(usize, usize)> = BTreeSet::new();
    for r in req.get("significant").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        let Some(a) = r.as_array().filter(|a| a.len() == 4) else { continue };
        let q: Vec<usize> = a.iter().filter_map(Value::as_u64).map(|x| x as usize).collect();
        if q.len() != 4 || q[0] > q[2] || q[1] > q[3] {
            continue;
        }
        for row in q[0]..=q[2].min(cur.rows - 1) {
            for col in q[1]..=q[3].min(cur.cols - 1) {
                changed.insert((row, col));
            }
        }
    }

    let mut items: Vec<Out> = Vec::new();
    let full = keyframe || base.is_none();
    let mut compact_changed = changed.clone();
    if !full {
        let transients = req.get("transients").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
        items.extend(trajectory::items(base.as_ref().unwrap(), &cur, &mut compact_changed, transients, &cfg.theme));
    }
    let changes = if base.is_some() { diff::change_items(base.as_ref(), &cur, diff::spans(base.as_ref(), &cur, &compact_changed, &cfg.group), keyframe, object_mode, &cfg.theme) } else { Vec::new() };
    if full {
        if base.is_none() && !keyframe {
            notes.insert(0, other("other: no baseline was supplied, so the whole current screen follows as current items".into()));
        }
        items.extend(keyframe_current(&cur, cfg, budget, &mut notes, diag)?);
        items.extend(notes);
        items.extend(changes);
    } else {
        items.extend(changes);
        items.extend(notes);
    }
    let dropped = req.get("transients_dropped").and_then(Value::as_u64).unwrap_or(0);
    if dropped > 0 {
        items.push(other(format!("other: history loss: the harness dropped {dropped} older intermediate states before this delivery (it keeps at most 256); they are not described")));
    }
    let transients = req.get("transients").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let animations = req.get("animations").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    items.extend(diff::transient_items(transients, base.as_ref(), &cur, &cfg.theme, &changed, animations, cfg.object_history));
    items.extend(diff::motion_items(animations, &cur, &cfg.theme));

    if keyframe {
        let current: Vec<_> = items.iter().filter(|i| i.state == "current").filter_map(|i| Some((i.rect?, i.text.as_str()))).collect();
        if let Err(e) = keyframe::verify(&cur, &current) {
            if matches!(cfg.repair, Repair::None) {
                diag.push(format!("repair=none ablation fails the keyframe rules: {e}"));
            } else {
                return Err(format!("internal: composed keyframe fails self-verification: {e}"));
            }
        }
    }
    for it in &items {
        if it.text.len() > keyframe::MAX_ITEM || it.text.chars().any(|c| c.is_control() && c != '\n') {
            return Err(format!("internal: item {:?} breaks the item text rules", it.rect));
        }
    }
    let list: Vec<Value> = items.iter().map(|i| json!({"text": i.text, "rect": i.rect, "state": i.state})).collect();
    Ok(json!({"type": "composed", "items": list, "image": null}))
}
