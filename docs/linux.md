# OpenClip on Linux

The port for Wayland, PipeWire and `xdg-desktop-portal`. Made for NixOS with Hyprland, from OpenClip 0.3.0 (commit
`8a46223`). The Windows version stays in the same files. There are two programs:

* **`openclip`**, the recorder: the replay, clips, recordings from start to stop, desktop sound and microphone with their own
  tracks, the command line for key bindings, the tray icon, popups, restart after faults, and rescue of a recording after a
  crash.
* **`openclip-ui`**, the window: the library with search, sort, favorites, names, delete and undo, the settings, and the state
  of the recorder with its orders. The viewer and the editor show pictures of the clip.

Not yet: playback, saving a cut, copies for Discord (see "Phase 2" below), a track for the voice chat, the Discord status.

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
programs.hyprland.enable = true;                              # brings xdg-desktop-portal-hyprland
services.pipewire = { enable = true; pulse.enable = true; };  # brings WirePlumber
hardware.graphics.enable = true;                              # the drivers. Enough for a card of AMD
# hardware.graphics.extraPackages = [ pkgs.intel-media-driver ];  # for Intel
# services.xserver.videoDrivers = [ "nvidia" ];                   # for NVIDIA, on Wayland too
environment.systemPackages = [ inputs.openclip.packages.${pkgs.stdenv.hostPlatform.system}.default ];
```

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
| `os/windows.rs` | several | The small system calls from the middle of portable code |

New for Linux, in `src/linux/` and `src/os/linux.rs`, about 3 800 lines and 700 lines of tests:

| File | In place of | How |
| --- | --- | --- |
| `portal.rs`, `capture.rs`, `pw.rs` | DXGI duplication, `screens.rs` | ScreenCast portal, PipeWire stream in RAM |
| `nv12.rs` | `convert.hlsl` and its `.cso` files | The same BT.709 numbers, AVX2 with a plain way beside it |
| `encoder.rs`, `av.rs` | Media Foundation H.264 | libavcodec: NVENC, VA-API, x264 |
| `audio.rs` | WASAPI, Media Foundation AAC | PipeWire streams, AAC of libavcodec |
| `app.rs`, `ipc.rs` | Window procedure, `RegisterHotKey` | One loop with messages, Unix socket and command line |
| `tray.rs`, `toast.rs` | `Shell_NotifyIcon`, layered window | StatusNotifierItem, `org.freedesktop.Notifications` |
| `media.rs`, `games.rs` | Recycle bin, foreground window | XDG trash, Hyprland's socket |

The files of the window are in "Phase 2" below. Not on Linux yet: `share.rs`, `discord.rs`. `update.rs` is a stub, and the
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
* The wrappers add only `xdg-utils`, and for the window the recorder. The one of the user is first. FFmpeg and libva of nixpkgs
  look for the drivers in `/run/opengl-driver` by themselves. This needs `hardware.graphics.enable = true`.
* FFmpeg of nixpkgs is GPL because of x264. Who gives the finished program to others must follow that licence too.

## D. State and next steps

### Checked

On Ubuntu 24.04 without a graphics card, with a complete session: sway 1.9 without a screen, `xdg-desktop-portal` 1.18,
`xdg-desktop-portal-wlr` 0.9 with two lines changed so that it works without DMA-BUF, WirePlumber 0.4.17, mako. Once with
PipeWire 1.0.5 and FFmpeg 6.1, and once with PipeWire 1.6.12 and FFmpeg 9.1, the versions of nixos-unstable.

* The recorder: 63 tests, also without network, home folder and session, as in the sandbox of Nix.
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
* **NVENC and VA-API.** Their settings are checked against the source of FFmpeg 9.1 only.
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
   `-- player.rs  cut::Reader -> libavcodec -> pictures          (no change there)
 settings.rs  ------------------- openclip.ini ----------------> settings.rs
```

| File | Lines | State | What |
| --- | --: | --- | --- |
| `Cargo.toml` | 102 | +23 | Feature, optional crates, second program, profile `gui` |
| `flake.nix` | 154 | +61 −23 | Second derivation, `libxkbcommon`, menu entry and icon |
| `ui.rs` | 7137 | +510 −828 | What named Windows went to `ui/shell.rs`. New: what both windows do with the mouse, the keys and time |
| `ui/shell.rs` | 699 | moved | The window procedure, the keys and the text field of Windows |
| `look.rs` | 322 | moved | Colours, shadows, glass and the reader for icons, from `gfx.rs` |
| `gfx.rs` | 649 | +33 −302 | Direct2D, now only for Windows |
| `cut.rs` | 1557 | +56 | `Reader`: the frames of a clip, for thumbnails and later for playback |
| `gui.rs` | 84 | new | The start of `openclip-ui` |
| `linux/shell.rs` | 1189 | new | The window of Wayland, with the same names as `ui/shell.rs` |
| `linux/gfx.rs` | 778 | new | The same `Canvas` with tiny-skia and cosmic-text |
| `linux/paint.rs` | 721 | new | From a list to pixels |
| `linux/player.rs` | 437 | new | libavcodec for thumbnails, the timeline and the picture of the viewer |
| `linux/field.rs` | 185 | new | The text field |
| `linux/ask.rs` | 23 | new | One question to the socket, for the window and for the command line |
| `linux/screens.rs`, `linux/share.rs` | 36 | stubs | The portal chooses the screen. Copies for Discord come later. |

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
| 2 | next | **Playback.** A thread with `cut::Reader` and libavcodec, first on the processor and then with VA-API. The picture goes to a `wl_subsurface` below the window, as NV12 where the compositor takes it, and the window has a transparent hole there. So the compositor scales, and no pixel of the video goes through `paint.rs`. Sound through PipeWire: its clock leads, and the picture follows. |
| 3 | | **Cut.** `cut::cut` is ready: it takes a decoder and an encoder as functions, and `av.rs` has both. Then `media::levels` for the line of the sound, and the volume of each track. |
| 4 | | Copies for Discord, input methods (`text-input-v3`) for names in Japanese or Chinese, a line in the tray menu that opens the window |

Until then the window says it when somebody presses one of these buttons.

`openclip-ui --shots OUT CLIPS` draws 73 pictures of all pages to PNG files, without a desktop. This shows a change of the look
at once.

**Checked** in the same session as the recorder, with a mouse and a keyboard that a program moves: open, search, menus, rename
with letters like ö and ß, delete, trash, undo, copy a file, save, record, stop, settings and their effect in the recorder,
recorder off and on, folder dialog with a stand-in for the portal, scales 1, 1.25 and 1.5, tiles, 60 sizes in one second, full
screen, a compositor that goes away. While nobody touches it, it needs about 0.5 % of one core with the focus, because the dots
of the button turn, and nothing when the recorder is off. 56 tests, as in the sandbox of Nix too.

**Not checked:** Hyprland itself, a real screen with its real rate, a touchpad, dragging a clip to another program, and dead keys.

### Phase 3: pictures without a copy, and the voice chat

This does not need phase 2. With a screen of more than 60 Hz, or with 4K, do it first.

* **Pictures without a copy.** Offer DMA-BUF with modifiers in `capture.rs`, import them with VA-API, and let `scale_vaapi` make
  NV12 with BT.709. For NVENC: import with Vulkan or EGL and give them to CUDA. Then `convert` gets a surface in place of a
  pointer, and `encoder.rs` leaves out its upload.
  This is for the motion too. The portal of Hyprland waits 6 ms or longer after each copy. Calculated from its source, a screen
  with 60 Hz gives all its pictures. One with 120 Hz gives 120 per second when a copy needs 0.3 ms, but only 80, with uneven
  distances, when it needs 2 ms. So motion can shake a little on fast screens today.
* **Track for the voice chat.** Capture the stream of Discord by its node in PipeWire and put it into lane 1, which is there
  already. The game is then the sum of all other streams.
