//! Null entrants (spec section 7): the scoreboard floor and the substitute after a violation.
//! `detect` and `separate` nulls live inline in the engine because they need the request context.

use serde_json::{json, Value};

use tui_see::screen::Screen;
use crate::watch::engine::Item;

/// `deliver` with `settled: false` and no reason whenever delivery is allowed; otherwise `hold`.
pub fn decide(allowed: bool) -> Value {
    if allowed { json!({"type": "deliver", "settled": false, "reason": null}) } else { json!({"type": "hold", "wake_t": null}) }
}

/// One `current` item per row with a non-blank character: the row text, trailing blanks removed.
pub fn compose(screen: &Screen) -> Vec<Item> {
    (0..screen.rows)
        .filter_map(|r| {
            let text = screen.text(r, 0, screen.cols - 1);
            let trimmed = text.trim_end();
            if trimmed.is_empty() { None } else { Some(Item { text: trimmed.to_string(), rect: Some([r, 0, r, screen.cols - 1]), state: "current".into() }) }
        })
        .collect()
}

/// Keep items in order until the next one would exceed the budget.
pub fn rank(items: &[Item], budget: u64) -> Vec<usize> {
    let mut keep = Vec::new();
    let mut used = 0usize;
    for (i, it) in items.iter().enumerate() {
        let add = it.text.len() + usize::from(!keep.is_empty());
        if used + add > budget as usize {
            break;
        }
        used += add;
        keep.push(i);
    }
    keep
}
