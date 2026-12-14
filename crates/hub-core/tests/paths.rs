use std::fs;
use std::io::ErrorKind;

use hub_core::paths::VrchatPaths;
use hub_core::Error;

#[test]
fn discovers_single_user() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let osc_avatars_dir = root.join("OSC/usr_abc/Avatars");
    fs::create_dir_all(&osc_avatars_dir).unwrap();

    let paths = VrchatPaths::discover(root).unwrap();
    assert_eq!(paths.user_id, "usr_abc");
    assert_eq!(paths.root, root);
    assert_eq!(paths.osc_avatars_dir, osc_avatars_dir);
    assert_eq!(paths.lad_dir, root.join("LocalAvatarData/usr_abc"));
}

#[test]
fn discover_without_osc_uses_log_login() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("output_log_2026-12-01_12-00-00.txt"),
        "2026.12.01 12:00:00 Log - post login checks for Older (usr_older)\n",
    )
    .unwrap();
    fs::write(
        root.join("output_log_2026-12-02_12-00-00.txt"),
        "2026.12.02 12:00:00 Log - post login checks for Owner (usr_from_log)\n",
    )
    .unwrap();
    fs::write(
        root.join("output_log_2026-12-03_12-00-00.txt"),
        "2026.12.03 12:00:00 Log - Starting VRChat\n",
    )
    .unwrap();

    let paths = VrchatPaths::discover(root).unwrap();
    assert_eq!(paths.user_id, "usr_from_log");
    assert_eq!(paths.osc_avatars_dir, root.join("OSC/usr_from_log/Avatars"));
    assert!(!paths.osc_avatars_dir.exists());
    assert_eq!(paths.lad_dir, root.join("LocalAvatarData/usr_from_log"));
}

#[test]
fn discover_without_osc_or_login_uses_hint() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("output_log_2026-12-03_12-00-00.txt"),
        "2026.12.03 12:00:00 Log - Starting VRChat\n",
    )
    .unwrap();

    let paths = VrchatPaths::discover_with_hint(root, Some("usr_hint")).unwrap();
    assert_eq!(paths.user_id, "usr_hint");
    assert_eq!(paths.osc_avatars_dir, root.join("OSC/usr_hint/Avatars"));
    assert_eq!(paths.lad_dir, root.join("LocalAvatarData/usr_hint"));
}

#[test]
fn discover_nothing_is_waiting() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();

    let error = VrchatPaths::discover(root).unwrap_err();
    assert!(matches!(&error, Error::Io(err) if err.kind() == ErrorKind::NotFound));
    assert_eq!(
        error.to_string(),
        format!("io: no VRChat login found yet in {}", root.display())
    );
}

#[test]
fn missing_root_errors() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("missing");
    let error = VrchatPaths::discover(&root).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("io: VRChat folder not found at {}", root.display())
    );
}
