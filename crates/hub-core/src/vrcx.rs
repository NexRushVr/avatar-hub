use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{self, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, NaiveDateTime};
use rusqlite::{params, Connection, ErrorCode, OpenFlags};

use crate::db::Db;
use crate::{Error, Result};

const COPY_NAME: &str = "VRCX.sqlite3";
const SIDECARS: [&str; 2] = ["-wal", "-shm"];
static COPY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn vrcx_table_prefix(user_id: &str) -> String {
    user_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

pub struct ImportSummary {
    pub avatars: usize,
    pub total_ms: i64,
    pub import_ms: i64,
}

struct HistoryRow {
    id: String,
    created_at: Option<String>,
    time_ms: i64,
    name: Option<String>,
    author_id: Option<String>,
    release_status: Option<String>,
    thumbnail_url: Option<String>,
}

pub fn import_vrcx(db: &Db, vrcx_db: &Path, user_id: &str, now_ms: i64) -> Result<ImportSummary> {
    let table = format!("{}_avatar_history", vrcx_table_prefix(user_id));
    let history = match open_and_read(vrcx_db, &table) {
        Err(Error::Db(rusqlite::Error::SqliteFailure(error, _)))
            if matches!(
                error.code,
                ErrorCode::DatabaseBusy
                    | ErrorCode::DatabaseLocked
                    | ErrorCode::CannotOpen
                    | ErrorCode::ReadOnly
                    | ErrorCode::SystemIoFailure
            ) =>
        {
            let copy = TempCopy::new(vrcx_db)?;
            open_and_read(&copy.0.join(COPY_NAME), &table)?
        }
        result => result?,
    };

    let tx = db.conn.unchecked_transaction()?;
    tx.execute("DELETE FROM vrcx_total", [])?;
    let mut total_ms = 0i64;
    {
        let mut insert_total = tx.prepare_cached(
            "INSERT INTO vrcx_total (avatar_id, total_ms, last_switched_ms) VALUES (?1, ?2, ?3)",
        )?;
        let mut upsert_avatar = tx.prepare_cached(
            "INSERT INTO avatar (id, name, owned, release_status, thumbnail_url, sources)
             VALUES (?1, ?2, coalesce(?3, 0), ?4, ?5, 'vrcx')
             ON CONFLICT(id) DO UPDATE SET
                 name = coalesce(excluded.name, avatar.name),
                 owned = coalesce(?3, avatar.owned),
                 release_status = coalesce(excluded.release_status, avatar.release_status),
                 thumbnail_url = coalesce(excluded.thumbnail_url, avatar.thumbnail_url),
                 sources = CASE WHEN avatar.sources = '' THEN 'vrcx'
                                WHEN instr(',' || avatar.sources || ',', ',vrcx,') > 0 THEN avatar.sources
                                ELSE avatar.sources || ',vrcx' END",
        )?;
        for row in &history {
            insert_total.execute(params![
                row.id,
                row.time_ms,
                row.created_at.as_deref().and_then(parse_created_at)
            ])?;
            upsert_avatar.execute(params![
                row.id,
                row.name,
                row.author_id.as_deref().map(|id| id == user_id),
                row.release_status,
                row.thumbnail_url,
            ])?;
            total_ms = total_ms
                .checked_add(row.time_ms)
                .ok_or_else(|| Error::Other("VRCX wear total overflowed milliseconds".into()))?;
        }
    }
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('vrcx_import_ms', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [now_ms.to_string()],
    )?;
    tx.commit()?;
    Ok(ImportSummary {
        avatars: history.len(),
        total_ms,
        import_ms: now_ms,
    })
}

fn open_and_read(path: &Path, table: &str) -> Result<Vec<HistoryRow>> {
    let conn = Connection::open_with_flags(
        read_only_uri(path)?,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    let sql = format!(
        "SELECT h.avatar_id, h.created_at, h.time, c.name, c.author_id, c.release_status, c.thumbnail_image_url
         FROM \"{table}\" AS h LEFT JOIN cache_avatar AS c ON c.id = h.avatar_id"
    );
    let mut query = conn.prepare(&sql)?;
    let rows = query.query_map([], |row| {
        Ok(HistoryRow {
            id: row.get(0)?,
            created_at: row.get(1)?,
            time_ms: row.get(2)?,
            name: row.get(3)?,
            author_id: row.get(4)?,
            release_status: row.get(5)?,
            thumbnail_url: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn parse_created_at(raw: &str) -> Option<i64> {
    if let Ok(ts) = DateTime::parse_from_rfc3339(raw) {
        return Some(ts.timestamp_millis());
    }
    // Offset-free database timestamps use UTC.
    let naive = raw
        .parse::<NaiveDateTime>()
        .ok()
        .or_else(|| NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f").ok())?;
    Some(naive.and_utc().timestamp_millis())
}

fn read_only_uri(path: &Path) -> Result<String> {
    let absolute = path::absolute(path)?;
    let path = absolute
        .to_str()
        .ok_or_else(|| Error::Other("VRCX path is not valid Unicode".into()))?;
    let mut uri = String::from("file:");
    if cfg!(windows) && path.starts_with("\\\\") {
        // Keep SQLite's URI authority empty for UNC paths.
        uri.push_str("//");
    }
    for byte in path.bytes() {
        match byte {
            b'\\' if cfg!(windows) => uri.push('/'),
            b'/' | b':' | b'-' | b'_' | b'.' | b'~' => uri.push(char::from(byte)),
            b if b.is_ascii_alphanumeric() => uri.push(char::from(b)),
            b => write!(uri, "%{b:02X}").expect("writing to a string cannot fail"),
        }
    }
    uri.push_str("?mode=ro");
    Ok(uri)
}

struct TempCopy(PathBuf);

impl TempCopy {
    fn new(source: &Path) -> Result<Self> {
        let dir = std::env::temp_dir();
        let copy = loop {
            let sequence = COPY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("avatar-hub-vrcx-{}-{sequence}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => break Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.into()),
            }
        };
        let destination = copy.0.join(COPY_NAME);
        copy_file(File::open(source)?, &destination)?;
        for suffix in SIDECARS {
            match File::open(with_suffix(source, suffix)) {
                Ok(file) => copy_file(file, &with_suffix(&destination, suffix))?,
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(copy)
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let destination = self.0.join(COPY_NAME);
        for suffix in SIDECARS {
            let _ = fs::remove_file(with_suffix(&destination, suffix));
        }
        let _ = fs::remove_file(destination);
        let _ = fs::remove_dir(&self.0);
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

fn copy_file(mut source: File, destination: &Path) -> io::Result<()> {
    io::copy(&mut source, &mut File::create_new(destination)?)?;
    Ok(())
}
