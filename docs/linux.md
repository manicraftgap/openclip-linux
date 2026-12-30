# OpenClip on Linux

The port for Wayland, PipeWire and `xdg-desktop-portal`. Made for NixOS with Hyprland, from OpenClip 0.3.0 (commit
`8a46223`, with the README of `b9ea95b`). The Windows version stays in the same files. There are two programs:

* **`openclip`**, the recorder: the replay, clips, recordings from start to stop, a track of its own for the game, the voice
  chat, the microphone and each other program that plays, the command line for key bindings, the tray icon, popups, restart after
  faults, and rescue of a recording after a crash.
* **`openclip-ui`**, the window: the library with search, sort, favorites, names, delete and undo, the settings, and the state
  of the recorder with its orders. The viewer and the editor play the clips with their sound, the editor saves cuts with another
  loudness for each program, and "Copy for Discord" makes a file below the limit of Discord and puts it into the clipboard.

The Discord status shows the game while OpenClip records. It is off until you turn it on in the settings.

## Start

```sh
git add -A                      # a flake sees only files that git knows
nix build                       # both programs. Writes flake.lock the first time
./result/bin/openclip --test 10 # records 10 s, saves a clip and prints which encoder works
./result/bin/openclip-ui        # the window. Its button "Start" starts the recorder, if it does not run
```

Without git, `nix build path:.` does the same. `nix build .#openclip` makes only the recorder. With cargo, in `nix develop`:

```sh
cargo build --release                                           # target/release/openclip, without anything of the window
cargo build --profile gui --features gui --bin openclip-ui      # target/gui/openclip-ui
```

In the configuration of the system, with this repository as the input `openclip` of its flake:

```nix
imports = [ inputs.openclip.nixosModules.default ];
programs.openclip.enable = true;   # both programs, Hyprland with its portal, PipeWire and the drivers. Enough for a card of AMD
# hardware.graphics.extraPackages = [ pkgs.intel-media-driver ];  # for Intel
# services.xserver.videoDrivers = [ "nvidia" ];                   # for NVIDIA, on Wayland too
```

Then `nixos-rebuild switch --flake .#your-host`. After a change in this repository, `nix flake update openclip` comes first,
because the lock file of the system names the old version.

Hyprland 0.57 has its settings in Lua. In `hyprland.lua`:

```lua
hl.on("hyprland.start", function () hl.exec_cmd("openclip") end)
hl.bind("F8",         hl.dsp.exec_cmd("openclip --save"))
hl.bind("SHIFT + F8", hl.dsp.exec_cmd("openclip --save 120"))
hl.bind("CTRL + F8",  hl.dsp.exec_cmd("openclip --record"))
hl.bind("SUPER + F8", hl.dsp.exec_cmd("openclip-ui"))
```

Up to version 0.56, `hyprland.conf` works too: `exec-once = openclip` and `bind = , F8, exec, openclip --save`.

The portal asks one time which screen or window to record. So that it does not ask at each start, allow the token in
`~/.config/hypr/xdph.conf`. Without this, tick "Remember this choice for future requests" in the dialog.

```
screencopy {
    allow_token_by_default = true
}
```

To choose another folder in the window, the desktop needs a portal with a dialog for files. The one of Hyprland has none, so
`xdg-desktop-portal-gtk` must be there too. `programs.hyprland.enable` brings both.

The settings are in `~/.config/openclip/openclip.ini`, with the same names as on Windows. The window changes them, and
`openclip --reload` reads them again after a change by hand. `buffer_seconds` is new: the replay holds at least so many
seconds, for `--save 120`. The keys in that file do nothing here. `openclip --help` shows all commands, and `openclip --status`
prints values for a script or for waybar.

| What | Where |
| --- | --- |
| Settings | `~/.config/openclip/openclip.ini` |
| Log, list of favorites, token of the portal | `~/.local/state/openclip/` |
| Replay with `disk=1` | a file without a name in `~/.cache/openclip/` |
| Socket and locks | `$XDG_RUNTIME_DIR/openclip.sock`, `openclip.lock`, `openclip-ui.lock` |

## A. What is reused, and what is new

"Changed" counts the lines of the diff to 0.3.0. The files in the first table are the same files on both systems.

| File | Lines | Changed | What had to go |
| --- | --: | --: | --- |
| `h264.rs` | 395 | 0 | Nothing. Its repeat frames work with the stream of x264 as they are. |
| `mp4.rs` | 640 | +5 −14 | `MoveFileExW` became `os::rename_new` |
| `ring.rs` | 346 | +4 −12 | `seek_read`, `seek_write`, `share_mode`, `FILE_FLAG_DELETE_ON_CLOSE` |
| `film.rs` | 1329 | +8 −13 | `share_mode`, `PostMessageW`, and the error numbers 112, 223 and 32 |
| `recorder.rs` | 978 | +19 −98 | Clock, timer, COM and Media Foundation start, messages |
| `cut.rs` | 1484 | +32 −15 | One error type. The sound of a cut now takes any delay of the encoder. Half of this is tests. |
| `settings.rs` | 663 | +25 −40 | Paths, code page. New: `buffer_seconds` |
| `log.rs` | 582 | +20 −122 | Crash handler, registry, mutex: moved to `os/windows.rs` |
| `games.rs` | 743 | +43 −21 | `cfg` on the Windows part. The label is an extended attribute here. |
| `tidy.rs`, `sound.rs` | 187 | +4 −8 | COM start, `PlaySoundW` |

Cut out of Windows files, because both systems need it. Only `pub`, the imports, and the way to wake the sound thread are
different from the original lines:

| New file | From | What |
| --- | --- | --- |
| `lanes.rs` | `audio.rs` | The place of each packet, the silence rule, the buffer of the sound |
| `shape.rs` | `capture.rs` | The size of the video and the black bars |
| `clips.rs`, `words.rs` | `media.rs`, `ui.rs` | The list of clips, and lengths as text |
| `plan.rs` | `share.rs` | The size and the bitrates of a copy for Discord |
| `os/windows.rs` | several | The small system calls from the middle of portable code |

New for Linux, in `src/linux/` and `src/os/linux.rs`, about 5 000 lines and 1 000 lines of tests:

| File | In place of | How |
| --- | --- | --- |
| `portal.rs`, `capture.rs`, `pw.rs` | DXGI duplication, `screens.rs` | ScreenCast portal, PipeWire stream: DMA-BUF, else RAM |
| `card.rs` | `convert.hlsl`, the video processor | EGL and OpenGL without a window: the same BT.709 numbers on the graphics card |
| `cuda.rs` | The Direct3D texture of the encoder | From OpenGL to NVENC on an NVIDIA card, not through RAM |
| `wires.rs` | The search for a voice chat program | The programs that play, each with its name, from the registry of PipeWire |
| `nv12.rs` | `convert.hlsl` and its `.cso` files | The same BT.709 numbers, AVX2 with a plain way beside it |
| `encoder.rs`, `av.rs` | Media Foundation H.264 | libavcodec: NVENC, VA-API, x264 |
| `audio.rs` | WASAPI, Media Foundation AAC | PipeWire streams, AAC of libavcodec |
| `app.rs`, `ipc.rs` | Window procedure, `RegisterHotKey` | One loop with messages, Unix socket and command line |
| `tray.rs`, `toast.rs` | `Shell_NotifyIcon`, layered window | StatusNotifierItem, `org.freedesktop.Notifications` |
| `media.rs`, `games.rs` | Recycle bin, foreground window | XDG trash, Hyprland's socket |

The files of the window are in "Phase 2" below. `update.rs` is a stub, and the
manifest and the icons in the program file are for Windows only.

### Places that compile, and then do the wrong thing

These were not in the plan. Each one would have been silent.

* **Error numbers.** `film.rs` compared with 112, 223 (disk full) and 32 (in use). On Linux these are other errors.
* **Label of a clip.** `clip.mp4:openclip.game` is a stream on NTFS. On Linux it is a second file next to each clip.
* **Delay of the AAC encoder.** `AAC_DELAY` is 0 for Microsoft's encoder. FFmpeg's is 1024 samples late, and it gives no packet
  for the first frame. `Aac` feeds one silent frame first, so the rule "one in, one out" holds, and the constant is 2048. The
  test `the_delay_of_the_encoder` measures it.
* **`opt-level = "z"`.** The compiler makes no vector code then. A plain loop for the colours needs 7 ms for each picture with
  1080 lines, the AVX2 one 0.8 to 1 ms (processor with 2.1 GHz).
* **Thread of PipeWire.** `Loop::iterate` of the crate leaves the loop after each step. Between two steps PipeWire then calls
  our functions in its own realtime thread. `pw.rs` holds the loop for its whole life.
* **Files next to the program.** `/nix/store` cannot be written.
* **`/tmp`** is often in RAM, and that would make "replay on the disk" useless.

## B. How it works

```
 xdg-desktop-portal(-hyprland)            PipeWire
   ScreenCast, restore token     monitor of the output   microphone
            |                               |                |
            v  BGRx in RAM (MemFd)          v  S16, 48 kHz   v
 +----------------------------+   +-------------------------------+
 | recorder thread            |   | sound thread                  |
 | capture -> nv12 -> encoder |   | audio -> lanes -> AAC x 1..4  |
 +------------+---------------+   +---------------+---------------+
              v                                   v
        ring.rs (RAM or disk)               AudioRing
              +----------------+------------------+
                               v  on request
                 h264::fill -> mp4::write       film.rs writes all the time
                               |
 openclip --save -> socket -> app.rs (messages) -> popup, tray icon, answer
```

**Border between the systems.** Three ways, and the compiler checks each one on each system. There are no traits: nothing is
chosen while the program runs, so a trait would cost calls through a table and give nothing.

1. Portable files are shared.
2. `crate::os` has the same names for both systems: clock, timer, files with special rules, messages.
3. A module that is all system has two files with the same public names. `main.rs` chooses with
   `#[cfg_attr(target_os = "linux", path = "linux/audio.rs")]`.

**One clock.** `CLOCK_MONOTONIC` in ns. PipeWire stamps pictures and sound with it, so nothing is converted. A sample has the
place `(time of the cycle - delay of the device - start) x 48000`.

**Capture.** The loop of PipeWire runs inside of `Capture::grab`, so the recorder thread sleeps in one place and wakes when a
picture comes. A still screen sends nothing. Then the program used 0.06 % of one core and woke 8 times per second.
Each picture is chosen by its time stamp and not by its arrival. In a simulation with a screen of 59.95 Hz and 60 fps this
repeats 3 frames in 57 s, the least that is possible. "The newest picture" repeats 105 and drops 102.
When the size changes, the clip keeps its size and gets black bars. When no picture follows within 3 s, the stream counts as
dead and starts again. For a new stream Hyprland draws a first picture at once. Other compositors, for example sway, can wait
for a change on the screen. Until then `openclip --status` shows `state=waits`.

**Encoder.** NVENC, then VA-API on each `/dev/dri/renderD*`, then x264. `OPENCLIP_ENCODER` takes one of them: `nvenc`, `vaapi`,
`vaapi:/dev/dri/renderD129` or `x264`. All use no B-frames, one reference picture and keyframes on request. That gives picture
order type 2, which `h264.rs` needs. If a driver writes another stream, the test mode prints `repeat frames: off`: OpenClip
still works, but a still screen costs as much as a moving one.

**Sound.** The desktop stream is passive (`node.passive`): without a sound the output goes to sleep as if nobody listened.
PipeWire follows a change of the default device. When there is no device, the thread looks again every 2 s.

**Keys.** Hyprland has the keys and starts `openclip --save`. The answer comes when the clip is on the disk: 0.23 to 0.26 s for a
clip of 15 s. Most of this waits for the sound of the last moment. No `evdev`, no X11.

## C. Build

* `[target.'cfg(windows)'.dependencies]` and `[target.'cfg(target_os = "linux")'.dependencies]`. `Cargo.lock` keeps all Windows
  crates at the same versions.
* `build.rs` stops at once when `CARGO_CFG_TARGET_OS` is not `windows`. `cfg!(windows)` would ask for the PC that compiles.
* `.cargo/config.toml` needs no change: its flags are only for `x86_64-pc-windows-msvc`.
* The recorder links libavcodec, libavutil and libpipewire. It has 2.3 MB. D-Bus is in Rust (zbus), the portal does the Wayland
  part, and libavutil brings libva. The three D-Bus crates share one zbus 6.
* No hash is missing in the flake: `cargoLock.lockFile` takes the checksums from `Cargo.lock`. There is no `flake.lock` yet, and
  the first `nix build` makes it. If a newer nixpkgs breaks something, this takes the tested one:
  `nix flake lock --override-input nixpkgs github:NixOS/nixpkgs/08188e72276848880a783b2a36619fe3766f3173`
* `rustPlatform.bindgenHook` sets `LIBCLANG_PATH` and `BINDGEN_EXTRA_CLANG_ARGS`. The path alone is not enough on NixOS.
* **Two programs, two builds.** The crates of the window are `optional` and behind the feature `gui`, and `openclip-ui` has
  `required-features = ["gui"]`. The flake builds each program in its own derivation, so cargo cannot mix their features. The
  recorder has the same 50 crates and links the same libraries as without the window.
* The window links libxkbcommon too, and nothing else is new: `smithay-client-toolkit` speaks Wayland in pure Rust. It has
  5.5 MB, with its own profile `gui`, because it draws on the processor and needs fast code more than a small file.
* The recorder links libEGL, so `libglvnd` is in `commonBuildInputs`. OpenGL itself and `libcuda.so.1` come from the driver
  when the program runs. There is no new crate.
* The wrappers add only `xdg-utils`, for the recorder `curl`, and for the window the recorder. FFmpeg and libva of nixpkgs
  look for the drivers in `/run/opengl-driver` by themselves. This needs `hardware.graphics.enable = true`.
* FFmpeg of nixpkgs is GPL because of x264. Who gives the finished program to others must follow that licence too.

## D. State and next steps

### Checked

On Ubuntu 24.04 without a graphics card, with a complete session: sway 1.9 without a screen, `xdg-desktop-portal` 1.18,
`xdg-desktop-portal-wlr` 0.9 with two lines changed so that it works without DMA-BUF, WirePlumber 0.4.17, mako. Once with
PipeWire 1.0.5 and FFmpeg 6.1, and once with PipeWire 1.6.12 and FFmpeg 9.1, the versions of nixos-unstable.

* The recorder: 76 tests, also without network, home folder and session, as in the sandbox of Nix.
* 18 checks of the command line with real clips: `ffprobe`, all frames decode, one frame for each 1/60 s.
* Sound and picture: a program flashes and clicks, and writes down when both really happened. The clips were off by 4 to 22 ms.
  One frame has 17 ms.
* Colours: at most 0.5 of 255 from the exact numbers, and 0.93 with a smaller picture.
* Turned screens in 5 ways, other sizes while recording, 10 bits for each colour.
* The portal ends, PipeWire ends and starts again, outputs come and go, `kill -9`, `SIGTERM`, a closed dialog, a screen where
  nothing changes since the start.
* Windows: the program and its tests type-check for `x86_64-pc-windows-msvc` without a warning. They did not run.
* ARM: type-checks for `aarch64-unknown-linux-gnu`.
* The flake: packages and shells for both processors evaluate with nixos-unstable `08188e72` (26 December 2026). So does a
  complete NixOS system with the lines from above, and the source that the flake selects builds without network. The window
  is in all of this too.

### Not checked

* **`nix build` itself.** The place of the test had no way to `cache.nixos.org`.
* **NVENC and VA-API** on a real card, and a DMA-BUF of a real driver: see phase 3.
* **Hyprland and its portal.** The code follows the source of Hyprland 0.57.2 and `xdg-desktop-portal-hyprland` 1.5.0. The names
  of games were tested with a stand-in for Hyprland's socket.
* **4K at 60 fps.** The colours alone need about 7 ms here. HDR is not handled.

### The first run on your PC

1. `git add -A && nix build`, then `nix flake check`.
2. `./result/bin/openclip --test 10`. Choose the screen in the dialog. Look at these lines:
   * `encoder: NVENC` or `VA-API (/dev/dri/renderD128)`. With `x264 (on the processor)`, the next line has the reasons.
   * `repeat frames: on`.
   * `left out` near 0, and `work per frame` well below 16 ms.
3. `OPENCLIP_ENCODER=vaapi nix develop -c cargo test repeat_frames_with_a_real_encoder -- --nocapture`. This encodes with the
   card, decodes again, and compares each repeated frame.
4. `openclip`, then `openclip --save` with a game in front. Is the name of the game in the file name?
5. Restart it: does the portal ask again?

### Phase 2: the window

A program of its own, `openclip-ui`. It uses the same `ui.rs` as Windows, so it looks the same and has the same keys.

```
 openclip-ui                                                     openclip
 ui.rs        what the window shows and does, on both systems
   |-- gfx.rs    Canvas: icons, letters, boxes -> a list
   |     `-- paint.rs   only what is different -> pixels
   |-- shell.rs  Wayland: window, mouse, keys, clipboard, timers
   |     `-- ask.rs   ---- status, save, record, pause, reload ----> openclip.sock
   |-- player.rs  cut::Reader -> eyes.rs -> film.rs  a surface below the window
   |     |                    `-> ears.rs -> speaker.rs  PipeWire: this is the clock
   |     `-- trim.rs   cut::cut -> a new clip                   (no change there)
 settings.rs  ------------------- openclip.ini ----------------> settings.rs
```

| File | Lines | State | What |
| --- | --: | --- | --- |
| `Cargo.toml` | 102 | +23 | Feature, optional crates, second program, profile `gui` |
| `flake.nix` | 197 | new | Packages `openclip`, `openclip-ui` and `default`, a shell, and the NixOS module. Playback needed no change there |
| `ui.rs` | 7151 | +535 −839 | What named Windows went to `ui/shell.rs`. New: what both windows do with the mouse, the keys and time |
| `ui/shell.rs` | 713 | moved | The window procedure, the keys and the text field of Windows |
| `look.rs` | 322 | moved | Colours, shadows, glass and the reader for icons, from `gfx.rs` |
| `gfx.rs` | 649 | +33 −302 | Direct2D, now only for Windows |
| `cut.rs` | 1629 | +133 −5 | `Reader`: the frames of each track, for the pictures and for the sound |
| `gui.rs` | 95 | new | The start of `openclip-ui` |
| `linux/shell.rs` | 1365 | new | The window of Wayland, with the same names as `ui/shell.rs` |
| `linux/gfx.rs` | 819 | new | The same `Canvas` with tiny-skia and cosmic-text |
| `linux/paint.rs` | 743 | new | From a list to pixels, and the hole for the video |
| `linux/player.rs` | 796 | new | The player: when each picture and each sound is due. Its threads, and all that `ui.rs` asks of it |
| `linux/eyes.rs`, `linux/colour.rs` | 560 | new | libavcodec for the pictures, and from NV12 to the colours of the screen (AVX2) |
| `linux/ears.rs`, `linux/speaker.rs` | 400 | new | libavcodec for the sound, the PipeWire stream, and the clock |
| `linux/film.rs` | 201 | new | The `wl_subsurface` below the window |
| `linux/trim.rs` | 414 | new | Saves a cut: `cut::cut` with x264, the check of the result, names, trash |
| `linux/share.rs`, `linux/smaller.rs` | 659 | new | The copy for Discord: the rounds until it is small enough, the encoders, and smaller pictures |
| `linux/field.rs` | 286 | new | The text field |
| `linux/ime.rs` | 174 | new | Input methods, `text-input-v3` |
| `linux/ask.rs` | 78 | new | Questions over a socket: to the recorder, to the window, to Hyprland. How one program finds and starts the other |
| `linux/screens.rs` | 21 | stub | The portal chooses the screen |

Of the 8 373 lines that `ui.rs` and `gfx.rs` had, 302 are gone or different. All others are the same, in one of four files.

**It draws only what changed.** `ui.rs` paints the complete window each time, as a graphics card likes it. On a processor this
took 22 ms for 1280 x 773 and 95 ms for 2560 x 1400. Now `paint.rs` keeps the list of the last picture, compares, and draws only
the places that are different. A picture without a change needs 0.1 ms, and a complete one 2 to 10 ms, on two slow cores. In a
test with 400 random pictures, a part gives exactly the same pixels as everything.

**Size.** The compositor can ask for each scale, also 1.25 or 1.5, and the letters stay sharp. A tile smaller than 1120 x 683
gets a smaller layout, down to 40 %.

| Step | State | What |
| --- | --- | --- |
| 1 | **done** | Window, library, settings, orders to the recorder, thumbnails, still pictures in viewer and editor |
| 2 | **done** | Playback with sound in the viewer, the editor and in full screen |
| 3 | **done** | Cuts as a new clip or over the old one, the line of the loudness, the volume of each track |
| 4 | **done** | Copies for Discord, input methods, a line in the tray menu that opens the window |

**The video lies below the window.** It is a `wl_subsurface` with its own rhythm, and the window has a transparent hole there.
The compositor makes it larger or smaller, and no picture of the video goes through `paint.rs`. Three things are different from
the first plan:

* The pictures are `ARGB8888` and not NV12. Hyprland takes only RGB from shared memory. The processor decodes: H.264 with 1080 lines and 60 fps needs 15 to 36 % of
  one slow core, the colours included.
* The surface is a little larger than the hole on each side. Hyprland makes round corners on each surface of a window,
  and without this border the desktop would be visible in the corners of the video. The border is clear, and the first two
  points of it have the colour of the edge.
* A compositor without `wl_subcompositor` or `wp_viewporter` gets the video drawn into the window. This needs much more of the
  processor. `OPENCLIP_NO_SUBSURFACE=1` does the same, to find out if a fault comes from there.

**The sound leads.** PipeWire tells when each point of the sound is heard, with the way to the speaker or the headset. The
picture follows this clock, for the moment when the next refresh is visible. Without a device the clip plays without sound, with
the clock of the system.

**A cut keeps the old pictures.** Only the ones before the first keyframe are encoded again, with x264, at most about two
seconds. HEVC and AV1 stay as they are: there the part before the cut stays hidden in the file, and the window says it. Before
the new clip gets its name, some of its pictures are compared with the old clip. "Overwrite" puts the old clip into the trash.

**A copy for Discord** is never larger than "Discord limit" in the settings: 10 MB for a free account. The standard is 20 MB.
A clip that is small enough already keeps its pictures. Any other one gets a new encode, smaller and with 30 fps when it is
long: NVENC, then VA-API, then x264, as in the recorder and with the same variable `OPENCLIP_ENCODER`. When the file is too
large, the next round has fewer bits. The file is in `~/.cache/openclip`, and the next copy deletes it.

On Wayland the clipboard is inside of the program that copied. So after the window is closed, `openclip-ui` stays without a
window until somebody copies something else. It needs no processor time then. In a terminal this looks as if it does not end.

**One window.** A second `openclip-ui` brings the first window to the front and ends. The line "Open OpenClip" in the tray menu
and a click on the icon do the same, and so does the key from above. Hyprland gets `hl.dsp.focus` for this, or `focuswindow`
in versions with the old settings. Other desktops get `xdg-activation`, and most of them only mark the window. The recorder
looks for `openclip-ui` next to itself, then in `PATH`. When there is none, the menu has no such line.

**Input methods.** While a text field is open, Fcitx 5 or IBus can show their letters in it, with a line below them, and they
know where the caret is. A click or another window in front takes the letters as they are.

`openclip-ui --shots OUT CLIPS` draws 73 pictures of all pages to PNG files, without a desktop. This shows a change of the look
at once.

**Checked** in the same session as the recorder, with a mouse and a keyboard that a program moves. Step 1: open, search, menus,
rename with letters like ö and ß, delete, trash, undo, copy a file, save, record, stop, settings and their effect in the recorder,
recorder off and on, folder dialog with a stand-in for the portal, scales 1, 1.25 and 1.5, tiles, 60 sizes in one second, full
screen, a compositor that goes away. While nobody touches it, it needs about 0.5 % of one core with the focus, because the dots
of the button turn, and nothing when the recorder is off.

Steps 2 to 4. The tests and the main ways through the window ran with both sets of versions:

* 70 tests. In them, clips whose pictures carry a number: each jump shows its picture, and a cut has exactly the pictures from
  its start to its end, with the sound at its old place.
* Sound and picture, recorded by OpenClip itself: on average 3 to 23 ms apart, and the recorder is off by 4 to 22 ms alone.
* On a test screen with 120 Hz, clips with 60 and 30 fps come evenly, without a lost picture.
* While a clip plays: jumps, the mouse on the line of the time, another workspace, other sizes, scales 1.25, 1.5 and 2, full
  screen, the end and the start again, delete and undo, rename, close, PipeWire that ends and starts again, no device.
* Cuts of mp4, mkv and HEVC clips, as a new one and over the old one, louder, and with one track muted.
* Step 4: copies of ten clips with limits of 1 and 10 MB, all below the limit, with each picture at its time. Pasted into a
  page in Chromium 159 after the window was closed: the page got the file and played it. Japanese and Korean names with Fcitx 5.1.
  The tray menu over D-Bus, also with the folders that the flake makes. The orders for Hyprland went to a stand-in.
* 108 changes of the clip and 36 openings: threads and files stay the same. After a clip is closed the memory goes back.

The recorder and the steps 1 to 3 also ran on a PC with NixOS and Hyprland.

**Not checked:** step 4 on Hyprland, Discord itself, copies with NVENC and VA-API, dragging a clip to another program, and dead
keys. A Discord from Flatpak may not see the file, because its sandbox hides `~/.cache`. The test compositor (wlroots 0.17
without a graphics card) moves a scaled surface by some points. This fault is its own, and was corrected there for the tests.

### Phase 3: pictures that stay on the card, and the voice chat

**Why the clips were not smooth.** Two causes, both worse with fast motion, because the card is busy then:

* *The queue of the recorder.* Each picture waits as long as the slowest one of the last minute needed. With PipeWire 1.6 and the
  portal of Hyprland there are only 4 buffers, so one picture could wait. When the wait was longer than the time to the next
  picture, each new one pushed out the one before it, always just before its time. A test with these versions gave 200 new
  pictures for 600 frames. Now the recorder asks for more buffers, and the wait becomes shorter when pictures pile up. The same
  test gives 600 of 600. `no_picture_waits_for_nothing` checks it for each number of buffers.
* *The copy to RAM.* For it Hyprland stops everything until the card has given all bytes of the screen, 16 MB with 2560 x 1600.
  With a DMA-BUF the compositor only gives the card one more small job.

**The way of a picture.** `capture.rs` offers DMA-BUFs in all forms that the cards can read, and RAM as the last choice.
`card.rs` makes a texture of the picture, and NV12 in the size of the clip. Then there are two ways:

* The screen is on an NVIDIA card: CUDA copies the NV12 picture into the encoder. Nothing goes through RAM.
* The screen is on a card from AMD or Intel, and VA-API there makes the clip: OpenGL writes into the surface of the encoder, which
  is a DMA-BUF too. Nothing goes through RAM.
* Else, for example on a laptop where Hyprland runs on the card inside of the processor and NVENC makes the clip: only the small
  NV12 picture goes through RAM.

At the start the recorder converts one picture in both ways and compares them. When a step fails, also later, it goes on with the
next way, at the end with RAM as before. `openclip --status` says which one it is:

| `encoder` | `conversion` | |
| --- | --- | --- |
| `NVENC` or `VA-API (…)`, with `straight from the card` | `graphics card (…)` | Nothing goes through RAM |
| `NVENC` or `VA-API (…)` | `graphics card (…)` | Only the NV12 picture does |
| any | `processor (…), pictures in RAM` | As before phase 3. The log has the reason, or the compositor chose it |

`OPENCLIP_DMABUF=0` turns the way over the card off, to find out if a fault comes from there.

The portal of Hyprland waits at least 6 ms after each picture. On fast screens it gets a wish for 1.5 times the frames: then a
screen with 120 or 240 Hz has even motion. With 165 Hz the distances are still 12 and 24 ms in turn, and only the portal could
change that.

**The voice chat.** The mix does not change: it is the sound of the output. While Discord, Vesktop, TeamSpeak, Mumble or a
similar program plays (the list is in `wires.rs`), its streams also go to the track "Voice", with
a slider in the editor. This is right behind an equalizer such as EasyEffects too. When the voice chat plays on another
device than the game, for example a headset, it is in the mix now. If a device is chosen in the settings, only that one counts.

**The edges in the window.** A clip smaller than its place had a dark first line and column: the video surface has a border, and
the compositor mixed it in. With `opacity` below 1 the border was visible as a frame below the title. And the strips beside a
16:10 clip showed the clip again, stretched. The border is clear now, all four edges go on, and the strips are black. The
recording itself was right: at 2560 x 1600, each pixel of the edge is at most 1 of 255 from the exact number.

**Checked** here, without a graphics card:

* The conversion against `nv12.rs`: sizes, bars, turned screens, 10 bits, parts of a picture. At most 1 of 255 apart.
* The offers and steps of the portal, with a program that has the code of `xdg-desktop-portal-hyprland` 1.5.0 for them. Mesa's
  software driver takes normal memory for a DMA-BUF. Each way in which it can fail ends in a good recording.
* The way to NVENC, with stand-ins for `libcuda.so.1` and `libnvidia-encode.so.1`, made from NVIDIA's headers. They stop the
  program after a wrong order of calls.
* The voice chat, live, with PipeWire 1.0 and 1.6, and WirePlumber 0.4 and 0.5: the same device, another one, an equalizer.

**Not checked** here: a real NVIDIA, AMD or Intel driver, Hyprland itself, and the names that Discord gives its streams today.

On a laptop with an RTX 4070, Hyprland and a screen of 240 Hz the user found the motion smooth and the voice chat right (29
December 2026).

### After phase 3

**The clip in the paused editor.** Two rules of Hyprland 0.57 were behind this, and other compositors do not have them:

* *The desktop was visible in place of the clip until it played.* Hyprland takes a new size of a surface only together with a
  picture (`SSurfaceState::updateFrom`). The first picture was one point large, and its place came after it, without a picture. So
  now each new place comes with the picture.
* *The first lines on the left and above were old ones, on the screen but not in a screenshot.* When Hyprland calculates what to
  draw again, it forgets where the shown part of a picture begins (`CWLSurface::computeDamage`). With a clip more than 1920 points
  wide this reached into the clip. Now the part begins with the corner of the picture. Near the edge of the window the compositor
  gets the same memory with less border.

The test `the_video_is_in_its_hole` has the rule of Hyprland and checks it for each page. With the requests of the real window, 36 of
98 had a wrong size before, and none has now.

**Discord status.** `discord.rs` is the file of Windows. The pipe is a socket here, `discord-ipc-0` to `9`, also in the folders of
Flatpak and Snap, and Vesktop uses the same one. The picture of the game comes from Discord's public list, with `curl`, one time
for each game. The wrapper of `openclip` has `curl` for it, and without it the status shows the logo. Checked with a stand-in for
Discord: it starts later, the replay is paused, the switch goes off.

**A track for each stream.** New clips and recordings have a track for each line that a mixer such as wiremix shows in its playback
list: the game, each tab of a browser, a music player. The name is that of the program and of what it plays, for example "Firefox:
SoundCloud". The speaker button of the editor shows a slider for each one, from off to 200 %, and 100 % is in the middle. The mix
is still the sound of the output, so another player plays the file as before.

* Nothing guesses which program is the game. "Voice" has the programs for voice chat of the first list in `wires.rs`. Voice chat in
  a browser is a tab like others.
* A browser makes a new stream after a pause. It goes on in the same track. When the title changes, the track has the last one.
* Firefox gives the title of the tab. Chromium gives none, so its tabs are "Chromium" and "Chromium 2".
* Short sounds of the desktop, with the role of a notification, are together in "Notifications".
* Ten streams at a time. With more, a new one takes the place of one that ended and was silent for the whole replay. Else it shares a
  track with the same program, or goes to "Other". A recording can have 12 such tracks.
* Only what plays on the output of the clip counts, except the voice chat.
* Each stream that plays costs about 1 % of one processor for its encoder, and 20 KB for each second of the replay. A silent one
  costs nothing. Measured: 2.4 % for one, 3.7 % for two, 7 % for five.
* The titles are in the file. "Copy for Discord" has only the mix, without them. Clips from before have only the tracks that they had.

`openclip --status` prints them in the line `playing`, and the window in Settings, "Technical values", "Playing now".

The separate tracks were one beat of PipeWire before the mix, up to 43 ms here: an output plays what the programs made one beat
before. Now they are at the same place, to the sample. An equalizer adds a delay of its own, and this is not measured.

**A recorder from before an update.** `nixos-rebuild switch` does not end the recorder that runs. So after an update the window can be
new and the recorder old, until you log out. A recorder from before the last two stages makes only "Game" and "Voice", with all
other programs in "Game". The window sees this now and shows the button "Restart recorder". The replay in RAM begins again then.

Checked live, with programs that speak to PipeWire and to its PulseAudio layer: two tabs whose titles change, one that pauses, a game,
voice chat, a notification, an equalizer, another device, 9 programs, a long recording, a microphone, a new start of PipeWire. In the
window: the sliders, the sound at the output, the saved file, and the button with a recorder of the stage before. **Not checked**
here: Firefox, Spotify and Discord themselves.

**Left out on purpose:** the player decodes on the processor. The card could do it, but on a laptop each clip would first wake up
the NVIDIA card, and open later.
