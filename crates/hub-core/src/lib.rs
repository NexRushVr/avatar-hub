//! avatar-hub core: database, game-log parsing, sessions, snapshots, imports.
//! Own data only: other players' avatar information is never recorded (see LogParser).

pub mod apisync;
pub mod archive;
pub mod audio;
pub mod avatar_flags;
pub mod db;
pub mod diff;
pub mod family;
pub mod favourites;
pub mod folders;
pub mod gaps;
pub mod gem;
pub mod hints;
pub mod hotkey;
pub mod ingest;
pub mod levels;
pub mod logparse;
pub mod looks;
pub mod names;
pub mod notes;
pub mod osc;
pub mod oscquery;
pub mod paths;
pub mod photos;
pub mod placement;
pub mod queries;
pub mod secret;
pub mod sessions;
pub mod snapshots;
pub mod stats;
pub mod steamvr;
pub mod store;
pub mod switcher;
pub mod time;
pub mod transcribe;
pub mod vrcapi;
pub mod vrcx;

pub const USER_AGENT: &str = concat!(
    "avatar-hub/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/NexRushVr/avatar-hub)"
);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("photo is only in OneDrive (not on this PC)")]
    CloudOnly,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

const MAX_JSON: usize = 16 * 1024 * 1024;

fn check_json_size(bytes: &[u8]) -> std::io::Result<()> {
    if bytes.len() > MAX_JSON {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "JSON exceeds 16 MB",
        ));
    }
    Ok(())
}

/// Check the actual bytes, including decompressed or chunked responses.
pub fn read_json_bytes(reader: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader.take(MAX_JSON as u64 + 1).read_to_end(&mut bytes)?;
    check_json_size(&bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #[test]
    fn builds() {}
}
