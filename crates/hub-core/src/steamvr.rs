//! Registration for the Avatar Hub SteamVR dashboard application.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde_json::{json, Value};
use tempfile::NamedTempFile;

use crate::db::{read_meta, write_meta, Db};
use crate::{Error, Result};

pub const APP_KEY: &str = "avatar-hub.overlay";
const SETTING: &str = "steamvr_tile";
const MANIFEST: &str = "avatar-hub.vrmanifest";

pub struct SteamPaths {
    pub config: PathBuf,
}

pub fn steam_paths_from(vrpath_file: &Path) -> Option<SteamPaths> {
    let bytes = crate::read_json_bytes(fs::File::open(vrpath_file).ok()?).ok()?;
    let paths: Value = serde_json::from_slice(&bytes).ok()?;
    let config = paths["config"][0]
        .as_str()
        .filter(|path| !path.is_empty())?;
    Some(SteamPaths {
        config: config.into(),
    })
}

pub fn steam_paths() -> Option<SteamPaths> {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    steam_paths_from(&local.join("openvr/openvrpaths.vrpath"))
}

pub fn manifest_json(exe: &Path) -> String {
    json!({
        "source": "builtin",
        "applications": [{
            "app_key": APP_KEY,
            "launch_type": "binary",
            "binary_path_windows": exe.to_string_lossy(),
            "arguments": "--vr-overlay",
            "is_dashboard_overlay": true,
            "strings": {"en_us": {
                "name": "Avatar Hub",
                "description": "Browse and switch your avatars and looks."
            }}
        }]
    })
    .to_string()
}

pub fn registered(steam: &SteamPaths, exe: &Path) -> bool {
    let manifest = exe.with_file_name(MANIFEST);
    if !manifest.is_file() {
        return false;
    }
    let Ok(bytes) =
        fs::File::open(steam.config.join("appconfig.json")).and_then(crate::read_json_bytes)
    else {
        return false;
    };
    let Ok(config) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let expected = manifest.to_string_lossy().to_lowercase();
    config["manifest_paths"].as_array().is_some_and(|paths| {
        paths
            .iter()
            .filter_map(Value::as_str)
            .any(|path| path.replace('/', "\\").to_lowercase() == expected)
    })
}

pub fn set_tile(
    steam: &SteamPaths,
    exe: &Path,
    data_dir: &Path,
    on: bool,
    now: DateTime<Local>,
) -> Result<()> {
    let manifest = exe.with_file_name(MANIFEST);
    let appconfig = steam.config.join("appconfig.json");
    let original = match fs::File::open(&appconfig).and_then(crate::read_json_bytes) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let mut config: Value = match &original {
        Some(bytes) => serde_json::from_slice(bytes)?,
        None => json!({}),
    };
    let object = config
        .as_object_mut()
        .ok_or_else(|| Error::Other("SteamVR appconfig.json must be an object".into()))?;
    let paths = object
        .entry("manifest_paths")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| Error::Other("SteamVR manifest_paths must be an array".into()))?;
    let path = manifest.to_string_lossy();
    let lowercase = path.to_lowercase();
    let ours = |entry: &Value| {
        entry
            .as_str()
            .is_some_and(|path| path.to_lowercase() == lowercase)
    };
    if on {
        if !paths.iter().any(ours) {
            paths.push(json!(path));
        }
    } else {
        paths.retain(|entry| !ours(entry));
    }

    if let Some(bytes) = &original {
        backup_config(data_dir, now, bytes)?;
    }
    let app_settings_dir = steam.config.join("vrappconfig");
    fs::create_dir_all(&app_settings_dir)?;
    let app_settings = app_settings_dir.join(format!("{APP_KEY}.vrappconfig"));
    let config_file = stage(&appconfig, &serde_json::to_vec_pretty(&config)?)?;
    let settings_file = stage(
        &app_settings,
        &serde_json::to_vec_pretty(&json!({"autolaunch": on, "last_launch_time": "0"}))?,
    )?;
    if on {
        persist(stage(&manifest, manifest_json(exe).as_bytes())?, &manifest)?;
    }
    persist(config_file, &appconfig)?;
    persist(settings_file, &app_settings)
}

fn stage(path: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    let mut file = NamedTempFile::new_in(dir.unwrap_or_else(|| Path::new(".")))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn persist(file: NamedTempFile, path: &Path) -> Result<()> {
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn backup_config(data_dir: &Path, now: DateTime<Local>, bytes: &[u8]) -> Result<()> {
    let dir = data_dir.join("backups");
    fs::create_dir_all(&dir)?;
    let stamp = now.format("%Y%m%d-%H%M%S");
    let path = dir.join(format!("steam-appconfig-{stamp}.json"));
    let mut backup = stage(&path, bytes)?;
    let mut destination = path;
    // Keep both backups if the switch changes twice in one second.
    let mut sequence = 0;
    loop {
        match backup.persist_noclobber(&destination) {
            Ok(_) => return Ok(()),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                backup = error.file;
                sequence += 1;
                destination = dir.join(format!("steam-appconfig-{stamp}-{sequence}.json"));
            }
            Err(error) => return Err(error.error.into()),
        }
    }
}

pub fn tile_setting(db: &Db) -> Result<bool> {
    Ok(read_meta(&db.conn, SETTING)?.as_deref() == Some("on"))
}

pub fn set_tile_setting(db: &Db, on: bool) -> Result<()> {
    write_meta(&db.conn, SETTING, if on { "on" } else { "off" })
}
