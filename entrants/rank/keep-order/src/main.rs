use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

/// Item text bytes plus one newline if at least one other item is already selected.
fn add_cost(used: u128, count: usize, text: &str) -> u128 {
    used + text.len() as u128 + u128::from(count != 0)
}

fn rank(request: &Value) -> Result<Value, String> {
    let keyframe = request["keyframe"]
        .as_bool()
        .ok_or("keyframe must be a boolean")?;
    let budget = request["budget_bytes"]
        .as_u64()
        .ok_or("budget_bytes must be a nonnegative integer")? as u128;
    let items = request["items"]
        .as_array()
        .ok_or("items must be an array")?;
    let mut texts = Vec::with_capacity(items.len());
    let mut required = Vec::with_capacity(items.len());
    for item in items {
        texts.push(item["text"].as_str().ok_or("item text must be a string")?);
        required.push(
            item["state"]
                .as_str()
                .ok_or("item state must be a string")?
                == "current"
                && keyframe,
        );
    }

    let mut selected = vec![false; items.len()];
    let mut used = 0u128;
    let mut count = 0usize;
    if keyframe {
        for (i, text) in texts.iter().enumerate() {
            if required[i] {
                used = add_cost(used, count, text);
                selected[i] = true;
                count += 1;
            }
        }
        if used > budget {
            return Err(format!(
                "mandatory current items require {used} bytes, budget is {budget}"
            ));
        }
    }

    // The optional prefix stops at its first nonfitting item, even if a later item fits.
    for (i, text) in texts.iter().enumerate() {
        if required[i] {
            continue;
        }
        let next = add_cost(used, count, text);
        if next > budget {
            break;
        }
        used = next;
        selected[i] = true;
        count += 1;
    }
    let keep: Vec<usize> = selected
        .iter()
        .enumerate()
        .filter_map(|(i, keep)| keep.then_some(i))
        .collect();
    Ok(json!({"type": "ranked", "keep": keep}))
}

fn respond(request: &Value) -> Result<Value, String> {
    match request["type"].as_str() {
        Some("hello") if request["protocol"] == 2 && request["slot"] == "rank" => {
            Ok(json!({"type": "ready"}))
        }
        Some("hello") => Err("expected protocol 2 rank hello".into()),
        Some("reset" | "prime") => Ok(json!({"type": "ok"})),
        Some("rank") => rank(request),
        _ => Err("unsupported request type".into()),
    }
}

fn main() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let result = serde_json::from_str::<Value>(&line)
            .map_err(|err| format!("invalid JSON: {err}"))
            .and_then(|request| respond(&request));
        let response =
            result.unwrap_or_else(|message| json!({"type": "error", "message": message}));
        writeln!(stdout, "{response}")?;
        stdout.flush()?;
    }
    Ok(())
}
