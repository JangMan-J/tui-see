//! Combination strings: `decide=quiet(quiet_ms=200,cap_ms=1000) separate=looping`. A slot left out
//! uses its null entrant. Entrants live at `<root>/<slot>/<name>/entrant.json`.

use std::path::Path;

use crate::watch::engine::Slots;
use crate::watch::entrant::{Entrant, SLOTS};

pub struct ComboPart {
    pub slot: String,
    pub name: String,
    pub params: Vec<(String, String)>,
}

pub const PRESET_COMBO: &str = "detect=exact separate=recurrence decide=quiet refresh=cadence compose=objects rank=state-priority";

pub fn parse(spec: &str) -> Result<Vec<ComboPart>, String> {
    let expanded = match spec.trim() {
        "preset" | "default" => PRESET_COMBO,
        other => other,
    };
    let mut out = Vec::new();
    for tok in expanded.split_whitespace() {
        let (slot, rest) = tok.split_once('=').ok_or_else(|| format!("combo part {tok:?}: expected slot=name[(k=v,...)]"))?;
        if !SLOTS.contains(&slot) {
            return Err(format!("combo part {tok:?}: unknown slot {slot:?}"));
        }
        let (name, params) = match rest.split_once('(') {
            None => (rest.to_string(), Vec::new()),
            Some((n, p)) => {
                let p = p.strip_suffix(')').ok_or_else(|| format!("combo part {tok:?}: missing )"))?;
                let params = p
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).ok_or_else(|| format!("combo part {tok:?}: bad param {kv:?}")))
                    .collect::<Result<Vec<_>, _>>()?;
                (n.to_string(), params)
            }
        };
        out.push(ComboPart { slot: slot.to_string(), name, params });
    }
    Ok(out)
}

/// Load the entrants a combo names; every other slot gets its null entrant.
/// When no external `entrant.json` exists on disk, falls back to built-in native Rust presets.
pub fn load(spec: &str, root: &Path, scratch: &Path) -> Result<Slots, String> {
    let parts = parse(spec)?;
    let pick = |slot: &str| -> Result<Entrant, String> {
        match parts.iter().find(|p| p.slot == slot) {
            None => Ok(Entrant::null(slot)),
            Some(p) if p.name == "null" => Ok(Entrant::null(slot)),
            Some(p) if !root.join(slot).join(&p.name).join("entrant.json").exists() => {
                Entrant::builtin_with_params(slot, &p.name, &p.params)
            }
            Some(p) => Entrant::load(&root.join(slot).join(&p.name), &p.params, scratch),
        }
    };
    Ok(Slots { detect: pick("detect")?, separate: pick("separate")?, decide: pick("decide")?, refresh: pick("refresh")?, compose: pick("compose")?, rank: pick("rank")? })
}
