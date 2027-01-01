//! Caret and selection of the text field in use.

use core::ops::Range;

pub const VK_END: usize = 0x23;
pub const VK_HOME: usize = 0x24;
pub const VK_LEFT: usize = 0x25;
pub const VK_RIGHT: usize = 0x27;
pub const VK_DELETE: usize = 0x2E;

/// What a field takes.
#[derive(Clone, Copy)]
pub struct Limits {
    pub allowed: fn(char) -> bool,
    pub max_bytes: usize,
}

/// Byte positions in the text. Everything between the two is selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub caret: usize,
    anchor: usize,
}

impl Cursor {
    pub fn all(text: &str) -> Self {
        Self { caret: text.len(), anchor: 0 }
    }

    pub fn selection(self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    /// Moves the caret. `select` keeps the other end of the selection where it is.
    pub fn move_to(&mut self, at: usize, select: bool) {
        self.caret = at;
        if !select {
            self.anchor = at;
        }
    }

    /// Handles a key that moves or deletes. Returns whether it is one.
    pub fn key(&mut self, text: &mut String, key: usize, select: bool) -> bool {
        let before = text[..self.caret].chars().next_back().map_or(0, char::len_utf8);
        let after = text[self.caret..].chars().next().map_or(0, char::len_utf8);
        let selection = self.selection();
        match key {
            // Without Shift, an arrow goes to the end of the selection instead of past it.
            VK_LEFT if !select && !selection.is_empty() => self.move_to(selection.start, false),
            VK_RIGHT if !select && !selection.is_empty() => self.move_to(selection.end, false),
            VK_LEFT => self.move_to(self.caret - before, select),
            VK_RIGHT => self.move_to(self.caret + after, select),
            VK_HOME => self.move_to(0, select),
            VK_END => self.move_to(text.len(), select),
            VK_DELETE => {
                if selection.is_empty() {
                    self.move_to(self.caret + after, true);
                }
                self.delete(text);
            }
            _ => return false,
        }
        true
    }

    pub fn backspace(&mut self, text: &mut String) {
        if self.selection().is_empty() {
            let before = text[..self.caret].chars().next_back().map_or(0, char::len_utf8);
            self.move_to(self.caret - before, true);
        }
        self.delete(text);
    }

    /// Removes the selection.
    pub fn delete(&mut self, text: &mut String) {
        let selection = self.selection();
        text.replace_range(selection.clone(), "");
        self.move_to(selection.start, false);
    }

    /// Puts the part of `typed` that the field takes in the place of the selection.
    pub fn insert(&mut self, text: &mut String, typed: &str, limits: Limits) -> bool {
        let mut typed = typed.chars().filter(|c| (limits.allowed)(*c)).peekable();
        if typed.peek().is_none() {
            return false;
        }
        self.delete(text);
        for c in typed {
            if text.len() + c.len_utf8() > limits.max_bytes {
                break;
            }
            text.insert(self.caret, c);
            self.move_to(self.caret + c.len_utf8(), false);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANY: Limits = Limits { allowed: |c| !c.is_control(), max_bytes: 12 };
    const DIGITS: Limits = Limits { allowed: |c| c.is_ascii_digit(), max_bytes: 5 };

    #[test]
    fn typing_goes_to_the_caret_and_replaces_the_selection() {
        let mut text = String::from("거실");
        let mut cursor = Cursor::default();
        cursor.move_to(text.len(), false);
        assert!(cursor.key(&mut text, VK_LEFT, false));
        cursor.insert(&mut text, "a", ANY);
        assert_eq!((text.as_str(), cursor.caret), ("거a실", 4));
        cursor.key(&mut text, VK_HOME, true);
        assert_eq!(&text[cursor.selection()], "거a");
        cursor.insert(&mut text, "침", ANY);
        assert_eq!((text.as_str(), cursor.selection()), ("침실", 3..3));
        cursor = Cursor::all(&text);
        cursor.backspace(&mut text);
        assert_eq!((text.as_str(), cursor), ("", Cursor::default()));
    }

    #[test]
    fn keys_stop_at_the_ends() {
        let mut text = String::from("가b");
        let mut cursor = Cursor::default();
        for key in [VK_LEFT, VK_HOME] {
            cursor.key(&mut text, key, false);
            assert_eq!(cursor.caret, 0);
        }
        cursor.backspace(&mut text);
        assert_eq!(text, "가b");
        cursor.key(&mut text, VK_DELETE, false);
        assert_eq!(text, "b");
        for key in [VK_RIGHT, VK_RIGHT, VK_END, VK_DELETE] {
            cursor.key(&mut text, key, false);
            assert_eq!((text.as_str(), cursor.caret), ("b", 1));
        }
        cursor = Cursor::all(&text);
        cursor.key(&mut text, VK_LEFT, false);
        assert_eq!(cursor.selection(), 0..0, "the arrow leaves the selection at its start");
        assert!(!cursor.key(&mut text, 0x41, false));
    }

    #[test]
    fn a_field_takes_only_what_fits() {
        let (mut text, mut cursor) = (String::from("48765"), Cursor::default());
        assert!(!cursor.insert(&mut text, "abc", DIGITS), "a letter does not clear the selection");
        cursor = Cursor::all(&text);
        assert!(cursor.insert(&mut text, " 5 0 0 0 0 1 2", DIGITS));
        assert_eq!(text, "50000");
        let (mut text, mut cursor) = (String::new(), Cursor::default());
        cursor.insert(&mut text, "가나다라마", ANY);
        assert_eq!(text, "가나다라", "a character is never cut in half");
    }
}
