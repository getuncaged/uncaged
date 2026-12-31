use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use super::{FileLock, write_private_atomic};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp_dir() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("uncaged-fsutil-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn entries(dir: &PathBuf) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn replaces_the_file_and_leaves_no_staging_file() {
    let dir = temp_dir();
    let path = dir.join("engine.json");
    std::fs::write(&path, "old").unwrap();

    write_private_atomic(&path, b"new").unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    assert_eq!(entries(&dir), vec!["engine.json".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn creates_missing_parent_directories() {
    let dir = temp_dir();
    let path = dir.join("nested").join("connections.json");

    write_private_atomic(&path, b"{}").unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_write_keeps_the_old_file() {
    let dir = temp_dir();
    // A directory where the file should be: the rename over it fails.
    let path = dir.join("engine.json");
    std::fs::create_dir_all(path.join("occupied")).unwrap();

    assert!(write_private_atomic(&path, b"new").is_err());

    assert!(path.join("occupied").is_dir(), "the old entry is untouched");
    assert_eq!(entries(&dir), vec!["engine.json".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn the_file_is_private_and_a_symlink_keeps_pointing_at_it() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = temp_dir();
    let target = dir.join("real.json");
    std::fs::write(&target, "old").unwrap();
    let link = dir.join("connections.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    write_private_atomic(&link, b"new").unwrap();

    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_lock_is_released_when_dropped() {
    let dir = temp_dir();
    let path = dir.join("connections.json");

    drop(FileLock::acquire(&path).unwrap());
    // Would block forever if the first lock were still held.
    let _again = FileLock::acquire(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The setup script writes the same file, with the user's key in it.
#[cfg(unix)]
// No terminal window to flash: this only runs on Unix.
#[allow(clippy::disallowed_types)]
#[test]
fn the_setup_script_makes_an_existing_config_private() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("engine.json");
    std::fs::write(&config, "{}").unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../script/uncaged-setup");
    let mut child = Command::new("bash")
        .arg(script)
        .env("HOME", dir.path())
        .env("UNCAGED_CONFIG", &config)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // OpenAI, a key and a model.
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"2\nsk-test\ngpt-4o\n").unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());

    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("sk-test")
    );
    let mode = std::fs::metadata(&config).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
