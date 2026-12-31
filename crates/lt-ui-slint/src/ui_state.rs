//! Window size between openings and restarts, in a file of its own.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use toml_edit::{DocumentMut, value};

/// Of the pages with forms.
const DEFAULT_SIZE: (u32, u32) = (640, 640);
pub const MIN_SIZE: (u32, u32) = (640, 480);
/// Of the main page, as high as its rows need.
pub const MAIN_MIN_SIZE: (u32, u32) = (336, 240);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiState {
    pub main_width: u32,
    /// Of the other pages.
    pub width: u32,
    pub height: u32,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            main_width: MAIN_MIN_SIZE.0,
            width: DEFAULT_SIZE.0,
            height: DEFAULT_SIZE.1,
        }
    }
}

/// The stored state; defaults when the file is missing or unreadable.
pub fn load(path: &Path) -> UiState {
    let parsed = fs::read_to_string(path)
        .ok()
        .and_then(|text| text.parse::<DocumentMut>().ok());
    let Some(doc) = parsed else {
        return UiState::default();
    };
    let size = |key: &str| {
        doc.get(key)
            .and_then(toml_edit::Item::as_integer)
            .and_then(|v| u32::try_from(v).ok())
    };
    match (size("width"), size("height")) {
        (Some(width), Some(height)) => UiState {
            main_width: size("main_width").unwrap_or(MAIN_MIN_SIZE.0),
            width,
            height,
        },
        _ => UiState::default(),
    }
}

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

fn create_unique_tmp(dir: &Path, base: &str, pid: u32) -> io::Result<(PathBuf, fs::File)> {
    for _ in 0..64 {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{base}.{pid}.{seq}.tmp"));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temporary file for ui-state",
    ))
}

pub fn save(path: &Path, state: UiState) -> io::Result<()> {
    let mut doc = DocumentMut::new();
    doc["main_width"] = value(i64::from(state.main_width));
    doc["width"] = value(i64::from(state.width));
    doc["height"] = value(i64::from(state.height));
    let dir = path.parent().expect("file in a directory");
    fs::create_dir_all(dir)?;
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ui-state");
    let (tmp, mut file) = create_unique_tmp(dir, base, std::process::id())?;
    if let Err(e) = file.write_all(doc.to_string().as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// `size` fitted to the screen (when known) and the minimum.
pub fn clamp(size: (u32, u32), min: (u32, u32), screen: Option<(u32, u32)>) -> (u32, u32) {
    let (max_w, max_h) = screen.unwrap_or((u32::MAX, u32::MAX));
    (
        size.0.min(max_w).max(min.0.min(max_w)),
        size.1.min(max_h).max(min.1.min(max_h)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_state_comes_back_and_bad_files_give_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("live-translate/ui-state.toml");
        assert_eq!(load(&path), UiState::default());
        let state = UiState {
            main_width: 400,
            width: 1000,
            height: 700,
        };
        save(&path, state).unwrap();
        assert_eq!(load(&path), state);
        fs::write(&path, "width = 1000\nheight = 700").unwrap();
        let before = UiState {
            main_width: 336,
            ..state
        };
        assert_eq!(load(&path), before, "of a version without a main width");

        for corrupt in [
            "width = ",
            "width = -5\nheight = 3",
            "\u{0}\u{1}",
            "width = \"wide\"",
        ] {
            fs::write(&path, corrupt).unwrap();
            assert_eq!(load(&path), UiState::default(), "{corrupt:?}");
        }
    }

    #[test]
    fn size_is_clamped_to_the_screen_and_the_minimum() {
        let clamp = |size, screen| clamp(size, MIN_SIZE, screen);
        assert_eq!(clamp((3000, 2000), Some((1920, 1080))), (1920, 1080));
        assert_eq!(clamp((100, 100), Some((1920, 1080))), MIN_SIZE);
        assert_eq!(clamp((1000, 700), None), (1000, 700));
        assert_eq!(clamp((1000, 700), Some((600, 400))), (600, 400));
    }

    // Windows refuses to replace a file that is just being replaced; the app itself saves one
    // size at a time.
    #[cfg(unix)]
    #[test]
    fn concurrent_saves_never_collide_on_temp_file_or_leave_leftovers() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("ui-state.toml");
        let a = UiState {
            main_width: 336,
            width: 800,
            height: 600,
        };
        let b = UiState {
            main_width: 500,
            width: 1024,
            height: 768,
        };
        std::thread::scope(|scope| {
            for state in [a, b, a, b] {
                let path = path.clone();
                scope.spawn(move || {
                    for _ in 0..20 {
                        save(&path, state).unwrap();
                    }
                });
            }
        });
        let loaded = load(&path);
        assert!(loaded == a || loaded == b, "unexpected state: {loaded:?}");
        let entries: Vec<_> = fs::read_dir(temp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["ui-state.toml"]);
    }
}
