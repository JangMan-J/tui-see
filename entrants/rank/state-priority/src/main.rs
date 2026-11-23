use std::io::{self, BufRead, Write};

use serde_json::{json, Value};

const KEYFRAME_OPTIONAL: [&str; 4] = ["other", "transient", "gone", "motion"];
const DIFF_ORDER: [&str; 5] = ["other", "transient", "gone", "current", "motion"];

fn rank(request: &Value, stop_on_nonfit: bool) -> Result<Vec<usize>, String> {
    let budget = request
        .get("budget_bytes")
        .and_then(Value::as_u64)
        .ok_or("missing budget_bytes")?;
    let keyframe = request
        .get("keyframe")
        .and_then(Value::as_bool)
        .ok_or("missing keyframe")?;
    let items = request
        .get("items")
        .and_then(Value::as_array)
        .ok_or("missing items")?;
    let mut states = Vec::with_capacity(items.len());
    let mut sizes = Vec::with_capacity(items.len());
    for item in items {
        let state = item
            .get("state")
            .and_then(Value::as_str)
            .ok_or("missing item state")?;
        if !DIFF_ORDER.contains(&state) {
            return Err(format!("unknown item state: {state}"));
        }
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .ok_or("missing item text")?;
        states.push(state);
        sizes.push(text.len() as u64); // UTF-8 bytes, not characters
    }

    let mut keep = Vec::new();
    let mut used = 0u64;
    if keyframe {
        for (index, state) in states.iter().enumerate() {
            if *state == "current" {
                used = used
                    .checked_add(sizes[index] + u64::from(!keep.is_empty()))
                    .ok_or("mandatory keyframe content exceeds budget")?;
                keep.push(index);
            }
        }
        if used > budget {
            return Err("mandatory keyframe content exceeds budget".into());
        }
    }
    let order: &[&str] = if keyframe {
        &KEYFRAME_OPTIONAL
    } else {
        &DIFF_ORDER
    };
    for state in order {
        for (index, candidate) in states.iter().enumerate() {
            if candidate != state {
                continue;
            }
            let cost = sizes[index] + u64::from(!keep.is_empty());
            if cost <= budget - used {
                used += cost;
                keep.push(index);
            } else if stop_on_nonfit {
                return Ok(keep);
            }
        }
    }
    Ok(keep)
}

fn respond(request: &Value, stop_on_nonfit: &mut bool) -> Value {
    match request.get("type").and_then(Value::as_str) {
        Some("hello") => {
            if request.get("protocol").and_then(Value::as_u64) != Some(2)
                || request.get("slot").and_then(Value::as_str) != Some("rank")
            {
                return json!({"type":"error","message":"expected protocol 2 rank hello"});
            }
            match request.get("params").and_then(|p| p.get("stop_on_nonfit")) {
                None => *stop_on_nonfit = false,
                Some(Value::Bool(value)) => *stop_on_nonfit = *value,
                _ => return json!({"type":"error","message":"stop_on_nonfit must be boolean"}),
            }
            json!({"type":"ready"})
        }
        Some("reset" | "prime") => json!({"type":"ok"}),
        Some("rank") => match rank(request, *stop_on_nonfit) {
            Ok(keep) => json!({"type":"ranked","keep":keep}),
            Err(message) => json!({"type":"error","message":message}),
        },
        _ => json!({"type":"error","message":"unknown request type"}),
    }
}

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut stop_on_nonfit = false;
    for line in stdin.lock().lines() {
        let response = match serde_json::from_str::<Value>(&line?) {
            Ok(request) => respond(&request, &mut stop_on_nonfit),
            Err(error) => json!({"type":"error","message":format!("invalid JSON: {error}")}),
        };
        serde_json::to_writer(&mut stdout, &response)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    Ok(())
}
