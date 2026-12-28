//! One connection to PipeWire, for one thread. All news arrive while that thread is in `wait`, so nothing needs a lock.

use pipewire as pw;
use pw::spa::pod::{ChoiceValue, Object, Property, Value};
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags};
use std::cell::Cell;
use std::io::{Error, Result};
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::time::Duration;

pub use pw::spa::sys;

/// An error of PipeWire as a normal one.
pub fn err(what: &str) -> impl Fn(pw::Error) -> Error + '_ {
    move |e| Error::other(format!("{what}: {e}"))
}

pub struct Link {
    // They end in this order.
    _news: pw::core::Listener,
    pub core: pw::core::CoreRc,
    _context: pw::context::ContextRc,
    pub main: pw::main_loop::MainLoopRc,
    gone: Rc<Cell<bool>>,
}

impl Link {
    /// `fd`: the way that the portal opened, or None for the PipeWire of the user.
    pub fn new(fd: Option<OwnedFd>) -> Result<Link> {
        let main = pw::main_loop::MainLoopRc::new(None).map_err(err("PipeWire"))?;
        let context = pw::context::ContextRc::new(&main, None).map_err(err("PipeWire"))?;
        let core = match fd {
            Some(fd) => context.connect_fd_rc(fd, None),
            None => context.connect_rc(None),
        };
        let core = core.map_err(err("no connection to PipeWire"))?;
        let gone = Rc::new(Cell::new(false));
        let gone2 = gone.clone();
        // An error of the object 0 is one of the connection: PipeWire ended or starts again.
        let news = core.add_listener_local().error(move |id, _, code, _| gone2.set(gone2.get() || (id == 0 && code == -libc::EPIPE))).register();
        // From now on this thread has the loop, also between two calls of `wait`. Without this, PipeWire calls our functions
        // in its own thread at such a moment. Safe: `drop` is the other half.
        unsafe { main.loop_().enter() };
        Ok(Link { _news: news, core, _context: context, main, gone })
    }

    /// Handle what PipeWire says. Waits up to `ms` when there is nothing yet.
    pub fn wait(&self, ms: i64) {
        self.main.loop_().iterate(pw::loop_::Timeout::Finite(Duration::from_millis(ms.max(0) as u64)));
    }

    /// The connection is gone. It does not come back.
    pub fn is_gone(&self) -> bool {
        self.gone.get()
    }
}

impl Drop for Link {
    /// The streams must end before this. Their owners take care of the order.
    fn drop(&mut self) {
        unsafe { self.main.loop_().leave() };
    }
}

/// A parameter for a stream, in the form that PipeWire reads.
pub fn param(kind: pw::spa::utils::SpaTypes, id: pw::spa::param::ParamType, properties: Vec<Property>) -> Vec<u8> {
    let o = Value::Object(Object { type_: kind.as_raw(), id: id.as_raw(), properties });
    // Safe to unwrap: it writes to RAM.
    pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(vec![]), &o).unwrap().0.into_inner()
}

/// "Between `min` and `max`, and best `default`."
pub fn range(default: i32, min: i32, max: i32) -> Value {
    Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Range { default, min, max })))
}

/// "One of these bits."
pub fn flags(bits: i32) -> Value {
    Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Flags { default: bits, flags: vec![] })))
}
