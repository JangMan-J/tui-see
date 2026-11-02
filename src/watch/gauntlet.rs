//! `jing-sight gauntlet`: every recording × every combination, replayed twice for determinism, scored
//! against the recording's oracle when one exists. Writes `report.json` and `scoreboard.md`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::watch::combo;
use crate::watch::replay::{self, Recording};
use crate::watch::score::{self, Score};

pub struct RecordingFiles {
    pub name: String,
    pub frames: PathBuf,
    pub oracle: Option<PathBuf>,
}

/// `<name>.frames.ndjson` files in `dir`, with `<name>.oracle.ndjson` when present.
pub fn find_recordings(dir: &Path) -> Result<Vec<RecordingFiles>, String> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".frames.ndjson")) else { continue };
        let oracle = dir.join(format!("{name}.oracle.ndjson"));
        out.push(RecordingFiles { name: name.to_string(), frames: path.clone(), oracle: oracle.exists().then_some(oracle) });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub struct RunResult {
    pub recording: String,
    pub combo: String,
    pub report: Value,
    pub score: Option<Score>,
    pub deterministic: bool,
    pub error: Option<String>,
}

fn fingerprint(engine: &crate::watch::engine::Engine) -> Vec<String> {
    let mut v: Vec<String> = engine.deliveries.iter().map(|d| format!("{}|{}|{}", d.t, d.settled, d.text)).collect();
    for e in engine.slots.all() {
        v.extend(e.transcript.iter().cloned());
    }
    v
}

pub fn run_one(rec_files: &RecordingFiles, combo_spec: &str, entrants: &Path, scratch: &Path, seed: u64) -> RunResult {
    let fail = |e: String| RunResult { recording: rec_files.name.clone(), combo: combo_spec.to_string(), report: Value::Null, score: None, deterministic: false, error: Some(e) };
    let rec = match Recording::load(&rec_files.frames) {
        Ok(r) => r,
        Err(e) => return fail(e),
    };
    let run = |n: u32| -> Result<crate::watch::engine::Engine, String> {
        let slots = combo::load(combo_spec, entrants, &scratch.join(format!("run{n}")))?;
        replay::run(&rec, slots, seed)
    };
    let first = match run(1) {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    let second = match run(2) {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    let deterministic = fingerprint(&first) == fingerprint(&second);
    let mut report = replay::report(&rec, &first);
    report["deterministic"] = json!(deterministic);
    let frames: Vec<&crate::watch::engine::Frame> = rec.frames().collect();
    let score = match &rec_files.oracle {
        Some(p) => match score::load_oracle(p) {
            Ok(events) => Some(score::score(&events, &frames, &first.deliveries)),
            Err(e) => return fail(e),
        },
        None => None,
    };
    if let Some(s) = &score {
        report["score"] = serde_json::to_value(s).unwrap();
    }
    RunResult { recording: rec_files.name.clone(), combo: combo_spec.to_string(), report, score, deterministic, error: None }
}

fn opt(v: Option<f64>) -> String {
    v.map_or("-".into(), |x| format!("{x:.0}"))
}

/// One table per recording.
pub fn scoreboard(results: &[RunResult]) -> String {
    let mut md = String::new();
    let mut names: Vec<&str> = results.iter().map(|r| r.recording.as_str()).collect();
    names.dedup();
    let _ = writeln!(md, "Columns: `viol` = entrant violations (null answer substituted) and, after the slash, harness cap deliveries (5 s). A `decide` with its own earlier cap never reaches the harness cap by construction; its forced deliveries show under `unsettled` instead. `cpu` is wall time per request at the recording's native grid size, so entrants that read `cells` scale with the size shown in each heading.\n");
    for name in names {
        let first = results.iter().find(|r| r.recording == name).unwrap();
        let _ = writeln!(md, "## {name} ({}×{}, {} frames)\n", first.report["cols"], first.report["rows"], first.report["frames"]);
        let _ = writeln!(md, "| combination | viol/cap | det | deliveries | unsettled | at floor | peak/s | bytes | ~tokens | empty | changes covered | missed | restyles | transients | latency p50/p95/max ms | false settles | idle viol | cpu p50/max ms |");
        let _ = writeln!(md, "|---|---:|:---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---|---|---|---:|---:|---|");
        for r in results.iter().filter(|r| r.recording == name) {
            if let Some(e) = &r.error {
                let _ = writeln!(md, "| `{}` | error: {e} |", r.combo);
                continue;
            }
            let rep = &r.report;
            let cpu: Vec<String> = rep["entrants"].as_array().unwrap().iter().filter(|e| e["requests"].as_u64().unwrap_or(0) > 0 && e["name"] != "null").map(|e| format!("{}={:.1}/{:.1}", e["slot"].as_str().unwrap_or(""), e["response_ms"]["p50"].as_f64().unwrap_or(0.0), e["response_ms"]["max"].as_f64().unwrap_or(0.0))).collect();
            let (cov, missed, restyles, transients, lat, fs, idle, empty) = match &r.score {
                Some(s) => (
                    format!("{}/{} (reached {})", s.changes_covered, s.changes_scripted, s.changes_reached),
                    s.changes_missed.len().to_string(),
                    format!("{}/{}", s.restyles_covered, s.restyles_reached),
                    format!("{}/{}", s.transients_reported, s.transients_reached),
                    format!("{}/{}/{}", opt(s.latency_ms.p50), opt(s.latency_ms.p95), opt(s.latency_ms.max)),
                    s.false_settles.to_string(),
                    s.idle_violations.to_string(),
                    s.deliveries_without_scripted.to_string(),
                ),
                None => ("-".into(), "-".into(), "-".into(), "-".into(), "-".into(), "-".into(), "-".into(), rep["without_pending"].to_string()),
            };
            let _ = writeln!(
                md,
                "| `{}` | {}/{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                r.combo,
                rep["violations"].as_u64().unwrap_or(0) - rep["cap_violations"].as_u64().unwrap_or(0),
                rep["cap_violations"],
                if r.deterministic { "yes" } else { "NO" },
                rep["deliveries"],
                rep["deliveries"].as_u64().unwrap_or(0) - rep["settled"].as_u64().unwrap_or(0),
                rep["deliveries_at_floor"],
                rep["peak_deliveries_per_s"],
                rep["bytes"],
                rep["bytes"].as_u64().unwrap_or(0) / 4,
                empty,
                cov,
                missed,
                restyles,
                transients,
                lat,
                fs,
                idle,
                cpu.join(" "),
            );
        }
        md.push('\n');
    }
    md
}

/// Combos from a file (one per line, `#` comments) or a `;`-separated string.
pub fn parse_combos(spec: &str) -> Result<Vec<String>, String> {
    let path = Path::new(spec);
    let text = if path.is_file() { std::fs::read_to_string(path).map_err(|e| e.to_string())? } else { spec.replace(';', "\n") };
    Ok(text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_string).collect())
}
