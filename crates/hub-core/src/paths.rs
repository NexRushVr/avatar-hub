use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader, ErrorKind};
use std::path::{Path, PathBuf};

use crate::logparse::{LogEvent, LogLine, LogParser};
use crate::{Error, Result};

#[derive(Debug)]
pub struct VrchatPaths {
    pub root: PathBuf,
    pub user_id: String,
    pub osc_avatars_dir: PathBuf,
    pub lad_dir: PathBuf,
}

impl VrchatPaths {
    pub fn discover(root: &Path) -> Result<Self> {
        Self::discover_with_hint(root, None)
    }

    pub fn discover_with_hint(root: &Path, hint: Option<&str>) -> Result<Self> {
        match fs::metadata(root) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(missing_root(root)),
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(missing_root(root)),
            Err(err) => return Err(err.into()),
        }

        let osc = root.join("OSC");
        let entries = match fs::read_dir(&osc) {
            Ok(entries) => Some(entries),
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                None
            }
            Err(err) => return Err(err.into()),
        };
        let mut users = Vec::new();
        for entry in entries.into_iter().flatten() {
            let entry = entry?;
            if let Ok(name) = entry.file_name().into_string() {
                if name.starts_with("usr_") && entry.file_type()?.is_dir() {
                    users.push(name);
                }
            }
        }
        let user_id = match users.as_slice() {
            [] => latest_log_login(root)?
                .or_else(|| hint.map(str::to_owned))
                .ok_or_else(|| {
                    io::Error::new(
                        ErrorKind::NotFound,
                        format!("no VRChat login found yet in {}", root.display()),
                    )
                })?,
            [user] => user.clone(),
            _ => {
                let active = output_logs(root)?
                    .last()
                    .map(|path| latest_login(path))
                    .transpose()?
                    .flatten();
                active.filter(|id| users.contains(id)).ok_or_else(|| {
                    Error::Other(format!(
                        r"multiple OSC\usr_* folders in {} and no matching login in the newest log",
                        root.display()
                    ))
                })?
            }
        };
        Ok(Self {
            root: root.to_path_buf(),
            osc_avatars_dir: osc.join(&user_id).join("Avatars"),
            lad_dir: root.join("LocalAvatarData").join(&user_id),
            user_id,
        })
    }
}

fn missing_root(root: &Path) -> Error {
    io::Error::new(
        ErrorKind::NotFound,
        format!("VRChat folder not found at {}", root.display()),
    )
    .into()
}

/// VRChat's timestamped log names sort in creation order.
pub fn output_logs(root: &Path) -> Result<Vec<PathBuf>> {
    let mut logs = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("output_log_") && name.ends_with(".txt"))
            && entry.file_type()?.is_file()
        {
            logs.push(entry.path());
        }
    }
    logs.sort_unstable();
    Ok(logs)
}

fn latest_log_login(root: &Path) -> Result<Option<String>> {
    for path in output_logs(root)?.iter().rev() {
        if let Some(user_id) = latest_login(path)? {
            return Ok(Some(user_id));
        }
    }
    Ok(None)
}

fn latest_login(path: &Path) -> Result<Option<String>> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut parser = LogParser::new_local();
    let mut line = LogLine::default();
    let mut latest = None;
    while line.read(&mut reader)? != 0 && line.complete {
        if !line.oversized {
            if let Some(LogEvent::LoggedIn { user_id, .. }) =
                parser.parse(&String::from_utf8_lossy(&line.bytes))
            {
                latest = Some(user_id);
            }
        }
    }
    Ok(latest)
}

pub fn default_vrchat_root() -> PathBuf {
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("AppData/LocalLow/VRChat/VRChat")
}

pub fn default_data_dir() -> PathBuf {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("avatar-hub")
}

/// Keep the default name for the default data directory and scope custom names by path.
pub fn data_dir_instance_name(data: &Path, base: &str) -> String {
    use std::hash::{Hash, Hasher};

    let data = std::path::absolute(data).unwrap_or_else(|_| data.to_path_buf());
    let default = std::path::absolute(default_data_dir()).unwrap_or_default();
    let key = data.to_string_lossy().to_lowercase();
    if key == default.to_string_lossy().to_lowercase() {
        return base.to_owned();
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    format!("{base}-{:016x}", hasher.finish())
}

pub fn quick_window_title(data: &Path) -> String {
    format!("{}-quick", data_dir_instance_name(data, "avatar-hub"))
}

#[cfg(windows)]
pub fn vrchat_running() -> io::Result<bool> {
    process_running("VRChat.exe")
}

#[cfg(windows)]
pub fn process_running(exe: &str) -> io::Result<bool> {
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // Both enumeration calls receive an initialized structure and a live snapshot handle.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let snapshot = OwnedHandle::from_raw_handle(snapshot);
        let mut found = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            let name = entry
                .szExeFile
                .split(|&ch| ch == 0)
                .next()
                .unwrap_or_default();
            if String::from_utf16_lossy(name).eq_ignore_ascii_case(exe) {
                return Ok(true);
            }
            found = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
        let error = GetLastError();
        if error == ERROR_NO_MORE_FILES {
            Ok(false)
        } else {
            Err(io::Error::from_raw_os_error(error as i32))
        }
    }
}
