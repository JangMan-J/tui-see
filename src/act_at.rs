//! Marker-verified navigation. No application rules or dead-reckoned cursor state.
use std::time::{Duration, Instant};
use serde_json::{json, Value};
use crate::{eye, interact};
type Pos = [usize; 2];

fn candidates(value: &Value) -> Vec<Pos> {
    value["chips"].as_array().into_iter().flatten().filter_map(|v| Some([v["rect"][0].as_u64()? as usize,v["rect"][1].as_u64()? as usize])).collect()
}
fn initial(points: &[Pos], hint: Option<Pos>) -> Result<Pos, &'static str> {
    if points.is_empty() { return Err("missing_chip"); }
    if let Some(p) = hint { return if points.contains(&p) { Ok(p) } else { Err("missing_chip") }; }
    if points.len() == 1 { Ok(points[0]) } else { Err("ambiguous_chip") }
}
fn valid_move(old: Pos, new: Pos, target: Pos, axis: usize, stride: Option<usize>) -> bool {
    let other = 1-axis;
    new[other] == old[other] && new[axis] != old[axis]
        && if target[axis] > old[axis] { new[axis] > old[axis] && new[axis] <= target[axis] } else { new[axis] < old[axis] && new[axis] >= target[axis] }
        && stride.is_none_or(|s| old[axis].abs_diff(new[axis]) == s)
}
fn after(points: &[Pos], old: Pos, target: Pos, axis: usize, stride: Option<usize>) -> Result<Pos, &'static str> {
    if points.is_empty() { return Err("missing_chip"); }
    if points.len() == 1 { return Ok(points[0]); }
    // Previous position can identify an unchanged frame. Otherwise only a unique
    // candidate along the commanded ray is usable; never choose by screen order.
    let moved: Vec<_> = points.iter().copied().filter(|p| valid_move(old,*p,target,axis,stride)).collect();
    match moved.as_slice() {
        [p] if !points.contains(&old) => Ok(*p),
        [] if points.contains(&old) => Ok(old),
        _ => Err("ambiguous_chip"),
    }
}
fn refusal(session: Option<&str>, pane: &str, reason: &str, from: Option<Pos>, at: Option<Pos>, target: Pos, steps: &[Value]) -> Value {
    json!({"stage":"refused","reason":reason,"session":session,"pane":pane,"from":from,"at":at,"target":target,"steps":steps,"key_fired":false})
}

#[allow(clippy::too_many_arguments)]
pub fn act_at(session: Option<&str>, pane: &str, row: usize, col: usize, key: Option<&str>, from: Option<Pos>, step_row: Option<usize>, step_col: Option<usize>, timeout_ms: u64) -> Result<Value,String> {
    if timeout_ms == 0 || timeout_ms > 60_000 { return Err("timeout_ms must be 1..=60000".into()); }
    if step_row == Some(0) || step_col == Some(0) { return Err("step sizes must be positive".into()); }
    if let Some(k) = key { if k.trim().is_empty() || k.len()>64 || k.chars().any(char::is_control) { return Err("invalid key name".into()); } }
    let pane = interact::target(session,pane)?.id;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let target = [row,col];
    let mut steps = Vec::new();
    let mut current = match initial(&candidates(&eye::observe(session,&pane)?),from) {
        Ok(p) => p,
        Err(reason) => return Ok(refusal(session,&pane,reason,from,None,target,&steps)),
    };
    let start = current;
    loop {
        if Instant::now() >= deadline { return Ok(refusal(session,&pane,"timeout",Some(start),Some(current),target,&steps)); }
        // Re-observe before *every* dispatch, including the optional arrival key.
        let live = candidates(&eye::observe(session,&pane)?);
        if live.is_empty() { return Ok(refusal(session,&pane,"missing_chip",Some(start),None,target,&steps)); }
        if !live.contains(&current) { return Ok(refusal(session,&pane,if live.len()>1 {"ambiguous_chip"} else {"diverged"},Some(start),live.first().copied(),target,&steps)); }
        if Instant::now() >= deadline { return Ok(refusal(session,&pane,"timeout",Some(start),Some(current),target,&steps)); }
        if current == target {
            let mut receipt = if let Some(k) = key { interact::input(session,&pane,&[k.into()],None)? } else { json!({"stage":"arrived","effect":"unknown","pane":pane,"session":session}) };
            receipt["verified_arrival"] = json!(current);
            receipt["steps"] = json!(steps);
            return Ok(receipt);
        }
        let axis = if current[0] != target[0] {0} else {1};
        let arrow = match (axis,target[axis] > current[axis]) {(0,true)=>"Down",(0,false)=>"Up",(1,true)=>"Right",_=>"Left"};
        let stride = if axis==0 {step_row} else {step_col};
        interact::input(session,&pane,&[arrow.into()],None)?;
        let old = current;
        let step_deadline = (Instant::now()+Duration::from_millis(300)).min(deadline);
        loop {
            let points = candidates(&eye::observe(session,&pane)?);
            let next = match after(&points,old,target,axis,stride) {
                Ok(p)=>p,
                Err(reason)=>return Ok(refusal(session,&pane,reason,Some(start),None,target,&steps)),
            };
            if next != old {
                steps.push(json!({"key":arrow,"from":old,"at":next}));
                if !valid_move(old,next,target,axis,stride) { return Ok(refusal(session,&pane,"diverged",Some(start),Some(next),target,&steps)); }
                current=next;
                break;
            }
            if Instant::now() >= step_deadline {
                steps.push(json!({"key":arrow,"from":old,"at":next}));
                return Ok(refusal(session,&pane,if Instant::now()>=deadline {"timeout"} else {"clamped"},Some(start),Some(next),target,&steps));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn chip_selection_refuses_ambiguity_and_loss() {
        assert_eq!(initial(&[],None),Err("missing_chip"));
        assert_eq!(initial(&[[4,1],[4,3]],None),Err("ambiguous_chip"));
        assert_eq!(initial(&[[4,1],[4,3]],Some([4,3])),Ok([4,3]));
        assert_eq!(after(&[[4,3],[4,5]],[4,1],[4,7],1,None),Err("ambiguous_chip"));
        assert_eq!(after(&[[4,3],[8,2]],[4,1],[4,7],1,None),Ok([4,3]));
    }
    #[test] fn movement_accepts_spaced_cells_not_overshoot_or_wrong_axis() {
        assert!(valid_move([4,1],[4,3],[4,7],1,None));
        assert!(!valid_move([4,1],[4,9],[4,7],1,None));
        assert!(!valid_move([4,3],[4,1],[4,7],1,None));
        assert!(!valid_move([4,1],[5,3],[4,7],1,None));
        assert!(!valid_move([4,1],[4,1],[4,7],1,None));
        assert!(valid_move([4,1],[4,3],[4,7],1,Some(2)));
        assert!(!valid_move([4,1],[4,3],[4,7],1,Some(1)));
    }
}
