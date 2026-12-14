use std::fs;
use std::io::{self, BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use flate2::{write::GzEncoder, Compression};
use rusqlite::{
    params, Connection, DatabaseName, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior,
};
use tempfile::NamedTempFile;

use crate::{Error, Result};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Db {
    pub conn: Connection,
}

pub(crate) fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT value FROM meta WHERE key = ?1")?
        .query_row([key], |row| row.get(0))
        .optional()?)
}

pub(crate) fn write_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn delete_meta(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key])?;
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        Self::initialize(Connection::open(path)?)
    }

    /// Open an existing database without changing journal mode or migrating it.
    pub fn open_read_only(path: &Path) -> Result<Db> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(Db { conn })
    }

    pub fn open_in_memory() -> Result<Db> {
        Self::initialize(Connection::open_in_memory()?)
    }

    fn initialize(conn: Connection) -> Result<Db> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let start = Instant::now();
        loop {
            match conn.pragma_update(None, "journal_mode", "WAL") {
                Ok(()) => break,
                // SQLite can skip the busy handler when changing the journal mode would
                // deadlock with another opener. Retry after it releases its read lock.
                Err(error)
                    if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                        && start.elapsed() < BUSY_TIMEOUT =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        }
        let mut db = Db { conn };
        if db.schema_version()? < 4 {
            let tx = db
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version < 1 {
                tx.execute_batch(include_str!("../migrations/0001_init.sql"))?;
            }
            if version < 2 {
                tx.execute_batch(include_str!("../migrations/0002_features.sql"))?;
            }
            if version < 3 {
                tx.execute_batch(include_str!("../migrations/0003_api.sql"))?;
            }
            if version < 4 {
                tx.execute_batch(include_str!("../migrations/0004_param_set.sql"))?;
            }
            tx.commit()?;
        }
        Ok(db)
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    /// Called by the logger at the next daily backup after the parameter migration.
    pub fn vacuum_after_param_migration(&self) -> Result<bool> {
        let pending: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM meta WHERE key = 'param_set_vacuum_pending')",
            [],
            |row| row.get(0),
        )?;
        if !pending {
            return Ok(false);
        }
        let (free, total): (i64, i64) = self.conn.query_row(
            "SELECT freelist_count, page_count FROM pragma_freelist_count, pragma_page_count",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let vacuumed = free > total / 4;
        if vacuumed {
            self.conn.execute_batch("VACUUM")?;
        }
        self.conn.execute(
            "DELETE FROM meta WHERE key = 'param_set_vacuum_pending'",
            [],
        )?;
        if vacuumed {
            // Apply the compacted page layout to the main file when readers allow it.
            self.conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        }
        Ok(vacuumed)
    }

    pub fn backup_daily(&self, dir: &Path, today: &str) -> Result<Option<PathBuf>> {
        if !NaiveDate::parse_from_str(today, "%Y-%m-%d")
            .is_ok_and(|date| date.format("%Y-%m-%d").to_string() == today)
        {
            return Err(Error::Other("backup date must be YYYY-MM-DD".into()));
        }
        fs::create_dir_all(dir)?;
        let path = dir.join(format!("hub-{today}.db.gz"));
        let published = if path.try_exists()? {
            false
        } else {
            let staging = NamedTempFile::new_in(dir)?.into_temp_path();
            self.conn.backup(DatabaseName::Main, &staging, None)?;
            let mut gzip = GzEncoder::new(NamedTempFile::new_in(dir)?, Compression::default());
            io::copy(&mut BufReader::new(fs::File::open(&staging)?), &mut gzip)?;
            let gzip = gzip.finish()?;
            gzip.as_file().sync_all()?;
            staging.close()?;
            // Rename only after the stream is complete, without overwriting a concurrent backup.
            match gzip.persist_noclobber(&path) {
                Ok(_) => true,
                Err(error) if error.error.kind() == ErrorKind::AlreadyExists => false,
                Err(error) => return Err(error.error.into()),
            }
        };

        let mut backups = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("hub-") && name.ends_with(".db.gz"))
                && entry.file_type()?.is_file()
            {
                backups.push(entry.path());
            }
        }
        backups.sort_unstable();
        for old in backups.iter().rev().skip(30) {
            match fs::remove_file(old) {
                Ok(()) => (),
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(published.then_some(path))
    }
}
