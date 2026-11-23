//! Protocol loop: one JSON response line per request line. Diagnostics go to stderr.

use std::io::{self, BufRead, Write};

use objects::{compose, Config};
use serde_json::{json, Value};

fn main() {
    let stdin = io::stdin();
    let mut out = io::stdout().lock();
    let mut cfg: Option<Config> = None;
    let mut n = 0u64;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        n += 1;
        let resp = match serde_json::from_str::<Value>(&line) {
            Err(e) => json!({"type": "error", "message": format!("invalid JSON: {e}")}),
            Ok(req) => match req.get("type").and_then(Value::as_str) {
                Some("hello") => {
                    let (c, warn) = Config::from_hello(&req);
                    for w in warn {
                        eprintln!("objects: {w}");
                    }
                    cfg = Some(c);
                    json!({"type": "ready"})
                }
                Some("reset") | Some("prime") => json!({"type": "ok"}),
                Some("compose") => {
                    let c = cfg.get_or_insert_with(|| Config::from_hello(&Value::Null).0);
                    let mut diag = Vec::new();
                    let t0 = std::time::Instant::now();
                    let r = compose(&req, c, &mut diag);
                    // Runtime is measured for the log only; it never affects a response.
                    let us = t0.elapsed().as_micros();
                    for d in &diag {
                        eprintln!("objects: request {n}: {d}");
                    }
                    match r {
                        Ok(v) => {
                            eprintln!("objects: request {n}: {} items in {us} us", v["items"].as_array().map_or(0, Vec::len));
                            v
                        }
                        Err(e) => {
                            eprintln!("objects: request {n}: error: {e}");
                            json!({"type": "error", "message": e})
                        }
                    }
                }
                other => json!({"type": "error", "message": format!("unknown request type {other:?}")}),
            },
        };
        if writeln!(out, "{resp}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
}
