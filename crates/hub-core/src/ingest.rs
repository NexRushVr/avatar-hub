use std::fs::File;
use std::io::{BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::FixedOffset;

use crate::archive;
use crate::db::Db;
use crate::logparse::{event_ts, LogEvent, LogLine, LogParser};
use crate::names::NameMatch;
use crate::sessions::{IdLookup, SessionBuilder};
use crate::store::{replace_session_rows, upsert_log_file};
use crate::time::{parse_log_ts, parse_log_ts_local};
use crate::{Error, Result};

pub struct LogTail {
    path: PathBuf,
    offset: u64,
    carry: LogLine,
    parser: LogParser,
    fixed_offset: Option<FixedOffset>,
    builder: SessionBuilder,
    first_ts: Option<i64>,
    last_ts: Option<i64>,
    last_event_ts: Option<i64>,
    archived: Option<PathBuf>,
    closed: bool,
    sessions_changed: bool,
    unreported: PollResult,
}

#[derive(Default)]
pub struct PollResult {
    pub new_events: usize,
    pub saw_quit: bool,
    pub saved_avatar_ids: Vec<String>,
}

impl LogTail {
    pub fn new(path: PathBuf, offset: FixedOffset) -> Self {
        Self::with_offset(path, Some(offset))
    }

    pub fn new_local(path: PathBuf) -> Self {
        Self::with_offset(path, None)
    }

    pub fn last_event_ts(&self) -> Option<i64> {
        self.last_event_ts
    }

    pub fn archive(&mut self, db: &Db, archive_dir: &Path) -> Result<()> {
        if !archive::enabled(db)? {
            return Ok(());
        }
        self.archived = Some(archive::archive_log(&self.path, archive_dir)?);
        self.persist(db)?;
        Ok(())
    }

    fn with_offset(path: PathBuf, fixed_offset: Option<FixedOffset>) -> Self {
        Self {
            path,
            offset: 0,
            carry: LogLine::default(),
            parser: fixed_offset.map_or_else(LogParser::new_local, LogParser::new),
            fixed_offset,
            builder: SessionBuilder::new(),
            first_ts: None,
            last_ts: None,
            last_event_ts: None,
            archived: None,
            closed: false,
            sessions_changed: false,
            unreported: PollResult::default(),
        }
    }

    pub fn poll(&mut self, db: &Db, ids: &mut dyn IdLookup) -> Result<PollResult> {
        self.poll_file(db, ids).map(|(_, result)| result)
    }

    pub fn close(&mut self, db: &Db, ids: &mut dyn IdLookup) -> Result<()> {
        if !self.closed {
            if let Some(last_ts) = self.last_ts {
                self.builder.finish(last_ts, ids);
            }
            self.closed = true;
            self.sessions_changed = true;
        }
        self.persist(db)?;
        Ok(())
    }

    fn poll_file(&mut self, db: &Db, ids: &mut dyn IdLookup) -> Result<(i64, PollResult)> {
        if self.offset == 0 {
            // The live tail can be the first log seen on a fresh installation.
            archive::enabled(db)?;
        }
        let mut source = File::open(&self.path)?;
        source.seek(SeekFrom::Start(self.offset))?;
        let mut source = BufReader::new(source);
        loop {
            let len = self.carry.bytes.len();
            let oversized = self.carry.oversized;
            match self.carry.read(&mut source) {
                Ok(bytes) => self.offset += bytes,
                Err(error) => {
                    self.carry.bytes.truncate(len);
                    self.carry.oversized = oversized;
                    return Err(error.into());
                }
            }
            let mut line = std::mem::take(&mut self.carry);
            if !line.complete {
                self.carry = line;
                break;
            }
            if !line.oversized {
                self.feed_line(&String::from_utf8_lossy(&line.bytes), ids);
            }
            line.bytes.clear();
            self.carry.bytes = line.bytes;
        }

        // Preserve parsed state and result events across a failed database write.
        let log_file_id = self.persist(db)?;
        Ok((log_file_id, std::mem::take(&mut self.unreported)))
    }

    fn feed_line(&mut self, line: &str, ids: &mut dyn IdLookup) {
        let event = self.parser.parse(line);
        let ts = event.as_ref().map(event_ts).or_else(|| {
            let stamp = line.get(..19)?;
            if !matches!(
                line.as_bytes().get(19),
                None | Some(b' ' | b'\t' | b'\r' | b'\n')
            ) {
                return None;
            }
            match self.fixed_offset {
                Some(offset) => parse_log_ts(stamp, offset),
                None => parse_log_ts_local(stamp),
            }
        });
        if let Some(ts) = ts {
            self.first_ts.get_or_insert(ts);
            self.last_ts = Some(ts);
            if event.is_none() && self.builder.advance_time(ts, ids) {
                self.sessions_changed = true;
            }
        }
        if let Some(event) = event {
            if let LogEvent::OscQueryPort { port, .. } = event {
                ids.set_oscquery_port(port);
            }
            self.last_event_ts = Some(event_ts(&event));
            self.builder.feed(&event, ids);
            self.sessions_changed = true;
            self.unreported.new_events += 1;
            match event {
                LogEvent::Quit { .. } => {
                    self.closed = true;
                    self.unreported.saw_quit = true;
                }
                LogEvent::SaveAvatarData { avatar_id, .. } => {
                    self.unreported.saved_avatar_ids.push(avatar_id);
                }
                _ => (),
            }
        }
    }

    fn persist(&mut self, db: &Db) -> Result<i64> {
        let file_name = self
            .path
            .file_name()
            .ok_or_else(|| Error::Other("log path has no file name".into()))?
            .to_string_lossy();
        let tx = db.conn.unchecked_transaction()?;
        let id = upsert_log_file(
            db,
            &file_name,
            self.first_ts,
            self.last_ts,
            self.offset,
            self.archived.as_deref(),
            self.closed,
        )?;
        if self.sessions_changed {
            replace_session_rows(&tx, id, &self.builder.sessions())?;
        }
        for (key, count) in [
            ("live_agreements", self.builder.live_agreements),
            ("live_disagreements", self.builder.live_disagreements),
        ] {
            if count > 0 {
                tx.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, CAST(?2 AS TEXT))
                     ON CONFLICT(key) DO UPDATE SET value = CAST(CAST(value AS INTEGER) + ?2 AS TEXT)",
                    rusqlite::params![key, count],
                )?;
            }
        }
        tx.commit()?;
        self.builder.live_agreements = 0;
        self.builder.live_disagreements = 0;
        self.sessions_changed = false;
        Ok(id)
    }
}

struct CatchUpIds<'a>(&'a dyn IdLookup);

impl IdLookup for CatchUpIds<'_> {
    fn live_id(&mut self, _switch_ts: i64) -> Option<String> {
        None
    }

    fn by_name(&self, name_raw: &str) -> NameMatch {
        self.0.by_name(name_raw)
    }
}

pub fn ingest_file_once(
    db: &Db,
    path: &Path,
    archive_dir: &Path,
    ids: &mut dyn IdLookup,
    still_active: bool,
) -> Result<i64> {
    let mut tail = LogTail::with_offset(path.to_path_buf(), None);
    if archive::enabled(db)? {
        tail.archived = Some(archive::archive_log(path, archive_dir)?);
    }
    let mut ids = CatchUpIds(ids);
    let (id, _) = tail.poll_file(db, &mut ids)?;
    if !still_active {
        tail.close(db, &mut ids)?;
    }
    Ok(id)
}
