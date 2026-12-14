use std::fs::{self, File};
use std::io::{BufReader, BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::write::GzEncoder;
use flate2::Compression;

use crate::db::{read_meta, write_meta, Db};
use crate::logparse::{AvatarFilter, LogLine, LogParser};
use crate::{Error, Result};

const KEEP_LOGS: &str = "keep_vrchat_logs";

/// Decide once, before inserting the first log row. A concurrent Settings
/// change wins even if the logger is opening the same library.
pub fn enabled(db: &Db) -> Result<bool> {
    if let Some(value) = read_meta(&db.conn, KEEP_LOGS)? {
        return Ok(value == "1");
    }
    db.conn.execute(
        "INSERT OR IGNORE INTO meta (key, value)
         VALUES (?1, CASE WHEN EXISTS(SELECT 1 FROM log_file) THEN '1' ELSE '0' END)",
        [KEEP_LOGS],
    )?;
    Ok(read_meta(&db.conn, KEEP_LOGS)?.as_deref() == Some("1"))
}

pub fn set_enabled(db: &Db, on: bool) -> Result<()> {
    write_meta(&db.conn, KEEP_LOGS, if on { "1" } else { "0" })
}

static ARCHIVE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub fn archive_log(src: &Path, archive_dir: &Path) -> Result<PathBuf> {
    let mut name = src
        .file_name()
        .ok_or_else(|| Error::Other("log path has no file name".into()))?
        .to_os_string();
    name.push(".gz");
    let destination = archive_dir.join(name);

    let mut source = BufReader::new(File::open(src)?);
    fs::create_dir_all(archive_dir)?;
    let (staging, file) = loop {
        let sequence = ARCHIVE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = archive_dir.join(format!(
            ".hub-archive-{}-{sequence}.tmp",
            std::process::id()
        ));
        match File::create_new(&path) {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };

    let publish = (|| -> Result<()> {
        let mut gzip = GzEncoder::new(BufWriter::new(file), Compression::default());
        let mut parser = LogParser::new_local();
        let mut filter = AvatarFilter::default();
        let mut raw = LogLine::default();
        while raw.read(&mut source)? != 0 {
            if raw.oversized {
                filter.skip_message();
                continue;
            }
            let line = String::from_utf8_lossy(&raw.bytes);
            parser.parse(&line);
            if filter.keep(&line, parser.own_name()) {
                gzip.write_all(&raw.bytes)?;
            }
        }
        gzip.finish()?.flush()?;
        fs::rename(&staging, &destination)?;
        Ok(())
    })();
    if publish.is_err() {
        let _ = fs::remove_file(&staging);
    }
    publish?;
    Ok(destination)
}
