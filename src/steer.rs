//! Opt-in bounded axis steering; no target selection or path search.
use crate::act_at::Target;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
type Pos = [i64; 2];
pub(crate) fn pos(v: &Value) -> Pos {
    [
        v["pos"][0].as_i64().unwrap_or(-1),
        v["pos"][1].as_i64().unwrap_or(-1),
    ]
}
pub(crate) fn chip(v: &Value) -> Result<&Value, &'static str> {
    let chips: Vec<_> = v["chips"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["state"] == "active")
        .collect();
    match chips.as_slice() {
        [c] => Ok(c),
        [] => Err("missing_chip"),
        _ => Err("ambiguous_chip"),
    }
}
fn blocked(v: &Value, from: Pos, to: Pos, avoid: &[String]) -> Option<&'static str> {
    let bounds = v["boxes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let q = b["rect"].as_array()?;
            let a = [
                q[0].as_i64()?,
                q[1].as_i64()?,
                q[2].as_i64()?,
                q[3].as_i64()?,
            ];
            (from[0] > a[0] && from[0] < a[2] && from[1] > a[1] && from[1] < a[3]).then_some(a)
        })
        .min_by_key(|a| (a[2] - a[0]) * (a[3] - a[1]));
    // An unboxed chip cannot be steered safely with this interface.
    let Some(b) = bounds else {
        return Some("wall_guard");
    };
    if to[0] <= b[0] || to[0] >= b[2] || to[1] <= b[1] || to[1] >= b[3] {
        return Some("wall_guard");
    }
    if v["boxes"].as_array().into_iter().flatten().any(|b| {
        let q = &b["rect"];
        let a = [
            q[0].as_i64().unwrap(),
            q[1].as_i64().unwrap(),
            q[2].as_i64().unwrap(),
            q[3].as_i64().unwrap(),
        ];
        ((to[0] == a[0] || to[0] == a[2]) && to[1] >= a[1] && to[1] <= a[3])
            || ((to[1] == a[1] || to[1] == a[3]) && to[0] >= a[0] && to[0] <= a[2])
    }) {
        return Some("wall_guard");
    }
    if v["markers"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|m| m["state"] == "active" && pos(m) == to && avoid.iter().any(|g| m["glyph"] == *g))
    {
        return Some("avoid_guard");
    }
    None
}
fn arrow(d: Pos) -> &'static str {
    match d {
        [-1, 0] => "Up",
        [1, 0] => "Down",
        [0, -1] => "Left",
        _ => "Right",
    }
}
pub(crate) fn guard(
    v: &Value,
    c: &Value,
    avoid: &[String],
    max_stale_ms: u64,
) -> Result<Option<(&'static str, &'static str)>, &'static str> {
    guard_with_bounds(v, c, avoid, max_stale_ms, None)
}
pub(crate) fn inside_bounds(p: Pos, bounds: [usize; 4]) -> bool {
    p[0] >= 0
        && p[1] >= 0
        && (bounds[0]..=bounds[2]).contains(&(p[0] as usize))
        && (bounds[1]..=bounds[3]).contains(&(p[1] as usize))
}
pub(crate) fn guard_with_bounds(
    v: &Value,
    c: &Value,
    avoid: &[String],
    max_stale_ms: u64,
    bounds: Option<[usize; 4]>,
) -> Result<Option<(&'static str, &'static str)>, &'static str> {
    let p = pos(c);
    let mut d = [
        c["delta"][0].as_i64().unwrap_or(0),
        c["delta"][1].as_i64().unwrap_or(0),
    ];
    if bounds.is_some_and(|bounds| !inside_bounds(p, bounds)) {
        return Err("outside_bounds");
    }
    if d == [0, 0] {
        if let Some(v) = c["velocity"].as_array().filter(|v| v.len() == 2) {
            d = [v[0].as_i64().unwrap_or(0), v[1].as_i64().unwrap_or(0)];
            if d != [0, 0] && c["velocity_age_ms"].as_u64().unwrap_or(0) > max_stale_ms {
                return Err("stale_velocity");
            }
        }
    }
    if d == [0, 0] {
        return Ok(None);
    }
    if v["source_age_ms"]
        .as_u64()
        .is_some_and(|age| age > max_stale_ms)
    {
        return Err("stale_observation");
    }
    // Poll displacement can span several cells; guarding always checks the next cell.
    d = [d[0].signum(), d[1].signum()];
    let next = [p[0] + d[0], p[1] + d[1]];
    let reason = blocked(v, p, next, avoid)
        .or_else(|| {
            bounds
                .filter(|bounds| !inside_bounds(next, *bounds))
                .map(|_| "region_guard")
        })
        .or_else(|| {
            c["wall_dist"]["along_delta"]
                .as_u64()
                .or_else(|| c["wall_dist"]["along_velocity"].as_u64())
                .filter(|n| *n <= 1)
                .map(|_| "wall_guard")
        });
    let Some(reason) = reason else {
        return Ok(None);
    };
    let turns = if d[0] == 0 {
        [[-1, 0], [1, 0]]
    } else {
        [[0, -1], [0, 1]]
    };
    for turn in turns {
        let next = [p[0] + turn[0], p[1] + turn[1]];
        if bounds.is_none_or(|bounds| inside_bounds(next, bounds))
            && blocked(v, p, next, avoid).is_none()
        {
            return Ok(Some((arrow(turn), reason)));
        }
    }
    Err("blocked")
}
fn result(stage: &str, reason: Option<&str>, steps: &[Value], at: Option<Pos>) -> Value {
    json!({"stage":stage,"reason":reason,"steps":steps,"at":at,"key_fired":!steps.is_empty(),"effect":"unknown"})
}
pub fn steer(
    control: &dyn Target,
    target: Option<[usize; 2]>,
    avoid: &[String],
    safe_hold: bool,
    timeout_ms: u64,
    _max_stale_ms: u64,
    arm_guard: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    if timeout_ms == 0 || timeout_ms > 60000 {
        return Err("timeout_ms must be 1..=60000".into());
    }
    if target.is_none() && !safe_hold {
        return Err("give row/col or safe_hold".into());
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut steps = Vec::new();
    let mut pending: Option<Pos> = None;
    let mut identity = None;
    let target = target.map(|p| [p[0] as i64, p[1] as i64]);
    let mut arrived = false;
    loop {
        if control.cancelled() {
            return Ok(result("refused", Some("cancelled"), &steps, None));
        }
        let v = control.observe()?;
        let c = match chip(&v) {
            Ok(c) => c,
            Err(r) => return Ok(result("refused", Some(r), &steps, None)),
        };
        let p = pos(c);
        if let Some(id) = &identity {
            if c["marker_id"] != *id {
                return Ok(result("refused", Some("missing_chip"), &steps, Some(p)));
            }
        } else {
            identity = Some(c["marker_id"].clone());
        }
        if Instant::now() >= deadline {
            return Ok(result(
                if arrived || target.is_none() {
                    "held"
                } else {
                    "refused"
                },
                if arrived || target.is_none() {
                    None
                } else {
                    Some("timeout")
                },
                &steps,
                Some(p),
            ));
        }
        if target == Some(p) {
            arrived = true;
        }
        if arrived || target.is_none() {
            if !safe_hold {
                return Ok(result("arrived", None, &steps, Some(p)));
            }
            if control.cancelled() {
                return Ok(result("refused", Some("cancelled"), &steps, Some(p)));
            }
            let armed = arm_guard()?;
            let mut receipt = result("arrived", None, &steps, Some(p));
            receipt["guard_armed"] = json!(armed["stage"] == "armed");
            receipt["guard"] = armed.clone();
            if armed["stage"] != "armed" {
                receipt["stage"] = json!("refused");
                receipt["reason"] = armed["reason"].clone();
            }
            return Ok(receipt);
        } else if pending != Some(p) {
            let t = target.unwrap();
            let direction = (0..2).filter(|axis| p[*axis] != t[*axis]).find_map(|axis| {
                let mut d = [0, 0];
                d[axis] = (t[axis] - p[axis]).signum();
                blocked(&v, p, [p[0] + d[0], p[1] + d[1]], avoid)
                    .is_none()
                    .then_some(d)
            });
            let Some(d) = direction else {
                return Ok(result("refused", Some("blocked"), &steps, Some(p)));
            };
            let key = arrow(d);
            if control.cancelled() {
                return Ok(result("refused", Some("cancelled"), &steps, Some(p)));
            }
            control.key(key)?;
            steps.push(json!({"key":key,"from":p,"reason":"target_axis"}));
            pending = Some(p);
        }
        let rev = v["source_revision"].as_u64().unwrap_or(0);
        control.wait_change(rev, deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(25)));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn frame() -> Value {
        json!({"boxes":[{"rect":[0,0,8,8]}],"markers":[],"chips":[{"state":"active","pos":[4,7],"delta":[0,1],"wall_dist":{"along_delta":0}}]})
    }
    #[test]
    fn stationary_velocity_guards_and_stale_velocity_refuses() {
        let mut v = frame();
        v["boxes"][0]["rect"] = json!([3, 0, 28, 81]);
        v["chips"][0] = json!({"state":"active","pos":[24,80],"delta":[0,0],"velocity":[0,1],"velocity_age_ms":20,"wall_dist":{"along_delta":null,"along_velocity":0}});
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &[], 5000),
            Ok(Some(("Up", "wall_guard")))
        );
        v["chips"][0]["velocity_age_ms"] = json!(5000);
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &[], 5000),
            Ok(Some(("Up", "wall_guard")))
        );
        v["chips"][0]["velocity_age_ms"] = json!(5001);
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &[], 5000),
            Err("stale_velocity")
        );
    }
    #[test]
    fn multi_cell_displacement_checks_adjacent_avoid() {
        let mut v = frame();
        v["chips"][0]["pos"] = json!([4, 4]);
        v["chips"][0]["delta"] = json!([0, 3]);
        v["chips"][0]["wall_dist"] = json!({});
        v["markers"] = json!([{"state":"active","pos":[4,5],"glyph":"^"}]);
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &["^".into()], 5000),
            Ok(Some(("Up", "avoid_guard")))
        );
    }
    #[test]
    fn perpendicular_turn_skips_blocked_cell_and_refuses_trap() {
        let mut v = frame();
        v["markers"] = json!([{"state":"active","pos":[3,7],"glyph":"^"}]);
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &["^".into()], 5000),
            Ok(Some(("Down", "wall_guard")))
        );
        v["markers"]
            .as_array_mut()
            .unwrap()
            .push(json!({"state":"active","pos":[5,7],"glyph":"^"}));
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &["^".into()], 5000),
            Err("blocked")
        );
    }
    #[test]
    fn refuses_missing_or_ambiguous() {
        assert_eq!(chip(&json!({"chips":[]})), Err("missing_chip"));
        assert_eq!(
            chip(&json!({"chips":[{"state":"active"},{"state":"active"}]})),
            Err("ambiguous_chip")
        );
    }
    #[test]
    fn wall_and_avoid_guard_turn_once() {
        let mut v = frame();
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &[], 5000),
            Ok(Some(("Up", "wall_guard")))
        );
        v["chips"][0]["pos"] = json!([4, 4]);
        v["chips"][0]["wall_dist"]["along_delta"] = json!(3);
        v["markers"] = json!([{"state":"active","pos":[4,5],"glyph":"x"}]);
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &["x".into()], 5000),
            Ok(Some(("Up", "avoid_guard")))
        );
        assert_eq!(guard(&v, chip(&v).unwrap(), &[], 5000), Ok(None));
        assert_eq!(blocked(&v, [4, 7], [4, 8], &[]), Some("wall_guard"));
    }

    #[test]
    fn region_turns_preserve_wall_and_glyph_checks_and_default_behavior() {
        let mut v = frame();
        v["chips"][0]["pos"] = json!([4, 4]);
        v["chips"][0]["wall_dist"] = json!({"along_delta":3});
        let c = chip(&v).unwrap();
        assert_eq!(guard(&v, c, &[], 5000), Ok(None));
        assert_eq!(
            guard_with_bounds(&v, c, &[], 5000, Some([2, 2, 6, 4])),
            Ok(Some(("Up", "region_guard")))
        );
        assert_eq!(
            guard_with_bounds(&v, c, &[], 5000, Some([4, 2, 4, 4])),
            Err("blocked")
        );
        assert_eq!(
            guard_with_bounds(&v, c, &[], 5000, Some([2, 2, 3, 4])),
            Err("outside_bounds")
        );
        v["markers"] = json!([{"state":"active","pos":[3,4],"glyph":"^"}]);
        assert_eq!(
            guard_with_bounds(
                &v,
                chip(&v).unwrap(),
                &["^".into()],
                5000,
                Some([2, 2, 6, 4])
            ),
            Ok(Some(("Down", "region_guard")))
        );
    }

    #[test]
    fn safe_hold_arms_persistent_guard_after_arrival() {
        struct Fixture;
        impl Target for Fixture {
            fn observe(&self) -> Result<Value, String> {
                Ok(frame())
            }
            fn key(&self, _: &str) -> Result<Value, String> {
                panic!("already at target")
            }
            fn cancelled(&self) -> bool {
                false
            }
        }
        let mut armed = false;
        let result = steer(&Fixture, Some([4, 7]), &[], true, 1000, 5000, || {
            armed = true;
            Ok(json!({"stage":"armed","ttl_ms":60000,"max_actions":64}))
        })
        .unwrap();
        assert!(armed);
        assert_eq!(result["guard_armed"], true);
        assert_eq!(result["stage"], "arrived");
        assert_eq!(result["guard"]["ttl_ms"], 60000);
    }

    #[test]
    fn old_source_frame_refuses_even_with_nonzero_delta() {
        let mut v = frame();
        v["source_age_ms"] = json!(501);
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &[], 500),
            Err("stale_observation")
        );
        v["source_age_ms"] = json!(500);
        assert_eq!(
            guard(&v, chip(&v).unwrap(), &[], 500),
            Ok(Some(("Up", "wall_guard")))
        );
    }
}
