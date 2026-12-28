//! Paths and programs in the one form that scia, git, cargo and the backend share, whatever the system writes.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The canonical path as other programs write it. That of Windows begins with `\\?\`, which none of them does, so that no
/// two would be the same.
#[allow(
    clippy::disallowed_methods,
    reason = "this is what the others are to use"
)]
pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    let canonical = path.canonicalize()?;
    let plain = canonical.to_str().and_then(without_prefix);
    Ok(plain.unwrap_or(canonical))
}

/// `None` for a path that needs the prefix, one of a network share, where the backend keeps it, or one that has none.
fn without_prefix(path: &str) -> Option<PathBuf> {
    /// What a program that does not ask for more can open.
    const LONGEST: usize = 259;
    let plain = path.strip_prefix(r"\\?\")?;
    let of_drive = plain.get(1..)?.starts_with(r":\");
    (of_drive && plain.encode_utf16().count() <= LONGEST).then(|| plain.into())
}

/// The path as answers name it, with `/` between its parts.
pub fn shown(path: &Path) -> String {
    slashed(&path.to_string_lossy())
}

pub fn slashed(path: &str) -> String {
    path.replace(std::path::MAIN_SEPARATOR, "/")
}

/// An absolute path in the form in which two of the same are equal: servers write `c:\a`, `C:/a` and, in a URI, `/c:/a`.
pub fn comparable(path: &str) -> String {
    if cfg!(windows) {
        of_drive(&slashed(path))
    } else {
        path.to_owned()
    }
}

fn of_drive(path: &str) -> String {
    let bare = path.strip_prefix('/').unwrap_or(path);
    let mut characters = bare.chars();
    match (characters.next(), characters.next()) {
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic() => {
            format!("{}{}", drive.to_ascii_uppercase(), &bare[1..])
        }
        _ => path.to_owned(),
    }
}

/// The text without the drive that it begins with, whose colon is no end of a name.
pub fn without_drive(text: &str) -> &str {
    match text.as_bytes() {
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => &text[2..],
        _ => text,
    }
}

/// The file that npm installs for a program: on Windows a script.
pub fn script_of(program: &str) -> String {
    let ending = if cfg!(windows) { ".cmd" } else { "" };
    format!("{program}{ending}")
}

/// The files that a program may be in a directory of PATH, the same one twice where a script needs no ending.
pub fn files_of(program: &str) -> [String; 2] {
    let own = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    [own, script_of(program)]
}

/// A command for a program in PATH. The system itself finds no script on Windows.
pub fn command(program: &str) -> Command {
    let script = || {
        let directories = std::env::var_os("PATH")?;
        let files = files_of(program);
        std::env::split_paths(&directories)
            .flat_map(|directory| files.iter().map(move |file| directory.join(file)))
            .find(|file| file.is_absolute() && file.is_file())
    };
    let found = if cfg!(windows) { script() } else { None };
    Command::new(found.unwrap_or_else(|| program.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_of_windows_loses_only_a_prefix_that_it_can_do_without() {
        let plain = |path: &str| without_prefix(path).map(|path| path.to_str().unwrap().to_owned());
        assert_eq!(plain(r"\\?\C:\a\я").as_deref(), Some(r"C:\a\я"));
        assert_eq!(plain(r"\\?\UNC\server\a"), None);
        assert_eq!(plain(r"\\?\Volume{1}\a"), None);
        assert_eq!(plain(&format!(r"\\?\C:\{}", "a".repeat(257))), None);
        assert_eq!(plain("/a"), None);
    }

    #[test]
    fn a_drive_is_the_same_however_it_is_written() {
        for path in ["c:/a/B", "C:/a/B", "/c:/a/B"] {
            assert_eq!(of_drive(path), "C:/a/B");
        }
        for path in ["/a/b", "//server/a", "я:/a", ""] {
            assert_eq!(of_drive(path), path);
        }
        assert_eq!(without_drive(r"C:\a.rs:1:я"), r"\a.rs:1:я");
        assert_eq!(without_drive("a.rs:/b"), "a.rs:/b");
    }
}
