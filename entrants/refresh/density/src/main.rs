//! Protocol 2 experimental refresh; decisions use only request data.
use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

struct Density {
    frac_millis: u64,
    min_cells: u64,
    wide_cols: u64,
    wide_frac_millis: u64,
    unsettled_cells: u64,
    cols: u64,
}

fn unsigned(request: &Value, key: &str) -> Result<u64, String> {
    request[key]
        .as_u64()
        .ok_or_else(|| format!("{key} must be an unsigned integer"))
}

fn param(params: &Value, key: &str, default: u64, min: u64, max: u64) -> Result<u64, String> {
    let n = if params.get(key).is_some() {
        unsigned(params, key)?
    } else {
        default
    };
    if !(min..=max).contains(&n) {
        return Err(format!("{key} outside [{min}, {max}]"));
    }
    Ok(n)
}

impl Density {
    fn hello(request: &Value) -> Result<Self, String> {
        let p = &request["params"];
        Ok(Self {
            frac_millis: param(p, "frac_millis", 250, 0, 1000)?,
            min_cells: param(p, "min_cells", 8, 0, 1_000_000)?,
            wide_cols: param(p, "wide_cols", 80, 1, 1000)?,
            wide_frac_millis: param(p, "wide_frac_millis", 100, 0, 1000)?,
            unsettled_cells: param(p, "unsettled_cells", 32, 0, 1_000_000)?,
            cols: unsigned(request, "cols")?,
        })
    }

    fn keyframe(&self, request: &Value) -> Result<bool, String> {
        let changed = unsigned(request, "changed_cells")?;
        let total = unsigned(request, "total_cells")?;
        if total == 0 {
            eprintln!("unexpected refresh request: total_cells=0; substituting keyframe=true");
            return Ok(true);
        }
        let settled = request["settled"]
            .as_bool()
            .ok_or("settled must be a bool")?;
        let frac = if self.cols >= self.wide_cols && self.wide_frac_millis > 0 {
            self.wide_frac_millis
        } else {
            self.frac_millis
        };
        let by_frac = frac > 0
            && changed >= self.min_cells
            && u128::from(changed) * 1000 >= u128::from(total) * u128::from(frac);
        let by_unsettled = self.unsettled_cells > 0 && !settled && changed >= self.unsettled_cells;
        Ok(by_frac || by_unsettled)
    }
}

fn respond(state: &mut Option<Density>, request: &Value) -> Result<Value, String> {
    match request["type"].as_str() {
        Some("hello") => {
            *state = Some(Density::hello(request)?);
            Ok(json!({"type": "ready"}))
        }
        Some("reset") => {
            let density = state.as_mut().ok_or("hello required")?;
            density.cols = unsigned(request, "cols")?;
            Ok(json!({"type": "ok"}))
        }
        Some("prime") => Ok(json!({"type": "ok"})),
        Some("refresh") => {
            let density = state.as_ref().ok_or("hello required")?;
            Ok(json!({"type": "refresh", "keyframe": density.keyframe(request)?}))
        }
        _ => Err("unsupported request type".into()),
    }
}

fn main() -> io::Result<()> {
    let mut state = None;
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let response = serde_json::from_str(&line)
            .map_err(|e| format!("invalid JSON: {e}"))
            .and_then(|request| respond(&mut state, &request))
            .unwrap_or_else(|message| json!({"type": "error", "message": message}));
        writeln!(stdout, "{response}")?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn density(params: Value, cols: u64) -> Density {
        Density::hello(&json!({"params": params, "cols": cols})).unwrap()
    }

    fn refresh(changed: u64, total: u64, settled: bool) -> Value {
        json!({"changed_cells": changed, "total_cells": total, "settled": settled})
    }

    #[test]
    fn fraction_and_minimum_are_inclusive() {
        let d = density(json!({}), 50);
        for (changed, total, expected) in [
            (499, 2000, false),
            (500, 2000, true),
            (7, 20, false),
            (8, 20, true),
        ] {
            assert_eq!(
                d.keyframe(&refresh(changed, total, true)).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn wide_adaptation_on_off_and_threshold() {
        for (cols, wide, expected) in [(79, 100, false), (80, 100, true), (120, 0, false)] {
            let d = density(json!({"wide_frac_millis": wide}), cols);
            assert_eq!(d.keyframe(&refresh(300, 2400, true)).unwrap(), expected);
        }
    }

    #[test]
    fn unsettled_adaptation_on_off_and_threshold() {
        let on = density(json!({}), 50);
        let off = density(json!({"unsettled_cells": 0}), 50);
        assert!(!on.keyframe(&refresh(31, 2000, false)).unwrap());
        assert!(on.keyframe(&refresh(32, 2000, false)).unwrap());
        assert!(!on.keyframe(&refresh(32, 2000, true)).unwrap());
        assert!(!off.keyframe(&refresh(32, 2000, false)).unwrap());
    }

    #[test]
    fn disabled_axes_and_wide_fallback() {
        let off = density(
            json!({"frac_millis": 0, "wide_frac_millis": 0, "unsettled_cells": 0}),
            120,
        );
        assert!(!off.keyframe(&refresh(2000, 2000, false)).unwrap());
        // Per the design, a positive wide fraction remains an independent effective fraction.
        let wide = density(json!({"frac_millis": 0, "unsettled_cells": 0}), 120);
        assert!(wide.keyframe(&refresh(300, 2400, true)).unwrap());
    }

    #[test]
    fn products_do_not_overflow_u64() {
        let d = density(json!({}), 50);
        assert!(!d.keyframe(&refresh(u64::MAX / 4, u64::MAX, true)).unwrap());
        assert!(
            d.keyframe(&refresh(u64::MAX / 4 + 1, u64::MAX, true))
                .unwrap()
        );
        assert!(d.keyframe(&refresh(0, 0, true)).unwrap());
    }

    #[test]
    fn lifecycle_reset_updates_width_prime_does_not() {
        let mut state = None;
        assert_eq!(
            respond(
                &mut state,
                &json!({"type": "hello", "cols": 50, "params": {}})
            )
            .unwrap(),
            json!({"type": "ready"})
        );
        for cols in [120, 50] {
            assert_eq!(
                respond(
                    &mut state,
                    &json!({"type": "reset", "cols": cols, "reason": "resize"})
                )
                .unwrap(),
                json!({"type": "ok"})
            );
            respond(
                &mut state,
                &json!({"type": "prime", "frame": {"cols": 999}}),
            )
            .unwrap();
            assert_eq!(
                state
                    .as_ref()
                    .unwrap()
                    .keyframe(&refresh(300, 2400, true))
                    .unwrap(),
                cols == 120
            );
        }
    }
}
