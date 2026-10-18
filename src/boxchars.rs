//! Box-drawing characters (U+2500–U+257F) as arms: weight per direction [left, right, up, down],
//! 0 none, 1 light, 2 heavy, 3 double. Dashed lines count as solid. Diagonals have no arms.

const TABLE: &str = concat!(
    "1100220000110022110022000011002211002200001100220101020101020202", // 2500-250F ─━│┃┄┅┆┇┈┉┊┋┌┍┎┏
    "1001200110022002011002100120022010102010102020200111021101210112", // 2510-251F ┐┑┒┓└┕┖┗┘┙┚┛├┝┞┟
    "0122022102120222101120111021101210222021201220221101210112012201", // 2520-252F ┠┡┢┣┤┥┦┧┨┩┪┫┬┭┮┯
    "1102210212022202111021101210221011202120122022201111211112112211", // 2530-253F ┰┱┲┳┴┵┶┷┸┹┺┻┼┽┾┿
    "1121111211222121122121121212222122122122122222221100220000110022", // 2540-254F ╀╁╂╃╄╅╆╇╈╉╊╋╌╍╎╏
    "3300003303010103030330011003300303100130033030101030303003110133", // 2550-255F ═║╒╓╔╕╖╗╘╙╚╛╜╝╞╟
    "0333301110333033330111033303331011303330331111333333010110011010", // 2560-256F ╠╡╢╣╤╥╦╧╨╩╪╫╬╭╮╯
    "0110000000000000100000100100000120000020020000021200001221000021", // 2570-257F ╰╱╲╳╴╵╶╷╸╹╺╻╼╽╾╿
);

pub fn arms(ch: char) -> Option<[u8; 4]> {
    let i = match ch as u32 {
        cp @ 0x2500..=0x257F => (cp - 0x2500) as usize,
        0x2014 | 0x2015 => return Some([1, 1, 0, 0]), // em dash and horizontal bar span the cell
        _ => return None,
    };
    let s = &TABLE.as_bytes()[i * 4..i * 4 + 4];
    let a = [s[0] - b'0', s[1] - b'0', s[2] - b'0', s[3] - b'0'];
    (a != [0; 4]).then_some(a)
}

pub fn is_box_char(ch: char) -> bool {
    (0x2500..=0x257F).contains(&(ch as u32))
}

#[cfg(test)]
mod tests {
    use super::arms;

    #[test]
    fn table_matches_unicode_names() {
        // [left, right, up, down]
        for (ch, want) in [
            ('─', [1, 1, 0, 0]),
            ('┃', [0, 0, 2, 2]),
            ('┌', [0, 1, 0, 1]),
            ('┘', [1, 0, 1, 0]),
            ('┞', [0, 1, 2, 1]), // UP HEAVY AND RIGHT DOWN LIGHT
            ('┪', [2, 0, 1, 2]), // UP LIGHT AND LEFT DOWN HEAVY
            ('┿', [2, 2, 1, 1]), // VERTICAL LIGHT AND HORIZONTAL HEAVY
            ('╄', [1, 2, 2, 1]), // RIGHT UP HEAVY AND LEFT DOWN LIGHT
            ('╋', [2, 2, 2, 2]),
            ('╔', [0, 3, 0, 3]),
            ('╖', [1, 0, 0, 3]), // DOWN DOUBLE AND LEFT SINGLE
            ('╪', [3, 3, 1, 1]), // VERTICAL SINGLE AND HORIZONTAL DOUBLE
            ('╬', [3, 3, 3, 3]),
            ('╰', [0, 1, 1, 0]),
            ('╼', [1, 2, 0, 0]),
            ('╿', [0, 0, 2, 1]),
        ] {
            assert_eq!(arms(ch), Some(want), "{ch}");
        }
        assert_eq!(arms('╳'), None);
        assert_eq!(arms('a'), None);
    }
}
