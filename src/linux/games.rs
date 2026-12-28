//! Which window is in front? On Wayland a program cannot see the windows of other programs. But Hyprland tells it over its
//! own socket: the class and the title of the window, its process, and what a program says about its content.
//! On another desktop there is no answer, and each clip is from the "Desktop".
//!
//! Is it a game? As on Windows, only a sure sign counts: Steam started it, or the program itself says so.

use super::*;
use std::os::unix::net::UnixStream;

/// The window in front, as Hyprland describes it.
#[derive(Default, Debug, PartialEq)]
struct Front {
    pid: u32,
    class: String,
    title: String,
    /// The program says that this window shows a game (`content-type-v1`).
    game: bool,
}

/// One line of the answer, for example `    "class": "steam_app_620",`.
fn field(json: &str, name: &str) -> Option<String> {
    let v = json.lines().find_map(|l| l.trim_start().strip_prefix(&format!("\"{name}\": ")))?.trim_end().trim_end_matches(',');
    let Some(v) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else { return Some(v.into()) };
    let (mut out, mut c) = (String::new(), v.chars());
    while let Some(x) = c.next() {
        out.push(match (x, c.as_str().chars().next()) {
            ('\\', Some(n)) => {
                c.next();
                match n {
                    'n' | 'r' | 't' | 'b' | 'f' => ' ',
                    'u' => {
                        let code = c.as_str().get(..4).and_then(|h| u32::from_str_radix(h, 16).ok());
                        c = c.as_str().get(4..).unwrap_or("").chars();
                        code.and_then(char::from_u32).unwrap_or(' ')
                    }
                    n => n,
                }
            }
            _ => x,
        });
    }
    Some(out)
}

fn read_front(json: &str) -> Option<Front> {
    Some(Front {
        pid: field(json, "pid")?.parse().ok()?,
        class: field(json, "class")?,
        title: field(json, "title").unwrap_or_default(),
        game: field(json, "contentType").as_deref() == Some("game"),
    })
}

fn front() -> Option<Front> {
    use std::io::Write;
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("hypr").join(std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?);
    let mut s = UnixStream::connect(dir.join(".socket.sock")).ok()?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
    s.write_all(b"j/activewindow").ok()?;
    let mut t = vec![];
    s.read_to_end(&mut t).ok()?;
    read_front(&String::from_utf8_lossy(&t))
}

/// The number that Steam gives to a game when it starts it. It stays with all processes of the game, also under Proton.
fn steam_number(class: &str, environ: &[u8]) -> Option<u32> {
    let of = |name: &str| environ.split(|b| *b == 0).find_map(|v| std::str::from_utf8(v).ok()?.strip_prefix(name)?.strip_prefix('=')?.parse::<u32>().ok());
    class.strip_prefix("steam_app_").and_then(|n| n.parse().ok()).or_else(|| of("SteamAppId")).or_else(|| of("SteamGameId")).filter(|n| *n > 0)
}

/// The folders where Steam can have games. `libraryfolders.vdf` has those on other disks.
fn steam_libraries(home: &Path) -> Vec<PathBuf> {
    let mut v = vec![];
    for base in [".local/share/Steam", ".steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"] {
        let base = home.join(base);
        let text = std::fs::read_to_string(base.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
        v.push(base.join("steamapps"));
        v.extend(text.lines().filter_map(|l| l.trim().strip_prefix("\"path\"")).map(|p| Path::new(p.trim().trim_matches('"')).join("steamapps")));
    }
    v
}

/// The name that Steam has for this number. Programs that the user added to Steam have none.
fn steam_name(number: u32, libraries: &[PathBuf]) -> Option<String> {
    let t = libraries.iter().find_map(|l| std::fs::read_to_string(l.join(format!("appmanifest_{number}.acf"))).ok())?;
    let n = t.lines().find_map(|l| l.trim().strip_prefix("\"name\""))?;
    Some(clean(n.trim().trim_matches('"')))
}

fn judge(f: &Front, exe: &str, environ: &[u8], own: &[(String, String)], home: &Path) -> Verdict {
    use Verdict::*;
    let file = Path::new(exe).file_name().map_or(String::new(), |n| n.to_string_lossy().to_lowercase());
    if let Some(g) = own.iter().find(|g| g.0.eq_ignore_ascii_case(&f.class) || g.0 == exe || g.0.eq_ignore_ascii_case(&file)) {
        return Game(g.1.clone());
    }
    let class = f.class.to_lowercase();
    if [file.as_str(), class.as_str(), class.rsplit('.').next().unwrap_or("")].iter().any(|n| NEVER.contains(n) || is_helper(n)) {
        return Never;
    }
    let title = clean(&f.title);
    if let Some(n) = steam_number(&f.class, environ) {
        return steam_name(n, &steam_libraries(home)).or(Some(title).filter(|t| !t.is_empty())).map_or(Unknown, Game);
    }
    // Minecraft runs in Java. The window title is the only sign.
    if title.starts_with("Minecraft") && (file.starts_with("java") || class.starts_with("minecraft")) {
        return Game("Minecraft".into());
    }
    if f.game && !title.is_empty() {
        return Game(title);
    }
    Unknown
}

/// The open programs, to add a missing game. The window for Linux does not show this list yet.
#[allow(dead_code)]
pub fn programs(_: &[(String, String)]) -> Vec<(String, String)> {
    vec![]
}

impl Watch {
    /// Which window is in front, and is it a game? Here a window is known by its process.
    pub unsafe fn see(&mut self) {
        let f = front().unwrap_or_default();
        let new = f.pid != self.last.1;
        if new {
            self.last = (f.pid as isize, f.pid);
            (self.since, self.tries, self.looks) = (Some(Instant::now()), 0, 0);
            self.exe = std::fs::read_link(format!("/proc/{}/exe", f.pid)).map_or(String::new(), |p| p.to_string_lossy().into_owned());
            // Back to the game: it stays a game.
            self.verdict = self.playing.as_ref().filter(|p| p.window == self.last.0).map_or(Verdict::Unknown, |p| Verdict::Game(p.name.clone()));
        }
        if self.verdict == Verdict::Unknown && f.pid != 0 {
            let late = self.tries < AGAIN.len() && self.since.is_some_and(|t| t.elapsed() >= Duration::from_secs(AGAIN[self.tries]));
            self.tries += late as usize;
            if new || late || f.game || (is_java(&self.exe) && f.title != self.title) {
                let environ = std::fs::read(format!("/proc/{}/environ", f.pid)).unwrap_or_default();
                self.verdict = judge(&f, &self.exe, &environ, &self.own, &crate::os::home());
            }
        }
        self.title = f.title;
        if self.playing.as_ref().is_some_and(|g| !Path::new(&format!("/proc/{}", g.window)).exists()) {
            self.playing = None;
        }
        if let Verdict::Game(name) = &self.verdict {
            // Some games start another process for their window. It is the same game.
            let same = self.playing.as_ref().filter(|p| p.name == *name);
            if same.map_or(true, |p| p.window != self.last.0) {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs());
                let since = same.map_or(now, |p| p.since);
                self.playing = Some(Game { name: name.clone(), exe: self.exe.clone(), window: self.last.0, since });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The form of Hyprland 0.57 (`src/ipc/s1/Commands.cpp`), made shorter.
    const ANSWER: &str = "{\n    \"address\": \"0x55d0c8a0\",\n    \"mapped\": true,\n    \"at\": [0, 0],\n    \"workspace\": {\n        \"id\": 1,\n        \"type\": \"id\",\n        \"name\": \"1\"\n    },\n    \"class\": \"steam_app_620\",\n    \"title\": \"Portal 2 - \\\"co-op\\\" \\u00e4\",\n    \"initialClass\": \"steam_app_620\",\n    \"pid\": 4711,\n    \"fullscreen\": 2,\n    \"contentType\": \"game\",\n    \"stableId\": \"1\"\n}";

    #[test]
    fn answer_of_hyprland() {
        let f = read_front(ANSWER).unwrap();
        assert_eq!(f, Front { pid: 4711, class: "steam_app_620".into(), title: "Portal 2 - \"co-op\" ä".into(), game: true });
        assert_eq!(read_front("{}"), None);
    }

    #[test]
    fn sure_signs() {
        let home = std::env::temp_dir().join(format!("openclip-steam-{}", std::process::id()));
        let apps = home.join("other disk/steamapps");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::create_dir_all(home.join(".local/share/Steam/steamapps")).unwrap();
        std::fs::write(home.join(".local/share/Steam/steamapps/libraryfolders.vdf"), format!("\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}", home.join("other disk").display())).unwrap();
        std::fs::write(apps.join("appmanifest_620.acf"), "\"AppState\"\n{\n\t\"appid\"\t\t\"620\"\n\t\"name\"\t\t\"Portal™ 2\"\n}").unwrap();
        let own = [("my-game".to_string(), "My Game".to_string())];
        let of = |class: &str, title: &str, exe: &str, environ: &[u8], game: bool| judge(&Front { pid: 1, class: class.into(), title: title.into(), game }, exe, environ, &own, &home);
        let game = |n: &str| Verdict::Game(n.into());
        assert_eq!(of("steam_app_620", "Portal 2 - Vulkan", "/x/wine64-preloader", b"", false), game("Portal 2"));
        assert_eq!(of("portal2_linux", "PORTAL 2", "/x/portal2_linux", b"A=1\0SteamAppId=620\0B=2", false), game("Portal 2"));
        // A program that the user added to Steam: its window has the name.
        assert_eq!(of("steam_app_3000000000", "Some Game", "/x/wine", b"", false), game("Some Game"));
        assert_eq!(of("my-game", "x", "/x/y", b"", false), game("My Game"));
        assert_eq!(of("other", "x", "/opt/my-game", b"", false), game("My Game"));
        assert_eq!(of("Minecraft 1.21.4", "Minecraft 1.21.4 - Multiplayer", "/nix/store/x/bin/java", b"", false), game("Minecraft"));
        assert_eq!(of("gamescope", "Celeste", "/x/gamescope", b"", true), game("Celeste"));
        // Steam itself, a browser that Steam started, and an editor.
        assert_eq!(of("steam", "Steam", "/x/steam", b"", false), Verdict::Never);
        assert_eq!(of("firefox", "Minecraft wiki", "/x/firefox", b"SteamAppId=620", false), Verdict::Never);
        assert_eq!(of("org.mozilla.firefox", "x", "/x/.firefox-wrapped", b"", true), Verdict::Never);
        assert_eq!(of("dev.zed.Zed", "main.rs", "/x/zed", b"", false), Verdict::Unknown);
        std::fs::remove_dir_all(home).unwrap();
    }
}
