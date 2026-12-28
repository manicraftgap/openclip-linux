//! The clips in the folder of the user. This was in media.rs before.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone)]
pub struct Clip {
    pub path: PathBuf,
    pub time: SystemTime,
    pub bytes: u64,
    /// Seconds. Known after the thumbnail was loaded.
    pub len: Option<f64>,
    /// The game it shows. `rescan` in `ui.rs` fills it in.
    pub game: Option<String>,
}

impl Clip {
    pub fn name(&self) -> String {
        self.path.file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned())
    }
}

/// All clips in the folder and its direct subfolders. The newest is first.
pub fn scan(folder: &Path) -> Vec<Clip> {
    fn add(dir: &Path, deep: bool, out: &mut Vec<Clip>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            let path = e.path();
            if m.is_dir() {
                if deep {
                    add(&path, false, out);
                }
                continue;
            }
            let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if matches!(ext.as_str(), "mp4" | "mkv" | "mov") {
                out.push(Clip { path, time: m.modified().unwrap_or(SystemTime::UNIX_EPOCH), bytes: m.len(), len: None, game: None });
            }
        }
    }
    let mut v = vec![];
    // The Windows shell takes only `\\` in paths.
    #[cfg(windows)]
    let folder = &PathBuf::from(folder.display().to_string().replace('/', "\\"));
    add(folder, true, &mut v);
    v.sort_by(|a, b| b.time.cmp(&a.time));
    v
}
