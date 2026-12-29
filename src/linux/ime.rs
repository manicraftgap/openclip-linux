//! Input methods, for names in Japanese, Chinese or Korean and for compose keys that the user sees: `text-input-v3`. The
//! compositor connects it with a program like Fcitx 5 or IBus. While one of the text fields is open, that program can show
//! letters in it that are not in the text yet (`Field::draft`), and then it gives the final text.
//!
//! The other way it gets the text around the caret, and the place of the caret for its list of words.

use super::*;
use sctk::dispatch2::Dispatch2;
use sctk::reexports::client::globals::GlobalList;
use sctk::reexports::protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3},
};

pub struct Ime {
    manager: ZwpTextInputManagerV3,
    input: Option<ZwpTextInputV3>,
    /// The window has the keys, as the compositor tells it to this object.
    here: bool,
    /// What the input method did since the last `done`.
    new: New,
    /// What it knows now. None: no field is open.
    told: Option<Told>,
    /// The last change came from the input method.
    by_it: bool,
}

#[derive(Default)]
struct New {
    draft: Option<(String, i32, i32)>,
    text: Option<String>,
    delete: (u32, u32),
}

#[derive(PartialEq)]
struct Told {
    /// The number of the field, see `Sys::field_nr`.
    nr: u32,
    around: (String, i32, i32),
    /// Where the caret is, in the units of the desktop.
    at: Option<[i32; 4]>,
}

struct Mine;

impl Dispatch2<ZwpTextInputManagerV3, Shell> for Mine {
    fn event(&self, _: &mut Shell, _: &ZwpTextInputManagerV3, _: zwp_text_input_manager_v3::Event, _: &Connection, _: &QueueHandle<Shell>) {}
}

impl Dispatch2<ZwpTextInputV3, Shell> for Mine {
    fn event(&self, sh: &mut Shell, _: &ZwpTextInputV3, e: zwp_text_input_v3::Event, _: &Connection, _: &QueueHandle<Shell>) {
        use zwp_text_input_v3::Event::*;
        let Some(i) = &mut sh.ime else { return };
        match e {
            Enter { .. } => i.here = true,
            Leave { .. } => {
                settle();
                i.here = false;
                i.tell(1.0);
            }
            PreeditString { text, cursor_begin, cursor_end } => i.new.draft = text.map(|t| (t, cursor_begin, cursor_end)),
            CommitString { text } => i.new.text = text,
            DeleteSurroundingText { before_length, after_length } => i.new.delete = (before_length, after_length),
            Done { .. } => i.done(),
            _ => {}
        }
    }
}

/// The user does something else: the letters of the input method stay in the text. True: there were some.
pub fn settle() -> bool {
    let is = SYS.with(|s| s.letters.borrow_mut().settle());
    if is {
        changed();
    }
    is
}

fn changed() {
    unsafe {
        ui().read_field();
        ui().field_changed();
    }
}

impl Ime {
    /// None: the compositor does not have it.
    pub fn new(globals: &GlobalList, qh: &QueueHandle<Shell>) -> Option<Ime> {
        let manager = globals.bind(qh, 1..=1, Mine).ok()?;
        Some(Ime { manager, input: None, here: false, new: New::default(), told: None, by_it: false })
    }

    pub fn seat(&mut self, seat: Option<&WlSeat>, qh: &QueueHandle<Shell>) {
        if let Some(i) = self.input.take() {
            i.destroy();
        }
        (self.here, self.told) = (false, None);
        self.input = seat.map(|s| self.manager.get_text_input(s, qh, Mine));
    }

    /// The input method is ready with one step: all of it counts at the same moment.
    fn done(&mut self) {
        let n = std::mem::take(&mut self.new);
        if unsafe { ui().field.is_none() } {
            return;
        }
        let (text, new) = SYS.with(|s| {
            let l = &mut *s.letters.borrow_mut();
            // This order is in the rules of the protocol.
            let mut text = l.delete_around(n.delete.0 as usize, n.delete.1 as usize);
            text |= n.text.is_some_and(|t| !t.is_empty() && l.put(&t));
            let (t, a, b) = n.draft.unwrap_or_default();
            // Below zero: the caret is hidden.
            let mark = (a >= 0 && b >= 0).then_some((a as usize, b as usize));
            (text, l.draft(&t, mark))
        });
        self.by_it = true;
        if text {
            changed();
        } else if new {
            unsafe { ui().read_field() };
        }
    }

    /// The letters are in the text now, and the input method forgets them.
    pub fn reset(&mut self) {
        if let Some(t) = &mut self.told {
            t.nr = u32::MAX;
        }
    }

    /// Tell what is new: a field opened or closed, the text around the caret, its place. `k` = units of the desktop for one
    /// unit of `Ui`.
    pub fn tell(&mut self, k: f32) {
        let Some(input) = &self.input else { return };
        let ui = unsafe { ui() };
        if !self.here || ui.field.is_none() {
            if self.told.take().is_some() {
                input.disable();
                input.commit();
            }
            return;
        }
        let i = &ui.ink;
        // The first picture with the field knows where it is.
        let at = (i.at.w > 0.0).then(|| {
            let x = i.left + unsafe { ui.g.text_at(&i.text, i.font.0, i.font.1, i.caret) };
            [x * k, i.at.y * k, 1.0, i.at.h * k].map(|v| v.round() as i32)
        });
        let new = SYS.with(|s| Told { nr: s.field_nr.get(), around: s.letters.borrow().around(), at });
        if self.told.as_ref() == Some(&new) {
            return;
        }
        let by = if std::mem::take(&mut self.by_it) { ChangeCause::InputMethod } else { ChangeCause::Other };
        match &self.told {
            Some(t) if t.nr == new.nr => {}
            old => {
                // Another field, or the same one again: off and on in one step.
                if old.is_some() {
                    input.disable();
                }
                input.enable();
            }
        }
        input.set_surrounding_text(new.around.0.clone(), new.around.1, new.around.2);
        input.set_text_change_cause(by);
        input.set_content_type(ContentHint::None, ContentPurpose::Normal);
        if let Some([x, y, w, h]) = new.at {
            input.set_cursor_rectangle(x, y, w, h);
        }
        input.commit();
        self.told = Some(new);
    }
}
