//! Marker-verified navigation. No application rules or dead-reckoned cursor state.
use serde_json::{Value, json};
use std::time::{Duration, Instant};
/// Feedback and input for one caller-owned terminal. Implementations serialize
/// input with session shutdown and never redirect to another target.
pub trait Target: Send + Sync {
    fn observe(&self) -> Result<Value, String>;
    fn key(&self, key: &str) -> Result<Value, String>;
    fn cancelled(&self) -> bool;
    fn wait_change(&self, _after_revision: u64, timeout: Duration) {
        std::thread::sleep(timeout.min(Duration::from_millis(10)));
    }
}
type Pos = [usize; 2];

fn candidates(value: &Value) -> Vec<Pos> {
    value["chips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            Some([
                v["rect"][0].as_u64()? as usize,
                v["rect"][1].as_u64()? as usize,
            ])
        })
        .collect()
}
fn initial(points: &[Pos], hint: Option<Pos>) -> Result<Pos, &'static str> {
    if points.is_empty() {
        return Err("missing_chip");
    }
    if let Some(p) = hint {
        return if points.contains(&p) {
            Ok(p)
        } else {
            Err("missing_chip")
        };
    }
    if points.len() == 1 {
        Ok(points[0])
    } else {
        Err("ambiguous_chip")
    }
}
fn valid_move(old: Pos, new: Pos, target: Pos, axis: usize, stride: Option<usize>) -> bool {
    let other = 1 - axis;
    new[other] == old[other]
        && new[axis] != old[axis]
        && if target[axis] > old[axis] {
            new[axis] > old[axis] && new[axis] <= target[axis]
        } else {
            new[axis] < old[axis] && new[axis] >= target[axis]
        }
        && stride.is_none_or(|s| old[axis].abs_diff(new[axis]) == s)
}
fn after(
    points: &[Pos],
    old: Pos,
    target: Pos,
    axis: usize,
    stride: Option<usize>,
) -> Result<Pos, &'static str> {
    if points.is_empty() {
        return Err("missing_chip");
    }
    if points.len() == 1 {
        return Ok(points[0]);
    }
    // Previous position can identify an unchanged frame. Otherwise only a unique
    // candidate along the commanded ray is usable; never choose by screen order.
    let moved: Vec<_> = points
        .iter()
        .copied()
        .filter(|p| valid_move(old, *p, target, axis, stride))
        .collect();
    match moved.as_slice() {
        [p] if !points.contains(&old) => Ok(*p),
        [] if points.contains(&old) => Ok(old),
        _ => Err("ambiguous_chip"),
    }
}
fn refusal(
    reason: &str,
    from: Option<Pos>,
    at: Option<Pos>,
    target: Pos,
    steps: &[Value],
) -> Value {
    json!({"stage":"refused","reason":reason,"from":from,"at":at,"target":target,"steps":steps,"key_fired":false})
}

#[allow(clippy::too_many_arguments)]
pub fn act_at(
    control: &dyn Target,
    row: usize,
    col: usize,
    key: Option<&str>,
    from: Option<Pos>,
    step_row: Option<usize>,
    step_col: Option<usize>,
    timeout_ms: u64,
) -> Result<Value, String> {
    if timeout_ms == 0 || timeout_ms > 60_000 {
        return Err("timeout_ms must be 1..=60000".into());
    }
    if step_row == Some(0) || step_col == Some(0) {
        return Err("step sizes must be positive".into());
    }
    if let Some(k) = key {
        if k.trim().is_empty() || k.len() > 64 || k.chars().any(char::is_control) {
            return Err("invalid key name".into());
        }
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let target = [row, col];
    let mut steps = Vec::new();
    let mut current = match initial(&candidates(&control.observe()?), from) {
        Ok(p) => p,
        Err(reason) => return Ok(refusal(reason, from, None, target, &steps)),
    };
    let start = current;
    loop {
        if control.cancelled() {
            return Ok(refusal(
                "cancelled",
                Some(start),
                Some(current),
                target,
                &steps,
            ));
        }
        if Instant::now() >= deadline {
            return Ok(refusal(
                "timeout",
                Some(start),
                Some(current),
                target,
                &steps,
            ));
        }
        // Re-observe before *every* dispatch, including the optional arrival key.
        let live = candidates(&control.observe()?);
        if live.is_empty() {
            return Ok(refusal("missing_chip", Some(start), None, target, &steps));
        }
        if !live.contains(&current) {
            return Ok(refusal(
                if live.len() > 1 {
                    "ambiguous_chip"
                } else {
                    "diverged"
                },
                Some(start),
                live.first().copied(),
                target,
                &steps,
            ));
        }
        if Instant::now() >= deadline {
            return Ok(refusal(
                "timeout",
                Some(start),
                Some(current),
                target,
                &steps,
            ));
        }
        if control.cancelled() {
            return Ok(refusal(
                "cancelled",
                Some(start),
                Some(current),
                target,
                &steps,
            ));
        }
        if current == target {
            let mut receipt = if let Some(k) = key {
                control.key(k)?
            } else {
                json!({"stage":"arrived","effect":"unknown"})
            };
            receipt["verified_arrival"] = json!(current);
            receipt["steps"] = json!(steps);
            return Ok(receipt);
        }
        let axis = if current[0] != target[0] { 0 } else { 1 };
        let arrow = match (axis, target[axis] > current[axis]) {
            (0, true) => "Down",
            (0, false) => "Up",
            (1, true) => "Right",
            _ => "Left",
        };
        let stride = if axis == 0 { step_row } else { step_col };
        control.key(arrow)?;
        let old = current;
        let step_deadline = (Instant::now() + Duration::from_millis(300)).min(deadline);
        loop {
            if control.cancelled() {
                return Ok(refusal(
                    "cancelled",
                    Some(start),
                    Some(current),
                    target,
                    &steps,
                ));
            }
            let obs = control.observe()?;
            let points = candidates(&obs);
            let next = match after(&points, old, target, axis, stride) {
                Ok(p) => p,
                Err(reason) => return Ok(refusal(reason, Some(start), None, target, &steps)),
            };
            if next != old {
                steps.push(json!({"key":arrow,"from":old,"at":next}));
                if !valid_move(old, next, target, axis, stride) {
                    return Ok(refusal("diverged", Some(start), Some(next), target, &steps));
                }
                current = next;
                break;
            }
            if Instant::now() >= step_deadline {
                steps.push(json!({"key":arrow,"from":old,"at":next}));
                return Ok(refusal(
                    if Instant::now() >= deadline {
                        "timeout"
                    } else {
                        "clamped"
                    },
                    Some(start),
                    Some(next),
                    target,
                    &steps,
                ));
            }
            let rev = obs["source_revision"].as_u64().unwrap_or(0);
            control.wait_change(rev, step_deadline.saturating_duration_since(Instant::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fixture {
        pos: Mutex<Pos>,
        keys: Mutex<Vec<String>>,
        stride: usize,
    }
    impl Target for Fixture {
        fn observe(&self) -> Result<Value, String> {
            let [row, col] = *self.pos.lock().unwrap();
            Ok(json!({"chips":[{"rect":[row,col,row,col]}]}))
        }
        fn key(&self, key: &str) -> Result<Value, String> {
            self.keys.lock().unwrap().push(key.into());
            if key == "Right" {
                self.pos.lock().unwrap()[1] += self.stride;
            }
            Ok(json!({"stage":"dispatched","effect":"unknown"}))
        }
        fn cancelled(&self) -> bool {
            false
        }
    }

    #[test]
    fn arrival_key_fires_only_after_verified_position() {
        let target = Fixture {
            pos: Mutex::new([1, 1]),
            keys: Mutex::new(vec![]),
            stride: 1,
        };
        let result = act_at(&target, 1, 3, Some("Enter"), None, None, None, 1000).unwrap();
        assert_eq!(result["verified_arrival"], json!([1, 3]));
        assert_eq!(
            target.keys.lock().unwrap().as_slice(),
            &["Right", "Right", "Enter"]
        );
        let target = Fixture {
            pos: Mutex::new([1, 1]),
            keys: Mutex::new(vec![]),
            stride: 2,
        };
        let result = act_at(&target, 1, 2, Some("Enter"), None, None, None, 1000).unwrap();
        assert_eq!(result["reason"], "diverged");
        assert_eq!(target.keys.lock().unwrap().as_slice(), &["Right"]);
    }
    #[test]
    fn chip_selection_refuses_ambiguity_and_loss() {
        assert_eq!(initial(&[], None), Err("missing_chip"));
        assert_eq!(initial(&[[4, 1], [4, 3]], None), Err("ambiguous_chip"));
        assert_eq!(initial(&[[4, 1], [4, 3]], Some([4, 3])), Ok([4, 3]));
        assert_eq!(
            after(&[[4, 3], [4, 5]], [4, 1], [4, 7], 1, None),
            Err("ambiguous_chip")
        );
        assert_eq!(
            after(&[[4, 3], [8, 2]], [4, 1], [4, 7], 1, None),
            Ok([4, 3])
        );
    }
    #[test]
    fn movement_accepts_spaced_cells_not_overshoot_or_wrong_axis() {
        assert!(valid_move([4, 1], [4, 3], [4, 7], 1, None));
        assert!(!valid_move([4, 1], [4, 9], [4, 7], 1, None));
        assert!(!valid_move([4, 3], [4, 1], [4, 7], 1, None));
        assert!(!valid_move([4, 1], [5, 3], [4, 7], 1, None));
        assert!(!valid_move([4, 1], [4, 1], [4, 7], 1, None));
        assert!(valid_move([4, 1], [4, 3], [4, 7], 1, Some(2)));
        assert!(!valid_move([4, 1], [4, 3], [4, 7], 1, Some(1)));
    }
}
