use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, Local, TimeZone};
use hub_core::db::Db;
use hub_core::steamvr::{
    manifest_json, set_tile, set_tile_setting, steam_paths_from, tile_setting, SteamPaths, APP_KEY,
};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Fixture {
    dir: TempDir,
    steam: SteamPaths,
    exe: PathBuf,
    data: PathBuf,
    now: DateTime<Local>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let steam = SteamPaths {
            config: dir.path().join("steam config"),
        };
        let exe = dir.path().join("programs").join("hub-app.exe");
        let data = dir.path().join("data");
        fs::create_dir(&steam.config).unwrap();
        fs::create_dir(exe.parent().unwrap()).unwrap();
        let now = Local.with_ymd_and_hms(2026, 12, 6, 12, 30, 5).unwrap();
        Self {
            dir,
            steam,
            exe,
            data,
            now,
        }
    }

    fn manifest(&self) -> PathBuf {
        self.exe.with_file_name("avatar-hub.vrmanifest")
    }

    fn appconfig(&self) -> PathBuf {
        self.steam.config.join("appconfig.json")
    }

    fn vrappconfig(&self) -> PathBuf {
        self.steam
            .config
            .join("vrappconfig/avatar-hub.overlay.vrappconfig")
    }

    fn set(&self, on: bool) {
        set_tile(&self.steam, &self.exe, &self.data, on, self.now).unwrap();
    }

    fn read_config(&self) -> Value {
        serde_json::from_slice(&fs::read(self.appconfig()).unwrap()).unwrap()
    }
}

#[test]
fn registration_needs_both_the_manifest_and_the_config_entry() {
    let f = Fixture::new();
    let registered = || hub_core::steamvr::registered(&f.steam, &f.exe);
    assert!(!registered());
    f.set(true);
    assert!(registered());
    fs::remove_file(f.manifest()).unwrap();
    assert!(!registered());
    f.set(true);
    f.set(false);
    assert!(!registered());
}

#[test]
fn on_adds_manifest_once() {
    let f = Fixture::new();
    fs::write(
        f.appconfig(),
        r#"{"manifest_paths":["other.vrmanifest"],"keep":{"n":4}}"#,
    )
    .unwrap();
    f.set(true);
    let expected = json!({"manifest_paths": ["other.vrmanifest", f.manifest()], "keep": {"n": 4}});
    assert_eq!(f.read_config(), expected);
    f.set(true);
    assert_eq!(f.read_config(), expected);
    let manifest_text = fs::read_to_string(f.manifest()).unwrap();
    assert_eq!(manifest_text, manifest_json(&f.exe));
    let manifest: Value = serde_json::from_str(&manifest_text).unwrap();
    let app = &manifest["applications"][0];
    assert_eq!(app["app_key"], APP_KEY);
    assert_eq!(app["launch_type"], "binary");
    assert_eq!(app["binary_path_windows"], json!(f.exe));
    assert_eq!(app["arguments"], "--vr-overlay");
    assert_eq!(app["is_dashboard_overlay"], true);
    assert_eq!(app["strings"]["en_us"]["name"], "Avatar Hub");
    assert!(!app["strings"]["en_us"]["description"]
        .as_str()
        .unwrap()
        .is_empty());
}

#[test]
fn off_removes_only_ours() {
    let f = Fixture::new();
    f.set(true);
    let upper = f.manifest().to_string_lossy().to_ascii_uppercase();
    fs::write(
        f.appconfig(),
        json!({"manifest_paths": ["other.vrmanifest", upper, "second.vrmanifest"], "keep": false})
            .to_string(),
    )
    .unwrap();
    f.set(false);
    assert_eq!(
        f.read_config(),
        json!({"manifest_paths": ["other.vrmanifest", "second.vrmanifest"], "keep": false})
    );
    assert!(f.manifest().is_file());
}

#[test]
fn missing_appconfig_is_created() {
    let f = Fixture::new();
    assert!(!f.appconfig().exists());
    f.set(true);
    assert_eq!(f.read_config(), json!({"manifest_paths": [f.manifest()]}));
    assert!(!f.data.join("backups").exists());
    fs::write(f.appconfig(), r#"{"keep":3}"#).unwrap();
    f.set(true);
    assert_eq!(
        f.read_config(),
        json!({"manifest_paths": [f.manifest()], "keep": 3})
    );
}

#[test]
fn non_object_appconfig_refused_unchanged() {
    let f = Fixture::new();
    let original = b"[1, 2, 3]\n";
    fs::write(f.appconfig(), original).unwrap();
    assert!(set_tile(&f.steam, &f.exe, &f.data, true, f.now).is_err());
    assert_eq!(fs::read(f.appconfig()).unwrap(), original);
    assert!(!f.manifest().exists());
    assert!(!f.vrappconfig().exists());
    assert!(!f.data.join("backups").exists());
}

#[test]
fn backup_written_before_change() {
    let f = Fixture::new();
    let original = b"{ \"manifest_paths\": [] }\n";
    fs::write(f.appconfig(), original).unwrap();
    fs::write(&f.data, b"blocks the backup directory").unwrap();
    assert!(set_tile(&f.steam, &f.exe, &f.data, true, f.now).is_err());
    assert_eq!(fs::read(f.appconfig()).unwrap(), original);
    fs::remove_file(&f.data).unwrap();
    f.set(true);
    let backup = f.data.join("backups/steam-appconfig-20261206-123005.json");
    assert_eq!(fs::read(&backup).unwrap(), original);
    f.set(false);
    assert_eq!(fs::read(backup).unwrap(), original);
}

#[test]
fn vrappconfig_autolaunch_follows_switch() {
    let f = Fixture::new();
    for on in [true, false] {
        f.set(on);
        let value: Value = serde_json::from_slice(&fs::read(f.vrappconfig()).unwrap()).unwrap();
        assert_eq!(value, json!({"autolaunch": on, "last_launch_time": "0"}));
    }
}

#[test]
fn steam_paths_reads_config_entry() {
    let f = Fixture::new();
    let path = f.dir.path().join("openvrpaths.vrpath");
    assert!(steam_paths_from(&path).is_none());
    fs::write(
        &path,
        json!({"config": [f.steam.config, "other"]}).to_string(),
    )
    .unwrap();
    assert_eq!(steam_paths_from(&path).unwrap().config, f.steam.config);
    fs::write(&path, r#"{"config":[null,"other"]}"#).unwrap();
    assert!(steam_paths_from(&path).is_none());
}

#[test]
fn tile_setting_defaults_off() {
    let f = Fixture::new();
    let db = Db::open(&f.dir.path().join("hub.db")).unwrap();
    assert!(!tile_setting(&db).unwrap());
    set_tile_setting(&db, true).unwrap();
    assert!(tile_setting(&db).unwrap());
    set_tile_setting(&db, false).unwrap();
    assert!(!tile_setting(&db).unwrap());
}
