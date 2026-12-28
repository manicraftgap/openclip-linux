//! What the portable files need from the system: a clock, a timer, files with special rules, messages to the program
//! that has the tray icon, and the facts for the log. There is one file for each system, and both have the same names.
//!
//! This is only for small things in the middle of portable code. A module that is different as a whole (the screen, the
//! encoder, the tray) has its own file for each system: see `main.rs`.

#[cfg(windows)]
#[path = "windows.rs"]
mod sys;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod sys;

pub use sys::*;
