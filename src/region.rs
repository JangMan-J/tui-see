//! Caller-selected terminal cells. Rectangles and all resolved coordinates are inclusive.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub type Rect = [usize; 4];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Region {
    Zone(String),
    Rect(Rect),
}

impl Region {
    pub fn parse_cli(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic() {
            return Ok(Self::Zone(s.to_owned()));
        }
        let parts: Vec<&str> = s.split(',').map(str::trim).collect();
        if parts.len() == 4 {
            let nums: Result<Vec<usize>, _> = parts.into_iter().map(|p| p.parse::<usize>()).collect();
            if let Ok(v) = nums {
                return Ok(Self::Rect([v[0], v[1], v[2], v[3]]));
            }
        }
        Err(format!("region must be a zone letter (e.g. E) or top,left,bottom,right cell integers; got {raw:?}"))
    }

    pub fn resolve(&self, rows: usize, cols: usize, zones: (usize, usize)) -> Result<Rect, String> {
        if rows == 0 || cols == 0 {
            return Err("region requires a nonempty viewport".into());
        }
        let rect = match self {
            Self::Rect(rect) => *rect,
            Self::Zone(zone) => {
                let count = zones
                    .0
                    .checked_mul(zones.1)
                    .filter(|n| (1..=26).contains(n))
                    .ok_or("zone grid must contain 1..=26 zones")?;
                let bytes = zone.as_bytes();
                if bytes.len() != 1 || !bytes[0].is_ascii_alphabetic() {
                    return Err("region zone must be one letter A-Z".into());
                }
                let index = usize::from(bytes[0].to_ascii_uppercase() - b'A');
                if index >= count {
                    return Err(format!(
                        "zone {zone:?} is outside the {}x{} grid",
                        zones.0, zones.1
                    ));
                }
                // Match the same rounded edges as the numbered-object overlay.
                rows.checked_mul(zones.0)
                    .ok_or("zone row geometry overflow")?;
                cols.checked_mul(zones.1)
                    .ok_or("zone column geometry overflow")?;
                let grid = crate::shapes::Zones::new(zones.0, zones.1, rows, cols);
                let row = index / zones.1;
                let col = index % zones.1;
                let top = grid.row_edges[row];
                let left = grid.col_edges[col];
                let bottom = grid.row_edges[row + 1]
                    .checked_sub(1)
                    .ok_or("selected zone is empty")?;
                let right = grid.col_edges[col + 1]
                    .checked_sub(1)
                    .ok_or("selected zone is empty")?;
                [top, left, bottom, right]
            }
        };
        validate(rect, rows, cols)?;
        Ok(rect)
    }
}

pub fn validate(rect: Rect, rows: usize, cols: usize) -> Result<(), String> {
    if rows == 0
        || cols == 0
        || rect[0] > rect[2]
        || rect[1] > rect[3]
        || rect[2] >= rows
        || rect[3] >= cols
    {
        return Err("region must be a nonempty in-bounds [top,left,bottom,right] rectangle".into());
    }
    Ok(())
}

pub fn contains(rect: Rect, row: usize, col: usize) -> bool {
    (rect[0]..=rect[2]).contains(&row) && (rect[1]..=rect[3]).contains(&col)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zone_edges_match_overlay_and_rectangles_are_inclusive() {
        assert_eq!(
            Region::Zone("A".into()).resolve(12, 40, (3, 4)).unwrap(),
            [0, 0, 3, 9]
        );
        assert_eq!(
            Region::Zone("l".into()).resolve(12, 40, (3, 4)).unwrap(),
            [8, 30, 11, 39]
        );
        let grid = crate::shapes::Zones::new(3, 4, 11, 41);
        for row in 0..11 {
            for col in 0..41 {
                let rect = Region::Zone(grid.at(row, col).to_string())
                    .resolve(11, 41, (3, 4))
                    .unwrap();
                assert!(contains(rect, row, col));
            }
        }
        assert_eq!(
            Region::Rect([2, 3, 2, 3]).resolve(4, 5, (3, 4)).unwrap(),
            [2, 3, 2, 3]
        );
    }
    #[test]
    fn invalid_or_empty_regions_are_rejected() {
        for region in [
            Region::Rect([2, 1, 1, 2]),
            Region::Rect([0, 0, 12, 40]),
            Region::Zone("M".into()),
            Region::Zone("AA".into()),
            Region::Zone("".into()),
        ] {
            assert!(region.resolve(12, 40, (3, 4)).is_err());
        }
        assert!(Region::Zone("A".into()).resolve(1, 1, (3, 4)).is_err());
        assert!(Region::Zone("A".into()).resolve(12, 40, (0, 4)).is_err());
        assert!(Region::Rect([0, 0, 0, 0]).resolve(0, 0, (3, 4)).is_err());
    }
    #[test]
    fn serde_accepts_only_the_two_selector_shapes() {
        assert_eq!(
            serde_json::from_str::<Region>("\"A\"").unwrap(),
            Region::Zone("A".into())
        );
        assert_eq!(
            serde_json::from_str::<Region>("[1,2,3,4]").unwrap(),
            Region::Rect([1, 2, 3, 4])
        );
        for invalid in ["[1,2,3]", "[-1,2,3,4]", "{}", "1"] {
            assert!(serde_json::from_str::<Region>(invalid).is_err());
        }
    }
}
