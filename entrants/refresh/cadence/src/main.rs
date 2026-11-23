//! Protocol 2 refresh experiment: independent time and completed-delivery axes.
use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

#[derive(Default)]
struct Cadence {
    // Only configuration is retained; the harness supplies all decision history.
    params: Option<(u64, u64)>,
}

fn integer(request: &Value, key: &str) -> Result<u64, String> {
    request[key]
        .as_u64()
        .ok_or_else(|| format!("{key} must be a nonnegative integer"))
}

fn parameter(params: &Value, key: &str, default: u64, max: u64) -> Result<u64, String> {
    let n = if params.get(key).is_some() {
        integer(params, key)?
    } else {
        default
    };
    if n > max {
        return Err(format!("{key} exceeds {max}"));
    }
    Ok(n)
}

impl Cadence {
    fn respond(&mut self, request: &Value) -> Result<Value, String> {
        match request["type"].as_str() {
            Some("hello") => {
                if request["protocol"] != 2 || request["slot"] != "refresh" {
                    return Err("expected protocol 2 refresh hello".into());
                }
                let p = &request["params"];
                self.params = Some((
                    parameter(p, "period_ms", 2000, 30000)?,
                    parameter(p, "every_n", 4, 1000)?,
                ));
                Ok(json!({"type": "ready"}))
            }
            Some("reset" | "prime") => Ok(json!({"type": "ok"})),
            Some("refresh") => {
                let (period_ms, every_n) = self.params.ok_or("hello required before refresh")?;
                let since = integer(request, "since_keyframe_ns")?;
                let count = integer(request, "deliveries_since_keyframe")?;
                let keyframe = (period_ms > 0 && since >= period_ms * 1_000_000)
                    || (every_n > 0 && count >= every_n);
                Ok(json!({"type": "refresh", "keyframe": keyframe}))
            }
            _ => Err("unsupported request type".into()),
        }
    }
}

fn main() -> io::Result<()> {
    let mut entrant = Cadence::default();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let line = line?;
        let response = serde_json::from_str(&line)
            .map_err(|e| format!("invalid JSON: {e}"))
            .and_then(|request| entrant.respond(&request))
            .unwrap_or_else(|message| json!({"type": "error", "message": message}));
        serde_json::to_writer(&mut stdout, &response)?;
        writeln!(stdout)?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured(params: Value) -> Cadence {
        let mut entrant = Cadence::default();
        assert_eq!(
            entrant
                .respond(&json!({"type":"hello", "protocol":2,
            "slot":"refresh", "params":params}))
                .unwrap(),
            json!({"type":"ready"})
        );
        entrant
    }

    fn decision(entrant: &mut Cadence, since: u64, count: u64) -> bool {
        let response = entrant
            .respond(&json!({"type":"refresh",
            "since_keyframe_ns":since, "deliveries_since_keyframe":count}))
            .unwrap();
        assert_eq!(response["type"], "refresh");
        response["keyframe"].as_bool().unwrap()
    }

    #[test]
    fn time_boundary_is_inclusive() {
        let mut entrant = configured(json!({}));
        assert!(!decision(&mut entrant, 1_999_999_999, 1));
        assert!(decision(&mut entrant, 2_000_000_000, 1));
        assert!(decision(&mut entrant, 2_000_000_001, 1));
    }

    #[test]
    fn count_means_completed_diffs() {
        let mut entrant = configured(json!({}));
        for count in 0..4 {
            assert!(!decision(&mut entrant, 100_000_000, count));
        }
        assert!(decision(&mut entrant, 100_000_000, 4));
        assert!(decision(&mut entrant, 100_000_000, 5));
    }

    #[test]
    fn zero_disables_each_axis_independently() {
        let mut time_only = configured(json!({"every_n":0}));
        assert!(!decision(&mut time_only, 0, u64::MAX));
        assert!(decision(&mut time_only, 2_000_000_000, 0));
        let mut count_only = configured(json!({"period_ms":0}));
        assert!(!decision(&mut count_only, u64::MAX, 0));
        assert!(decision(&mut count_only, 0, 4));
        let mut disabled = configured(json!({"period_ms":0,"every_n":0}));
        assert!(!decision(&mut disabled, u64::MAX, u64::MAX));
    }

    #[test]
    fn overrides_and_maxima() {
        let mut entrant = configured(json!({"period_ms":7,"every_n":2}));
        assert!(!decision(&mut entrant, 6_999_999, 1));
        assert!(decision(&mut entrant, 7_000_000, 1));
        assert!(decision(&mut entrant, 0, 2));
        let mut max = configured(json!({"period_ms":30000,"every_n":1000}));
        assert!(!decision(&mut max, 29_999_999_999, 999));
        assert!(decision(&mut max, 30_000_000_000, 999));
        assert!(decision(&mut max, 0, 1000));
    }

    #[test]
    fn lifecycle_and_unknown_fields_do_not_change_request_based_decisions() {
        let mut entrant = configured(json!({"future_parameter":17}));
        let request = json!({"type":"refresh", "since_keyframe_ns":0,
            "deliveries_since_keyframe":4,"future":{"x":true},
            "changed_cells":0,"total_cells":0,"settled":false});
        let expected = json!({"type":"refresh","keyframe":true});
        assert_eq!(entrant.respond(&request).unwrap(), expected);
        for reason in ["start", "gap", "resize", "closed"] {
            assert_eq!(
                entrant
                    .respond(&json!({"type":"reset","reason":reason,
                "cols":120,"rows":20,"future":true}))
                    .unwrap(),
                json!({"type":"ok"})
            );
            if reason != "closed" {
                assert_eq!(
                    entrant
                        .respond(&json!({"type":"prime","frame":{}}))
                        .unwrap(),
                    json!({"type":"ok"})
                );
                assert_eq!(entrant.respond(&request).unwrap(), expected);
            }
        }
    }

    #[test]
    fn decisions_do_not_accumulate_local_count() {
        let mut entrant = configured(json!({}));
        for _ in 0..20 {
            assert!(!decision(&mut entrant, 100_000_000, 1));
        }
        assert!(decision(&mut entrant, 0, 4));
        assert!(!decision(&mut entrant, 0, 0));
    }

    #[test]
    fn rejects_out_of_range_or_noninteger_parameters() {
        for params in [
            json!({"period_ms":30001}),
            json!({"every_n":1001}),
            json!({"period_ms":-1}),
            json!({"every_n":1.5}),
        ] {
            assert!(
                Cadence::default()
                    .respond(&json!({"type":"hello", "protocol":2,
                "slot":"refresh", "params":params}))
                    .is_err()
            );
        }
    }
}
