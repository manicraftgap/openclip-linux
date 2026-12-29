//! OpenClip: the window for Linux. Library, viewer, editor and settings, as a program of its own: `openclip-ui`.
//!
//! The recorder (main.rs) runs all the time and must stay small, so it has none of the libraries of the window. The two
//! talk over the socket of the recorder (linux/ask.rs), and both read the same settings file.
//!
//! What it shows and does is in ui.rs, the same file as on Windows. Below that are three files for Linux: linux/gfx.rs draws,
//! linux/shell.rs is the window of Wayland, and linux/player.rs plays and cuts the clips.
#![allow(dead_code)] // Many of these files are shared, and the recorder uses the other half of them.

#[cfg(not(target_os = "linux"))]
compile_error!("On Windows the window is a part of openclip.exe");

// Portable, and the same files as in the recorder.
mod clips;
mod cut;
mod games;
mod lanes;
mod log;
mod mp4;
mod os;
mod ring;
mod settings;
mod tidy;
mod words;

// Portable, and only for the window.
mod dust;
mod icons;
mod look;
mod motion;
mod plan;
mod ui;

// For Linux. The recorder has the first five too.
#[path = "linux/ask.rs"]
mod ask;
#[path = "linux/audio.rs"]
mod audio;
#[path = "linux/av.rs"]
mod av;
#[path = "linux/pw.rs"]
mod pw;
#[path = "linux/wires.rs"]
#[allow(dead_code)] // audio.rs needs it for the recorder.
mod wires;
#[path = "linux/update.rs"]
mod update;
#[path = "linux/field.rs"]
mod field;
#[path = "linux/gfx.rs"]
mod gfx;
#[path = "linux/player.rs"]
mod media;
#[path = "linux/eyes.rs"]
mod eyes;
#[path = "linux/colour.rs"]
mod colour;
#[path = "linux/ears.rs"]
mod ears;
#[path = "linux/speaker.rs"]
mod speaker;
#[path = "linux/paint.rs"]
mod paint;
#[path = "linux/screens.rs"]
mod screens;
#[path = "linux/share.rs"]
mod share;
#[path = "linux/smaller.rs"]
mod smaller;

/// Some shared files write how long their start takes. Only the test mode of the recorder wants to know it.
pub static STAMPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn stamp(_: &'static str) {}

const HELP: &str = "\
The window of OpenClip: your clips, the editor and the settings.

  openclip-ui                        open the window
  openclip-ui --shots OUT CLIPS      draw each page to a PNG file in the folder OUT, with the clips in the folder CLIPS
  openclip-ui --version

The recorder is another program: openclip. The window shows what it does and can start it.
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(|a| a.as_str()).collect::<Vec<_>>()[..] {
        [] => {}
        ["--version" | "-V"] => return println!("openclip-ui {}", update::VERSION),
        ["--help" | "-h"] => return print!("{HELP}"),
        ["--shots", out, clips] => return ui::shots(out.as_ref(), clips.as_ref()),
        _ => {
            eprint!("{HELP}");
            std::process::exit(2);
        }
    }
    std::process::exit(ui::run());
}
