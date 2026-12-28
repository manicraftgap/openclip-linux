//! The text of an open text field: letters, selection, undo. On Windows a field of the system does this. ui.rs draws it, and
//! shell.rs gives it the keys. The places are counted in UTF-16, as ui.rs does it for Windows.

/// Where the caret goes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum To {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

#[derive(Default)]
pub struct Field {
    text: Vec<u16>,
    /// The end of the selection that stays, and the caret.
    from: usize,
    caret: usize,
    /// So many letters fit in.
    most: usize,
    before: Vec<(Vec<u16>, usize)>,
    /// The last change was one letter, so the next one belongs to the same step back.
    typing: bool,
}

impl Field {
    pub fn new(text: &str, most: usize) -> Field {
        let text: Vec<u16> = text.encode_utf16().collect();
        Field { from: 0, caret: text.len(), most, text, ..Default::default() }
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.encode_utf16().collect();
        (self.from, self.caret) = (0, self.text.len());
    }

    pub fn select(&mut self, from: u32, to: u32) {
        let n = self.text.len();
        (self.from, self.caret, self.typing) = ((from as usize).min(n), (to as usize).min(n), false);
    }

    /// The first and the last place of the selection.
    pub fn selection(&self) -> (usize, usize) {
        (self.from.min(self.caret), self.from.max(self.caret))
    }

    pub fn selected(&self) -> String {
        let (a, b) = self.selection();
        String::from_utf16_lossy(&self.text[a..b])
    }

    fn keep(&mut self, typing: bool) {
        if !(typing && self.typing) {
            self.before.push((self.text.clone(), self.caret));
            if self.before.len() > 100 {
                self.before.remove(0);
            }
        }
        self.typing = typing;
    }

    /// Put text in the place of the selection. False: nothing changed.
    pub fn put(&mut self, t: &str) -> bool {
        let new: Vec<u16> = t.chars().filter(|c| !c.is_control()).collect::<String>().encode_utf16().collect();
        let (a, b) = self.selection();
        let room = self.most.saturating_sub(self.text.len() - (b - a));
        let mut n = new.len().min(room);
        // Not the half of a letter.
        if n < new.len() && n > 0 && (0xd800..0xdc00).contains(&new[n - 1]) {
            n -= 1;
        }
        if n == 0 {
            return false;
        }
        self.keep(a == b && t.chars().count() == 1);
        self.text.splice(a..b, new[..n].iter().copied());
        (self.from, self.caret) = (a + n, a + n);
        true
    }

    fn place(&self, to: To) -> usize {
        let c = self.caret;
        // One letter can have more than one part: pairs of UTF-16, and marks on the letter before.
        let inside = |i: usize| {
            self.text.get(i).is_some_and(|u| (0xdc00..0xe000).contains(u) || matches!(u, 0x300..=0x36f | 0x200d | 0xfe0e..=0xfe0f)) || i > 0 && self.text.get(i - 1) == Some(&0x200d)
        };
        let word = |i: usize| char::from_u32(self.text[i] as u32).is_none_or(|c| c.is_alphanumeric());
        match to {
            To::Left => (0..c).rev().find(|i| !inside(*i)).unwrap_or(0),
            To::Right => (c + 1..self.text.len()).find(|i| !inside(*i)).unwrap_or(self.text.len()),
            To::WordLeft => {
                let end = (0..c).rev().find(|i| word(*i)).map_or(0, |i| i + 1);
                (0..end).rev().find(|i| !word(*i)).map_or(0, |i| i + 1)
            }
            To::WordRight => {
                let end = (c..self.text.len()).find(|i| !word(*i)).unwrap_or(self.text.len());
                (end..self.text.len()).find(|i| word(*i)).unwrap_or(self.text.len())
            }
            To::Start => 0,
            To::End => self.text.len(),
        }
    }

    /// Move the caret. `more`: the selection grows with it.
    pub fn go(&mut self, to: To, more: bool) {
        let (a, b) = self.selection();
        self.caret = match to {
            // Without Shift, the caret goes to the end of the selection first.
            To::Left if a != b && !more => a,
            To::Right if a != b && !more => b,
            _ => self.place(to),
        };
        if !more {
            self.from = self.caret;
        }
        self.typing = false;
    }

    /// Delete the selection, or the part from the caret to `to`.
    pub fn delete(&mut self, to: To) -> bool {
        if self.from == self.caret {
            self.from = self.place(to);
        }
        let (a, b) = self.selection();
        if a == b {
            return false;
        }
        self.keep(false);
        self.text.drain(a..b);
        (self.from, self.caret) = (a, a);
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some((t, c)) = self.before.pop() else { return false };
        (self.text, self.from, self.caret, self.typing) = (t, c, c, false);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing() {
        let mut f = Field::new("old", 20);
        // All is selected at the start, so the first letter takes its place.
        assert_eq!(f.selection(), (0, 3));
        for c in ["a", " ", "c", "l", "i", "p"] {
            assert!(f.put(c));
        }
        assert_eq!((f.text().as_str(), f.selection()), ("a clip", (6, 6)));
        f.go(To::WordLeft, true);
        assert_eq!((f.selected().as_str(), f.selection()), ("clip", (2, 6)));
        assert!(f.put("film \u{1f600}"));
        assert_eq!(f.text(), "a film \u{1f600}");
        // One letter, but two parts.
        assert!(f.delete(To::Left));
        assert_eq!(f.text(), "a film ");
        f.go(To::Start, false);
        assert!(!f.delete(To::Left) && f.delete(To::WordRight));
        assert_eq!(f.text(), "film ");
        while f.undo() {}
        assert_eq!(f.text(), "old");
    }

    #[test]
    fn no_more_than_fits() {
        let mut f = Field::new("", 5);
        assert!(f.put("1234\u{1f600}") && f.text() == "1234");
        assert!(f.put("5\n") && !f.put("6") && f.text() == "12345");
        f.select(1, 3);
        assert!(f.put("xyz") && f.text() == "1xy45");
        f.go(To::Left, false);
        f.go(To::Right, true);
        assert_eq!(f.selected(), "y");
    }
}
