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
    /// What an input method shows before the user takes it: the letters, and the part of them that it marks. The caret is at
    /// the end of that part. It is not in the text yet.
    draft: Option<(Vec<u16>, (usize, usize))>,
}

/// The field as the window draws it.
pub struct View {
    pub text: String,
    pub sel: (usize, usize),
    /// The letters of the input method.
    pub draft: (usize, usize),
}

impl Field {
    pub fn new(text: &str, most: usize) -> Field {
        let text: Vec<u16> = text.encode_utf16().collect();
        Field { from: 0, caret: text.len(), most, text, ..Default::default() }
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }

    pub fn view(&self) -> View {
        let (a, b) = self.selection();
        let Some((d, m)) = &self.draft else { return View { text: self.text(), sel: (a, b), draft: (0, 0) } };
        // It takes the place of the selection. When the user stops, the selection is there again.
        let text = [&self.text[..a], d, &self.text[b..]].concat();
        View { text: String::from_utf16_lossy(&text), sel: (a + m.0, a + m.1), draft: (a, a + d.len()) }
    }

    /// The letters of the input method, with the marked part in bytes as Wayland tells it. An empty text: there are none.
    /// False: nothing changed.
    pub fn draft(&mut self, t: &str, mark: Option<(usize, usize)>) -> bool {
        let at = |i: usize| t.char_indices().take_while(|c| c.0 < i).map(|c| c.1.len_utf16()).sum::<usize>();
        let all: Vec<u16> = t.encode_utf16().collect();
        let n = all.len();
        // Without a mark there is no caret in it. The end is the best place for one.
        let (a, b) = mark.map_or((n, n), |m| (at(m.0), at(m.1)));
        let new = (n > 0).then_some((all, (a.min(b), a.max(b))));
        let old = std::mem::replace(&mut self.draft, new);
        old != self.draft
    }

    /// The user did something else: the letters of the input method go into the text as they are.
    pub fn settle(&mut self) -> bool {
        let Some((d, _)) = self.draft.take() else { return false };
        self.put(&String::from_utf16_lossy(&d));
        true
    }

    pub fn drafts(&self) -> bool {
        self.draft.is_some()
    }

    /// The text for an input method, and the caret and the other end of the selection in it, in bytes.
    pub fn around(&self) -> (String, i32, i32) {
        let at = |i: usize| String::from_utf16_lossy(&self.text[..i]).len() as i32;
        (self.text(), at(self.caret), at(self.from))
    }

    /// The input method deletes so many bytes before and after the selection.
    pub fn delete_around(&mut self, before: usize, after: usize) -> bool {
        let (a, b) = self.selection();
        // How many parts of UTF-16 have this many bytes. Never the half of a letter.
        fn parts(c: impl Iterator<Item = char>, most: usize) -> usize {
            let mut left = most;
            c.take_while(|c| left.checked_sub(c.len_utf8()).map(|l| left = l).is_some()).map(|c| c.len_utf16()).sum()
        }
        let (l, r) = (String::from_utf16_lossy(&self.text[..a]), String::from_utf16_lossy(&self.text[b..]));
        let (l, r) = (parts(l.chars().rev(), before), parts(r.chars(), after));
        if l + r == 0 {
            return false;
        }
        self.keep(false);
        self.text.drain(b..b + r);
        self.text.drain(a - l..a);
        (self.from, self.caret) = (self.from - l, self.caret - l);
        true
    }

    pub fn set(&mut self, text: &str) {
        self.draft = None;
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

    /// As an input method for Japanese does it: letters that change, then the word that the user takes.
    #[test]
    fn input_method() {
        let mut f = Field::new("Clip 1", 40);
        // The old name is selected. It stays until there is a real text.
        assert!(f.draft("に", Some((3, 3))));
        let v = f.view();
        assert_eq!((v.text.as_str(), v.sel, v.draft, f.text().as_str()), ("に", (1, 1), (0, 1), "Clip 1"));
        assert!(f.draft("にほん", Some((0, 9))) && !f.draft("にほん", Some((0, 9))));
        assert_eq!((f.view().sel, f.view().draft), ((0, 3), (0, 3)));
        // Escape: the selection is back.
        assert!(f.draft("", None));
        assert_eq!((f.view().text.as_str(), f.view().sel, f.view().draft), ("Clip 1", (0, 6), (0, 0)));
        f.draft("にほん", None);
        assert!(f.draft("", None) && f.put("日本"));
        assert_eq!((f.text().as_str(), f.around()), ("日本", ("日本".into(), 6, 6)));
        // In the middle of a text, with a letter that has two parts.
        f.put("\u{20bb7}野");
        f.go(To::Left, false);
        f.draft("か", Some((3, 3)));
        assert_eq!((f.view().text.as_str(), f.view().sel, f.view().draft), ("日本\u{20bb7}か野", (5, 5), (4, 5)));
        // A click ends it and keeps the letters.
        assert!(f.settle() && !f.settle());
        assert_eq!((f.text().as_str(), f.around().1), ("日本\u{20bb7}か野", 13));
        // 3 + 4 bytes before the caret, and one letter after it. A part of a letter stays complete.
        assert!(f.delete_around(8, 3));
        assert_eq!((f.text().as_str(), f.selection()), ("日本", (2, 2)));
        assert!(!f.delete_around(2, 9) && f.undo());
        assert_eq!(f.text(), "日本\u{20bb7}か野");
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
