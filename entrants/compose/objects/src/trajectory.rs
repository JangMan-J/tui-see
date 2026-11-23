//! Compact two-frame single-cell correspondences, not inferred application identity.
use std::collections::BTreeSet;
use serde_json::Value;
use crate::{diff::Out, grid::{Grid, Style, area, escape_text}};

fn single(g: &Grid, r: usize, c: usize) -> bool {
    let x = g.at(r,c);
    !x.blank() && !x.exempt() && g.display_end(r,c)==c &&
    (g.objects.as_ref().is_some_and(|os| os.iter().any(|o| o.is_leaf() && o.rect==[r,c,r,c])) ||
     ((c==0 || g.at(r,c-1).blank() || g.at(r,c-1).exempt()) &&
      (c+1==g.cols || g.at(r,c+1).blank() || g.at(r,c+1).exempt())))
}

pub fn items(base: &Grid, cur: &Grid, changed: &mut BTreeSet<(usize,usize)>, transients: &[Value], theme: &Style) -> Vec<Out> {
    let mut pairs = Vec::new();
    for &(r,c) in changed.iter() {
        if !single(cur,r,c) { continue; }
        for &(a,b) in changed.iter() {
            let Some(old) = base.get(a,b) else { continue };
            if (a,b)==(r,c) || !single(base,a,b) || !cur.at(a,b).blank() { continue; }
            if old.ch==cur.at(r,c).ch {
                // Only suppress style prose when the source restored the ordinary background.
                if cur.at(a,b).style != *theme { continue; }
                pairs.push((r.abs_diff(a)+c.abs_diff(b),a,b,r,c));
            }
        }
    }
    pairs.sort_unstable();
    let mut out = Vec::new();
    for (_,a,b,r,c) in pairs {
        if !changed.contains(&(a,b)) || !changed.contains(&(r,c)) { continue; }
        let glyph = &cur.at(r,c).ch;
        let mut text = format!("current marker \"{}\" [{a},{b}]->[{r},{c}]; baseline [{a},{b}] now blank; delta [{},{}]",escape_text(glyph),r as i64-a as i64,c as i64-b as i64);
        if base.at(a,b).style != cur.at(r,c).style { text.push_str("; appearance changed"); }
        let via: Vec<String> = transients.iter().filter(|t| t["text"].as_str()==Some(glyph.as_str()))
            .filter_map(|t| { let q=t["rect"].as_array()?; (q.len()==4 && q[0]==q[2] && q[1]==q[3]).then(|| format!("[{},{}]",q[0],q[1])) }).collect();
        if !via.is_empty() { text.push_str(&format!("; via {} (transient styles unknown)",via.join(","))); }
        if let Some(old) = base.get(r,c).filter(|x| !x.blank() && x.ch!=*glyph) {
            text.push_str(&format!("; occluded \"{}\" at [{r},{c}]",escape_text(&old.ch)));
        }
        if let Some(o) = cur.objects.as_ref().into_iter().flatten().filter(|o| o.kind=="box" && o.rect[0]<r && o.rect[1]<c && r<o.rect[2] && c<o.rect[3]).min_by_key(|o| area(&o.rect)) {
            let [r0,c0,r1,c1]=o.rect;
            text.push_str(&format!("; wall_dist {{up:{},down:{},left:{},right:{}}}",r-r0-1,r1-r-1,c-c0-1,c1-c-1));
        }
        // Very long transient lists retain their separate history items instead.
        if text.len()>1900 { continue; }
        changed.remove(&(a,b)); changed.remove(&(r,c));
        out.push(Out{text,rect:Some([r,c,r,c]),state:"current"});
    }
    out
}
