//! The clips on the disk: free space and the trash. The recorder needs no more. To play and to cut clips is for the window,
//! which is not here yet.

pub use crate::clips::*;
use std::ffi::CString;
use std::io::{Error, ErrorKind, Result, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Free bytes at the place of this folder.
pub fn free_space(folder: &Path) -> Option<u64> {
    let p = CString::new(folder.ancestors().find(|p| p.is_dir())?.as_os_str().as_bytes()).ok()?;
    // Safe: it only writes to `s`.
    unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(p.as_ptr(), &mut s) == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
    }
}

/// A file that went to the trash: where it was, and where it is now.
pub type Binned = (PathBuf, PathBuf);

/// Move files to the trash. Gives those that went there, and those that stay because of `safe`.
/// `safe`: a file that cannot go to the trash stays. Without it, such a file is deleted.
pub unsafe fn recycle(paths: &[PathBuf], safe: bool) -> (Vec<Binned>, Vec<PathBuf>) {
    let (mut gone, mut stay) = (vec![], vec![]);
    for p in paths {
        match trash(p) {
            Ok(to) => gone.push((p.clone(), to)),
            Err(e) if safe => {
                crate::log::note(format!("A clip cannot go to the trash: {e}"));
                stay.push(p.clone());
            }
            Err(_) => drop(std::fs::remove_file(p)),
        }
    }
    (gone, stay)
}

/// The rules are in the "Trash specification" of freedesktop.org: a folder for the files, and one for a note about each.
/// A file does not leave its disk. For another disk than the one of the home folder there is a trash on that disk.
fn trash(file: &Path) -> Result<PathBuf> {
    let file = std::path::absolute(file)?;
    let dev = std::fs::symlink_metadata(&file)?.dev();
    let home = crate::os::data_folder("Trash");
    std::fs::create_dir_all(&home)?;
    let (bin, note) = if std::fs::metadata(&home)?.dev() == dev {
        (home, file.clone())
    } else {
        // The highest folder that is still on this disk.
        let top = file.ancestors().skip(1).take_while(|p| std::fs::metadata(p).is_ok_and(|m| m.dev() == dev)).last().ok_or(ErrorKind::NotFound)?;
        (top.join(format!(".Trash-{}", libc_uid())), file.strip_prefix(top).map_err(Error::other)?.to_path_buf())
    };
    for d in ["files", "info"] {
        std::fs::create_dir_all(bin.join(d))?;
    }
    let (stem, end) = (file.file_stem().unwrap_or_default().to_string_lossy().into_owned(), file.extension().map_or(String::new(), |e| format!(".{}", e.to_string_lossy())));
    let t = crate::os::local_time();
    let text = format!(
        "[Trash Info]\nPath={}\nDeletionDate={:04}-{:02}-{:02}T{:02}:{:02}:{:02}\n",
        escape(note.as_os_str().as_bytes()), t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    for n in 1..10_000 {
        let name = if n == 1 { format!("{stem}{end}") } else { format!("{stem} {n}{end}") };
        let info = bin.join("info").join(format!("{name}.trashinfo"));
        // The note takes the name. Then no other program can use it.
        match std::fs::File::options().write(true).create_new(true).open(&info) {
            Ok(mut f) => f.write_all(text.as_bytes())?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
        let to = bin.join("files").join(&name);
        match crate::os::rename_new(&file, &to) {
            Ok(()) => return Ok(to),
            Err(e) => {
                let _ = std::fs::remove_file(&info);
                if e.kind() != ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

fn libc_uid() -> u32 {
    unsafe { libc::getuid() }
}

/// The form of a path in a URL.
pub fn escape(p: &[u8]) -> String {
    p.iter().map(|b| if b.is_ascii_alphanumeric() || b"/-_.~".contains(b) { (*b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The sound from `a` to `b` seconds, as 48 kHz stereo. Only for the clips of OpenClip.
#[cfg(test)]
pub unsafe fn pcm(path: &Path, a: f64, b: f64) -> Result<Vec<f32>> {
    use crate::audio::RATE;
    use crate::av::{self, ff};
    let mut d = av::Coder::decoder(ff::AVCodecID::AV_CODEC_ID_AAC)?;
    d.sample_rate = RATE as i32;
    ff::av_channel_layout_default(&mut d.ch_layout, 2);
    d.set_header(&[0x11, 0x90])?;
    d.open(&[])?;
    let mut f = av::Frame::new()?;
    let mut out = vec![0f32; ((b - a) * RATE as f64) as usize * 2];
    let mut end = 0;
    for (time, data) in crate::cut::first_sound(path)? {
        d.send_packet(Some(&av::Packet::of(&data)?))?;
        while d.receive_frame(&mut f)? {
            for i in 0..f.nb_samples as usize {
                let at = ((time - a) * RATE as f64).round() as i64 + i as i64;
                if let Ok(at) = usize::try_from(at) {
                    if at * 2 + 1 < out.len() {
                        (0..2).for_each(|c| out[at * 2 + c] = *(f.data[c] as *const f32).add(i));
                        end = end.max(at + 1);
                    }
                }
            }
        }
    }
    out.truncate(end * 2);
    Ok(out)
}

/// The length of a clip, from its sound.
#[cfg(test)]
pub unsafe fn seconds(path: &Path) -> Result<f64> {
    Ok(pcm(path, 0.0, 1000.0)?.len() as f64 / 2.0 / crate::audio::RATE as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_to_the_trash() {
        let d = std::env::temp_dir().join(format!("openclip-trash-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a clip ä%.mp4");
        let mut places = vec![];
        for text in ["one", "two"] {
            std::fs::write(&p, text).unwrap();
            let (gone, stay) = unsafe { recycle(&[p.clone(), d.join("not there.mp4")], true) };
            assert!(gone.len() == 1 && stay.len() == 1 && !p.exists() && gone[0].0 == p);
            assert_eq!(std::fs::read_to_string(&gone[0].1).unwrap(), text);
            places.push(gone[0].1.clone());
        }
        // The second file with the same name does not replace the first one.
        assert!(places[0] != places[1]);
        let info = places[0].parent().unwrap().parent().unwrap().join("info/a clip ä%.mp4.trashinfo");
        let note = std::fs::read_to_string(&info).unwrap();
        assert!(note.starts_with("[Trash Info]\nPath=/") && note.contains("a%20clip%20%C3%A4%25.mp4\nDeletionDate=20"), "{note}");
        std::fs::remove_dir_all(d).unwrap();
        std::fs::remove_dir_all(info.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn space() {
        let free = free_space(&std::env::temp_dir().join("not/there")).unwrap();
        assert!(free > 0 && free < 1 << 60);
    }
}
