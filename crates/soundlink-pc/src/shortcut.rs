//! Key combination that mutes from any window.

use std::fmt;

pub const VK_BACK: u32 = 0x08;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_DELETE: u32 = 0x2E;

/// Modifier keys in the order they are written, with the bit `RegisterHotKey` uses for each.
const MODIFIERS: [(u32, &str); 4] = [(2, "Ctrl"), (1, "Alt"), (4, "Shift"), (8, "Win")];
const SHIFT: u32 = 4;

/// Keys that are neither a letter, a digit nor a function key.
const NAMED_KEYS: [(u32, &str); 12] = [
    (0x13, "Pause"),
    (0x20, "Space"),
    (0x21, "PgUp"),
    (0x22, "PgDn"),
    (0x23, "End"),
    (0x24, "Home"),
    (0x25, "Left"),
    (0x26, "Up"),
    (0x27, "Right"),
    (0x28, "Down"),
    (0x2D, "Insert"),
    (0x91, "ScrLk"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub mods: u32,
    pub key: u32,
}

fn key_name(key: u32) -> Option<String> {
    match key {
        0x30..=0x39 | 0x41..=0x5A => Some((key as u8 as char).to_string()),
        0x60..=0x69 => Some(format!("Num{}", key - 0x60)),
        0x70..=0x87 => Some(format!("F{}", key - 0x6F)),
        _ => NAMED_KEYS.iter().find(|(k, _)| *k == key).map(|(_, name)| name.to_string()),
    }
}

/// Bit of a modifier key, from its virtual key code.
pub fn modifier_of(key: u32) -> Option<u32> {
    match key {
        0x10 | 0xA0 | 0xA1 => Some(SHIFT),
        0x11 | 0xA2 | 0xA3 => Some(2),
        0x12 | 0xA4 | 0xA5 => Some(1),
        0x5B | 0x5C => Some(8),
        _ => None,
    }
}

/// The modifiers held down so far, as the start of a shortcut.
pub fn modifiers_label(mods: u32) -> String {
    MODIFIERS.iter().filter(|(bit, _)| mods & bit != 0).map(|(_, name)| format!("{name}+")).collect()
}

impl Shortcut {
    pub const DEFAULT: Self = Self { mods: 2 | 1, key: b'M' as u32 };

    /// A combination that does not get in the way of typing: Ctrl, Alt or Win with a key, or a function key.
    pub fn new(mods: u32, key: u32) -> Option<Self> {
        let types_nothing = matches!(key, 0x70..=0x87 | 0x13 | 0x91);
        (key_name(key).is_some() && (mods & !SHIFT != 0 || types_nothing)).then_some(Self { mods, key })
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let name = parts.pop()?;
        let mut mods = 0;
        for part in parts {
            mods |= MODIFIERS.iter().find(|(_, m)| *m == part)?.0;
        }
        (1..=0xFE).find(|&key| key_name(key).as_deref() == Some(name)).and_then(|key| Self::new(mods, key))
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", modifiers_label(self.mods), key_name(self.key).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_keys_convert_both_ways() {
        assert_eq!(Shortcut::DEFAULT.to_string(), "Ctrl+Alt+M");
        for mods in 0..16 {
            for key in 0..=0xFF {
                if let Some(shortcut) = Shortcut::new(mods, key) {
                    assert_eq!(Shortcut::parse(&shortcut.to_string()), Some(shortcut));
                }
            }
        }
        for bad in ["", "off", "Ctrl", "Ctrl+", "Hyper+M", "M", "Shift+M"] {
            assert_eq!(Shortcut::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn plain_typing_is_not_a_shortcut() {
        assert_eq!(Shortcut::new(0, b'A' as u32), None);
        assert_eq!(Shortcut::new(SHIFT, 0x31), None);
        assert!(Shortcut::new(0, 0x78).is_some());
        assert_eq!(Shortcut::new(2, VK_ESCAPE), None);
    }
}
