//! Validate one native file drop before offering to open it as SQLite.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

const MAGIC: &[u8] = b"SQLite format 3\0";
// The format has a 100-byte database header. A magic prefix alone is not a database.
const HEADER_BYTES: usize = 100;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SqliteDrop {
    pub path: String,
    pub name: String,
}

pub(crate) fn single_path(paths: &[PathBuf]) -> Result<PathBuf, &'static str> {
    match paths {
        [path] => Ok(path.clone()),
        _ => Err("Drop one SQLite database file at a time."),
    }
}

pub(crate) fn validate(path: &Path) -> Result<SqliteDrop, &'static str> {
    // Don't follow file URLs, relative paths or explicit device/share paths from the drag source.
    if !path.is_absolute() {
        return Err("Drop a local SQLite database file.");
    }
    #[cfg(windows)]
    if matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if !matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
    ) {
        return Err("Drop a local SQLite database file.");
    }
    let text = path
        .to_str()
        .filter(|text| !text.chars().any(char::is_control))
        .ok_or("This file name can’t be entered as a connection path.")?;
    let meta = path.metadata().map_err(|_| "Couldn’t access this file. It may have moved.")?;
    if !meta.is_file() {
        return Err("Drop a SQLite database file, not a folder or special file.");
    }
    let mut file = File::open(path).map_err(|_| "Couldn’t read this file.")?;
    let mut header = [0; HEADER_BYTES];
    if let Err(err) = file.read_exact(&mut header) {
        return Err(if err.kind() == std::io::ErrorKind::UnexpectedEof {
            "This file does not have a SQLite database header."
        } else {
            "Couldn’t read this file."
        });
    }
    if !header.starts_with(MAGIC) {
        return Err("This file does not have a SQLite database header.");
    }
    let name = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default().trim();
    Ok(SqliteDrop {
        path: text.to_owned(),
        name: if name.is_empty() { "SQLite database" } else { name }.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let unique =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("theta-sqlite-drop-{}-{unique}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn existing_extensionless_database_and_custom_file_name() {
        let fixture = Fixture::new();
        let mut header = [0; HEADER_BYTES];
        header[..MAGIC.len()].copy_from_slice(MAGIC);
        for (file, expected) in [("café south ", "café south"), ("observations.SQLITE", "observations")] {
            let path = fixture.0.join(file);
            std::fs::write(&path, header).unwrap();
            let result = validate(&path).unwrap();
            assert_eq!(result.name, expected);
            assert_eq!(result.path, path.to_str().unwrap());
            assert_eq!(std::fs::read(path).unwrap(), header);
        }
    }

    #[test]
    fn rejects_invalid_short_missing_and_directory_paths_without_creating() {
        let fixture = Fixture::new();
        let fake = fixture.0.join("not a database.sqlite3");
        std::fs::write(&fake, [7u8; HEADER_BYTES]).unwrap();
        assert!(validate(&fake).unwrap_err().contains("header"));
        std::fs::write(&fake, MAGIC).unwrap();
        assert!(validate(&fake).unwrap_err().contains("header"));
        let missing = fixture.0.join("missing.db");
        assert!(validate(&missing).is_err());
        assert!(!missing.exists());
        assert!(validate(&fixture.0).unwrap_err().contains("folder"));
        assert!(validate(Path::new("relative.db")).unwrap_err().contains("local"));
    }

    #[test]
    fn rejects_empty_and_multiple_file_drops() {
        let a = PathBuf::from("a.db");
        let b = PathBuf::from("b.db");
        assert!(single_path(&[]).is_err());
        assert_eq!(single_path(std::slice::from_ref(&a)).unwrap(), a);
        assert!(single_path(&[a, b]).is_err());
    }
}
