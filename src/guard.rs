//! Persistent bounded reflex decisions over caller-owned observations and input.
//! The caller owns the worker thread, cancellation, foreground arbitration and receipt storage.
use crate::{act_at::Target, steer};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct Options {
    pub avoid: Vec<String>,
    pub ttl_ms: u64,
    pub max_actions: u64,
    pub max_stale_ms: u64,
    /// Optional inclusive [top, left, bottom, right] cells.
    pub bounds: Option<[usize; 4]>,
}

pub fn validate(options: &Options) -> Result<(), String> {
    if !(1..=300_000).contains(&options.ttl_ms) {
        return Err("ttl_ms must be 1..=300000".into());
    }
    if !(1..=512).contains(&options.max_actions) {
        return Err("max_actions must be 1..=512".into());
    }
    if options.bounds.is_some_and(|bounds| {
        bounds[0] > bounds[2]
            || bounds[1] > bounds[3]
            || bounds.iter().any(|value| i64::try_from(*value).is_err())
    }) {
        return Err("bounds must be an ordered inclusive [top,left,bottom,right] rectangle".into());
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Validate and observe before starting a background worker. A refusal never arms it.
pub fn prepare(target: &dyn Target, options: &Options) -> Result<Value, String> {
    validate(options)?;
    if target.cancelled() {
        return Ok(json!({"stage":"refused", "reason":"cancelled"}));
    }
    let frame = target.observe()?;
    if let Some(bounds) = options.bounds {
        let rows = frame["rows"].as_u64().ok_or("observation without rows")?;
        let cols = frame["cols"].as_u64().ok_or("observation without cols")?;
        if bounds[2] as u64 >= rows || bounds[3] as u64 >= cols {
            return Err("bounds exceed the viewport".into());
        }
    }
    let chip = match steer::chip(&frame) {
        Ok(chip) => chip,
        Err(reason) => return Ok(json!({"stage":"refused", "reason":reason})),
    };
    if options
        .bounds
        .is_some_and(|bounds| !steer::inside_bounds(steer::pos(chip), bounds))
    {
        return Ok(json!({"stage":"refused","reason":"outside_bounds"}));
    }
    Ok(json!({
        "stage":"armed", "status":"armed", "chip":chip, "steps":[],
        "last_pos":chip["pos"], "last_velocity":chip["velocity"],
        "ttl_ms":options.ttl_ms, "max_actions":options.max_actions,
        "avoid_glyphs":options.avoid, "actions_taken":0,
        "bounds":options.bounds,
        "started_at_ms":now(), "updated_at_ms":now()
    }))
}

/// Run until a bound, cancellation, loss of feedback or refusal. Each receipt
/// includes the complete bounded action log; no files or external process IDs.
pub fn worker(
    target: &dyn Target,
    options: &Options,
    stopped: &AtomicBool,
    mut receipt: Value,
    mut publish: impl FnMut(Value),
) -> Result<Value, String> {
    validate(options)?;
    if receipt["stage"] != "armed" {
        return Err("guard was not prepared".into());
    }
    receipt["steps"] = json!([]);
    receipt["actions_taken"] = json!(0);
    receipt["started_at_ms"] = json!(now());
    let identity = receipt["chip"]["marker_id"].clone();
    let started = Instant::now();
    let mut pending: Option<([i64; 2], bool, Instant)> = None;
    let mut last_dispatch_revision: Option<Value> = None;
    publish(receipt.clone());
    let reason = loop {
        if stopped.load(Ordering::Relaxed) || target.cancelled() {
            break "disarmed";
        }
        if started.elapsed() >= Duration::from_millis(options.ttl_ms) {
            break "ttl_expired";
        }
        if receipt["actions_taken"].as_u64().unwrap_or(0) >= options.max_actions {
            break "max_actions";
        }
        let frame = match target.observe() {
            Ok(frame) => frame,
            Err(_) => break "target_closed",
        };
        let wait_rev = frame["source_revision"].as_u64();
        if let Some(bounds) = options.bounds {
            if frame["rows"]
                .as_u64()
                .is_none_or(|rows| bounds[2] as u64 >= rows)
                || frame["cols"]
                    .as_u64()
                    .is_none_or(|cols| bounds[3] as u64 >= cols)
            {
                break "bounds_outside_viewport";
            }
        }
        let chip = match steer::chip(&frame) {
            Ok(chip) => chip,
            Err(reason) => break reason,
        };
        if !identity.is_null() && chip["marker_id"] != identity {
            break "missing_chip";
        }
        let pos = steer::pos(chip);
        receipt["last_pos"] = json!(pos);
        receipt["last_velocity"] = chip["velocity"].clone();
        receipt["updated_at_ms"] = json!(now());
        let waiting = if let Some((from, vertical, at)) = pending {
            let axis = if vertical { 0 } else { 1 };
            if pos[axis] == from[axis] {
                if at.elapsed() >= Duration::from_millis(250) {
                    break "turn_unconfirmed";
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if !waiting {
            pending = None;
            let decision = match options.bounds {
                Some(bounds) => steer::guard_with_bounds(
                    &frame,
                    chip,
                    &options.avoid,
                    options.max_stale_ms,
                    Some(bounds),
                ),
                None => steer::guard(&frame, chip, &options.avoid, options.max_stale_ms),
            };
            match decision {
                Err(reason) => break reason,
                Ok(None) => {}
                Ok(Some((key, reason))) => {
                    if last_dispatch_revision
                        .as_ref()
                        .is_some_and(|revision| *revision == frame["source_revision"])
                    {
                        break "stale_observation";
                    }
                    if stopped.load(Ordering::Relaxed) || target.cancelled() {
                        break "disarmed";
                    }
                    if started.elapsed() >= Duration::from_millis(options.ttl_ms) {
                        break "ttl_expired";
                    }
                    if target.key(key).is_err() {
                        break "target_closed";
                    }
                    last_dispatch_revision = frame
                        .get("source_revision")
                        .filter(|revision| !revision.is_null())
                        .cloned();
                    receipt["steps"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"at_ms":now(),"key":key,"from":pos,"reason":reason}));
                    receipt["actions_taken"] =
                        json!(receipt["actions_taken"].as_u64().unwrap() + 1);
                    pending = Some((pos, key == "Up" || key == "Down", Instant::now()));
                }
            }
        }
        publish(receipt.clone());
        if !stopped.load(Ordering::Relaxed) && !target.cancelled() {
            if let Some(rev) = wait_rev {
                target.wait_change(rev, Duration::from_millis(40));
            } else {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    receipt["stage"] = json!("stopped");
    receipt["status"] = json!("stopped");
    receipt["stop_reason"] = json!(reason);
    receipt["updated_at_ms"] = json!(now());
    publish(receipt.clone());
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fixture {
        frame: Value,
        keys: Mutex<Vec<String>>,
    }
    impl Target for Fixture {
        fn observe(&self) -> Result<Value, String> {
            Ok(self.frame.clone())
        }
        fn key(&self, key: &str) -> Result<Value, String> {
            self.keys.lock().unwrap().push(key.into());
            Ok(json!({"stage":"dispatched"}))
        }
        fn cancelled(&self) -> bool {
            false
        }
    }
    fn options() -> Options {
        Options {
            avoid: vec![],
            ttl_ms: 1000,
            max_actions: 1,
            max_stale_ms: 5000,
            bounds: None,
        }
    }
    fn fixture() -> Fixture {
        Fixture {
            frame: json!({"boxes":[{"rect":[0,0,8,8]}],"markers":[],"chips":[{"state":"active","marker_id":"one","pos":[4,7],"delta":[0,1],"wall_dist":{"along_delta":0}}]}),
            keys: Mutex::new(vec![]),
        }
    }

    #[test]
    fn bounded_worker_keeps_action_log_and_stops() {
        let target = fixture();
        let options = options();
        let initial = prepare(&target, &options).unwrap();
        let mut updates = Vec::new();
        let result = worker(
            &target,
            &options,
            &AtomicBool::new(false),
            initial,
            |value| updates.push(value),
        )
        .unwrap();
        assert_eq!(target.keys.lock().unwrap().as_slice(), &["Up"]);
        assert_eq!(result["stop_reason"], "max_actions");
        assert_eq!(result["steps"][0]["reason"], "wall_guard");
        assert_eq!(updates.last().unwrap(), &result);
    }

    #[test]
    fn disarmed_worker_never_dispatches_and_retains_stopped_receipt() {
        let target = fixture();
        let options = options();
        let initial = prepare(&target, &options).unwrap();
        let result = worker(&target, &options, &AtomicBool::new(true), initial, |_| {}).unwrap();
        assert_eq!(result["stop_reason"], "disarmed");
        assert!(target.keys.lock().unwrap().is_empty());
    }

    #[test]
    fn limits_and_ambiguous_chip_refusal() {
        for (ttl_ms, max_actions) in [(0, 1), (300001, 1), (1, 0), (1, 513)] {
            assert!(
                validate(&Options {
                    ttl_ms,
                    max_actions,
                    ..options()
                })
                .is_err()
            );
        }
        let mut target = fixture();
        target.frame["chips"] = json!([]);
        assert_eq!(
            prepare(&target, &options()).unwrap()["reason"],
            "missing_chip"
        );
    }

    #[test]
    fn bounds_validate_geometry_viewport_and_initial_marker() {
        let mut target = fixture();
        target.frame["rows"] = json!(9);
        target.frame["cols"] = json!(9);
        assert!(
            validate(&Options {
                bounds: Some([4, 1, 3, 7]),
                ..options()
            })
            .is_err()
        );
        assert!(
            prepare(
                &target,
                &Options {
                    bounds: Some([1, 1, 8, 9]),
                    ..options()
                }
            )
            .is_err()
        );
        assert_eq!(
            prepare(
                &target,
                &Options {
                    bounds: Some([1, 1, 6, 6]),
                    ..options()
                }
            )
            .unwrap()["reason"],
            "outside_bounds"
        );
        assert_eq!(
            prepare(
                &target,
                &Options {
                    bounds: Some([1, 1, 7, 7]),
                    ..options()
                }
            )
            .unwrap()["stage"],
            "armed"
        );
    }

    #[test]
    fn stationary_guard_expires_without_input() {
        let mut target = fixture();
        target.frame["chips"][0]["delta"] = json!([0, 0]);
        let options = Options {
            ttl_ms: 1,
            ..options()
        };
        let result = worker(
            &target,
            &options,
            &AtomicBool::new(false),
            prepare(&target, &options).unwrap(),
            |_| {},
        )
        .unwrap();
        assert_eq!(result["stop_reason"], "ttl_expired");
        assert!(target.keys.lock().unwrap().is_empty());
    }

    #[test]
    fn unconfirmed_turn_is_not_retried_on_an_unchanged_frame() {
        let mut target = fixture();
        target.frame["source_revision"] = json!(42);
        let options = Options {
            max_actions: 4,
            ..options()
        };
        let result = worker(
            &target,
            &options,
            &AtomicBool::new(false),
            prepare(&target, &options).unwrap(),
            |_| {},
        )
        .unwrap();
        assert_eq!(result["stop_reason"], "turn_unconfirmed");
        assert_eq!(result["actions_taken"], 1);
        assert_eq!(target.keys.lock().unwrap().as_slice(), &["Up"]);
    }
}
