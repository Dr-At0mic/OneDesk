//! PC scan codes, as the protocol carries them, and Linux key codes.

/// Scan codes from the hub (PC set 1) to Linux key codes.
pub fn keycode(scan: u16, ext: bool) -> Option<u32> {
    if scan == 0xE11D {
        return Some(119);
    }
    if !ext {
        return match scan {
            1..=0x58 => Some(scan as u32),
            0x64..=0x6e => Some(183 + (scan - 0x64) as u32), // F13 to F23
            0x76 => Some(194),
            0x70 => Some(93),
            0x73 => Some(89),
            0x79 => Some(92),
            0x7b => Some(94),
            0x7d => Some(124),
            _ => None,
        };
    }
    Some(match scan {
        0x1c => 96, 0x1d => 97, 0x35 => 98, 0x37 => 99, 0x38 => 100, 0x47 => 102, 0x48 => 103, 0x49 => 104,
        0x4b => 105, 0x4d => 106, 0x4f => 107, 0x50 => 108, 0x51 => 109, 0x52 => 110, 0x53 => 111, 0x5b => 125,
        0x5c => 126, 0x5d => 127, 0x20 => 113, 0x2e => 114, 0x30 => 115, 0x10 => 165, 0x19 => 163, 0x22 => 164,
        0x24 => 166, 0x46 => 119, _ => return None,
    })
}

/// The other way round: scan code and "extended" flag of a Linux key.
pub fn scancode(key: u32) -> Option<(u16, bool)> {
    if keycode(0xE11D, false) == Some(key) {
        return Some((0xE11D, false));
    }
    [false, true].into_iter().flat_map(|e| (1..0x80).map(move |s| (s, e))).find(|&(s, e)| keycode(s, e) == Some(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_survive_the_round_trip() {
        for key in 1..200 {
            if let Some((s, e)) = scancode(key) {
                assert_eq!(keycode(s, e), Some(key));
            }
        }
        // Ctrl, Super, arrows, Delete, AltGr, Pause
        for (key, want) in [(29, (0x1d, false)), (125, (0x5b, true)), (105, (0x4b, true)), (111, (0x53, true)), (100, (0x38, true)), (119, (0xE11D, false))] {
            assert_eq!(scancode(key), Some(want));
        }
    }
}
