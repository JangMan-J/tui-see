//! One entrant process: manifest, lifecycle, timed JSON-lines requests, violations.
//!
//! The engine asks `call` and gets `Some(response)` or `None`. `None` means "use the null answer":
//! either this is the built-in null entrant, or the real entrant violated a rule and the violation
//! was recorded here. Response validation against each slot's schema is the engine's job.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const PROTOCOL: u64 = 2;
pub const SLOTS: [&str; 6] = ["detect", "separate", "decide", "refresh", "compose", "rank"];

#[derive(Clone, Debug, Serialize)]
pub struct Limits {
    pub ready_ms: u64,
    pub call_ms: u64,
    pub budget_bytes: u64,
    pub keyframe_budget_bytes: u64,
    pub min_delivery_ms: u64,
}

impl Limits {
    pub fn for_grid(cols: usize, rows: usize) -> Limits {
        Limits { ready_ms: 60_000, call_ms: 2_000, budget_bytes: 4_000, keyframe_budget_bytes: keyframe_budget(cols, rows), min_delivery_ms: 200 }
    }
}

/// Spec section 6.5: `max(16000, 4 × cols × rows + 64 × rows)`.
pub fn keyframe_budget(cols: usize, rows: usize) -> u64 {
    16_000.max((4 * cols * rows + 64 * rows) as u64)
}

#[derive(Clone, Debug, Deserialize)]
pub struct ParamSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub default: Value,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub doc: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Manifest {
    pub protocol: u64,
    pub name: String,
    pub slot: String,
    #[serde(default)]
    pub version: String,
    pub command: Vec<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub params: BTreeMap<String, ParamSpec>,
    #[serde(default)]
    pub uses_model: bool,
    #[serde(default)]
    pub description: String,
}

impl Manifest {
    pub fn load(dir: &Path) -> Result<Manifest, String> {
        let path = dir.join("entrant.json");
        let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let m: Manifest = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if m.protocol != PROTOCOL {
            return Err(format!("{}: protocol {} (harness speaks {PROTOCOL})", path.display(), m.protocol));
        }
        if !SLOTS.contains(&m.slot.as_str()) {
            return Err(format!("{}: unknown slot {:?}", path.display(), m.slot));
        }
        if m.name.is_empty() || m.name.len() > 32 || !m.name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(format!("{}: name must be 1-32 characters of a-z, 0-9, -", path.display()));
        }
        if m.command.is_empty() {
            return Err(format!("{}: empty command", path.display()));
        }
        Ok(m)
    }

    /// Defaults plus `k=v` overrides, typed and range-checked.
    pub fn params(&self, overrides: &[(String, String)]) -> Result<Map<String, Value>, String> {
        let mut out = Map::new();
        for (k, spec) in &self.params {
            out.insert(k.clone(), spec.default.clone());
        }
        for (k, v) in overrides {
            let spec = self.params.get(k).ok_or_else(|| format!("{}: unknown param {k:?}; declared: {:?}", self.name, self.params.keys().collect::<Vec<_>>()))?;
            let value = match spec.kind.as_str() {
                "int" => Value::from(v.parse::<i64>().map_err(|_| format!("{k}={v}: not an int"))?),
                "float" => Value::from(v.parse::<f64>().map_err(|_| format!("{k}={v}: not a float"))?),
                "bool" => Value::from(matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes")),
                _ => Value::from(v.as_str()),
            };
            if let Some(n) = value.as_f64() {
                if spec.min.is_some_and(|lo| n < lo) || spec.max.is_some_and(|hi| n > hi) {
                    return Err(format!("{k}={v}: outside [{:?}, {:?}]", spec.min, spec.max));
                }
            }
            out.insert(k.clone(), value);
        }
        Ok(out)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Violation {
    pub reason: String,
    pub request_type: String,
    pub seq: Option<u64>,
    pub t: Option<u64>,
}

pub struct Entrant {
    pub slot: String,
    pub name: String,
    pub inputs: HashSet<String>,
    pub params: Map<String, Value>,
    pub manifest: Option<Manifest>,
    /// A harness-internal entrant other than null (for example `detect=exact`), run in-process.
    pub builtin: Option<String>,
    dir: PathBuf,
    scratch: PathBuf,
    child: Option<Child>,
    rx: Option<Receiver<Option<String>>>,
    log: Option<std::fs::File>,
    pub violations: Vec<Violation>,
    /// Wall time around each request, in nanoseconds (startup excluded; `hello` included).
    pub response_ns: Vec<u64>,
    pub transcript: Vec<String>,
    pub ready: bool,
}

impl Entrant {
    /// The built-in null entrant for `slot`.
    pub fn null(slot: &str) -> Entrant {
        Entrant {
            slot: slot.to_string(),
            name: "null".into(),
            inputs: HashSet::new(),
            params: Map::new(),
            manifest: None,
            builtin: None,
            dir: PathBuf::new(),
            scratch: PathBuf::new(),
            child: None,
            rx: None,
            log: None,
            violations: Vec::new(),
            response_ns: Vec::new(),
            transcript: Vec::new(),
            ready: true,
        }
    }

    /// A built-in entrant: `detect=exact`, `separate=recurrence`, `decide=quiet`, `refresh=cadence`,
    /// `compose=objects`, `rank=state-priority`. Answers in-process, no external subprocess.
    pub fn builtin(slot: &str, name: &str) -> Result<Entrant, String> {
        Self::builtin_with_params(slot, name, &[])
    }

    pub fn builtin_with_params(slot: &str, name: &str, overrides: &[(String, String)]) -> Result<Entrant, String> {
        match (slot, name) {
            ("detect", "exact")
            | ("separate", "recurrence")
            | ("separate", "looping")
            | ("decide", "quiet")
            | ("decide", "adaptive")
            | ("refresh", "cadence")
            | ("compose", "objects")
            | ("rank", "state-priority") => {}
            _ => return Err(format!("no built-in entrant {slot}={name}")),
        }
        let mut e = Entrant::null(slot);
        e.name = name.to_string();
        e.builtin = Some(name.to_string());
        for (k, v) in overrides {
            let val = if let Ok(n) = v.parse::<i64>() {
                Value::from(n)
            } else if let Ok(f) = v.parse::<f64>() {
                Value::from(f)
            } else if matches!(v.to_ascii_lowercase().as_str(), "true" | "false") {
                Value::from(v.eq_ignore_ascii_case("true"))
            } else {
                Value::from(v.as_str())
            };
            e.params.insert(k.clone(), val);
        }
        Ok(e)
    }

    pub fn is_null(&self) -> bool {
        self.manifest.is_none()
    }

    pub fn label(&self) -> String {
        if self.params.is_empty() {
            self.name.clone()
        } else {
            let ps: Vec<String> = self.params.iter().map(|(k, v)| format!("{k}={v}")).collect();
            format!("{}({})", self.name, ps.join(","))
        }
    }

    /// Load the manifest; the process starts at `start`.
    pub fn load(dir: &Path, overrides: &[(String, String)], scratch_root: &Path) -> Result<Entrant, String> {
        let manifest = Manifest::load(dir)?;
        let params = manifest.params(overrides)?;
        let scratch = scratch_root.join(format!("{}-{}-{}", manifest.slot, manifest.name, std::process::id()));
        Ok(Entrant {
            slot: manifest.slot.clone(),
            name: manifest.name.clone(),
            inputs: manifest.inputs.iter().cloned().collect(),
            params,
            dir: dir.to_path_buf(),
            scratch,
            manifest: Some(manifest),
            builtin: None,
            child: None,
            rx: None,
            log: None,
            violations: Vec::new(),
            response_ns: Vec::new(),
            transcript: Vec::new(),
            ready: false,
        })
    }

    pub fn scratch_dir(&self) -> &Path {
        &self.scratch
    }

    /// Start the process (fresh, empty scratch dir) and send `hello`. Null entrants are ready at once.
    #[allow(clippy::too_many_arguments)]
    pub fn start(&mut self, seed: u64, mode: &str, source: &str, pane: &str, cols: usize, rows: usize, theme: &Value, limits: &Limits) -> Result<(), String> {
        let Some(m) = self.manifest.clone() else { return Ok(()) };
        if self.scratch.exists() {
            std::fs::remove_dir_all(&self.scratch).map_err(|e| e.to_string())?;
        }
        std::fs::create_dir_all(&self.scratch).map_err(|e| format!("cannot create {}: {e}", self.scratch.display()))?;
        let log_path = self.scratch.with_extension("stderr.log");
        let log = std::fs::File::create(&log_path).map_err(|e| format!("cannot create {}: {e}", log_path.display()))?;
        let mut child = Command::new(&m.command[0])
            .args(&m.command[1..])
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log.try_clone().map_err(|e| e.to_string())?)
            .spawn()
            .map_err(|e| format!("{}/{}: cannot run {:?}: {e}", m.slot, m.name, m.command))?;
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(None);
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Some(line)).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        self.child = Some(child);
        self.rx = Some(rx);
        self.log = Some(log);
        let hello = json!({
            "type": "hello", "protocol": PROTOCOL, "slot": m.slot, "name": m.name, "params": self.params,
            "seed": seed, "mode": mode, "source": source, "pane": pane, "cols": cols, "rows": rows,
            "theme": theme, "scratch_dir": self.scratch, "limits": limits,
        });
        match self.request(&hello, limits.ready_ms) {
            Some(resp) if resp.get("type").and_then(Value::as_str) == Some("ready") => {
                self.ready = true;
                Ok(())
            }
            Some(resp) => Err(format!("{}/{}: answered hello with {resp}", m.slot, m.name)),
            None => Err(format!("{}/{}: no ready after hello ({})", m.slot, m.name, self.violations.last().map(|v| v.reason.as_str()).unwrap_or("?"))),
        }
    }

    pub fn violation(&mut self, reason: impl Into<String>, req: &Value) {
        self.violations.push(Violation {
            reason: reason.into(),
            request_type: req.get("type").and_then(Value::as_str).unwrap_or("?").to_string(),
            seq: req.get("seq").and_then(Value::as_u64).or_else(|| req.get("frame").and_then(|f| f.get("seq")).and_then(Value::as_u64)),
            t: req.get("t").and_then(Value::as_u64).or_else(|| req.get("frame").and_then(|f| f.get("t")).and_then(Value::as_u64)),
        });
    }

    /// Send one request. `None` for null entrants and after a recorded violation (late, closed, bad JSON, `error`).
    pub fn call(&mut self, req: &Value, call_ms: u64) -> Option<Value> {
        if self.is_null() {
            return None;
        }
        self.request(req, call_ms)
    }

    fn request(&mut self, req: &Value, timeout_ms: u64) -> Option<Value> {
        let child = self.child.as_mut()?;
        let line = serde_json::to_string(req).unwrap();
        let started = Instant::now();
        if let Some(stdin) = child.stdin.as_mut() {
            if stdin.write_all(line.as_bytes()).and_then(|_| stdin.write_all(b"\n")).and_then(|_| stdin.flush()).is_err() {
                self.violation("entrant stdin closed", req);
                return None;
            }
        }
        let got = match self.rx.as_ref().unwrap().recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(Some(l)) => l,
            Ok(None) => {
                self.violation("entrant exited", req);
                return None;
            }
            Err(RecvTimeoutError::Timeout) => {
                self.violation("late response", req);
                return None;
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.violation("entrant exited", req);
                return None;
            }
        };
        self.response_ns.push(started.elapsed().as_nanos() as u64);
        let text = got.trim_end_matches(['\n', '\r']).to_string();
        self.transcript.push(text.clone());
        let resp: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => {
                self.violation("invalid JSON", req);
                return None;
            }
        };
        if !resp.is_object() || resp.get("type").is_none() {
            self.violation("response is not an object with type", req);
            return None;
        }
        if resp["type"] == "error" {
            let msg = resp.get("message").map(|m| m.to_string()).unwrap_or_default();
            self.violation(format!("entrant error: {}", msg.chars().take(80).collect::<String>()), req);
            return None;
        }
        Some(resp)
    }

    /// Close stdin, wait up to 2 s, then kill. Not a violation.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        self.rx = None;
    }

    /// Sorted response times: p50 and max in milliseconds.
    pub fn response_stats_ms(&self) -> (f64, f64) {
        if self.response_ns.is_empty() {
            return (0.0, 0.0);
        }
        let mut v = self.response_ns.clone();
        v.sort_unstable();
        (v[v.len() / 2] as f64 / 1e6, *v.last().unwrap() as f64 / 1e6)
    }
}

impl Drop for Entrant {
    fn drop(&mut self) {
        self.stop();
    }
}
