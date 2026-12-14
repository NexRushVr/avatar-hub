use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local, NaiveDate, Utc};
use hub_core::db::Db;
use hub_core::gaps::{beat, start_run};
use hub_core::ingest::{ingest_file_once, LogTail};
use hub_core::names::{AvatarNameIndex, NameMatch};
use hub_core::paths::{output_logs, VrchatPaths};
use hub_core::sessions::{IdLookup, LiveIds};
use hub_core::snapshots::{parse_osc_avatar_file, record_snapshot, store_params, SnapshotOutcome};
use hub_core::{Error, Result};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tracing::{info, warn};

use crate::tray::{self, Mode, State, TrayEvent};

const POLL: Duration = Duration::from_secs(2);
const IDLE_POLL: Duration = Duration::from_secs(15);
const LOG_IDLE: Duration = Duration::from_secs(300);
const DISCOVER: Duration = Duration::from_secs(30);
const MINUTE: Duration = Duration::from_secs(60);
const DEBOUNCE: Duration = Duration::from_secs(1);

fn poll_interval(running: bool, recent_growth: bool) -> Duration {
    if running || recent_growth {
        POLL
    } else {
        IDLE_POLL
    }
}

pub fn console_warnings() {
    let _ = tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .try_init();
}

pub fn missing_source(error: &Error) -> bool {
    matches!(error, Error::Io(err) if err.kind() == ErrorKind::NotFound)
}

pub fn discover(db: &Db, root: &Path) -> Result<VrchatPaths> {
    let hint: Option<String> = db.conn.query_row(
        "SELECT (SELECT value FROM meta WHERE key = 'vrchat_user_id')",
        [],
        |row| row.get(0),
    )?;
    let paths = VrchatPaths::discover_with_hint(root, hint.as_deref())?;
    db.conn.execute(
        "INSERT INTO meta (key, value) VALUES ('vrchat_user_id', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [&paths.user_id],
    )?;
    Ok(paths)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Source {
    Lad,
    Osc,
}

impl Source {
    const ALL: [Self; 2] = [Self::Lad, Self::Osc];

    fn dir(self, paths: &VrchatPaths) -> &Path {
        match self {
            Self::Lad => &paths.lad_dir,
            Self::Osc => &paths.osc_avatars_dir,
        }
    }

    fn avatar_id(self, path: &Path) -> Option<&str> {
        let name = path.file_name()?.to_str()?;
        let id = match self {
            Self::Lad => name,
            Self::Osc => name.strip_suffix(".json")?,
        };
        let suffix = id.strip_prefix("avtr_")?;
        (!suffix.is_empty()
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .then_some(id)
    }
}

fn source_files(source: Source, paths: &VrchatPaths) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in optional_dir(source.dir(paths))?.into_iter().flatten() {
        let entry = entry?;
        let path = entry.path();
        if source.avatar_id(&path).is_some() && entry.file_type()?.is_file() {
            files.push(path);
        }
    }
    Ok(files)
}

fn optional_dir(path: &Path) -> Result<Option<fs::ReadDir>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

pub fn evidence_ms(paths: &VrchatPaths) -> Vec<i64> {
    let mut evidence = Vec::new();
    for source in Source::ALL {
        match source_files(source, paths) {
            Ok(files) => evidence.extend(files.iter().filter_map(|path| match modified(path) {
                Ok(time) => Some(millis(time)),
                Err(error) => {
                    warn!(path = %path.display(), %error, "Cannot read file modification time");
                    None
                }
            })),
            Err(error) => warn!(dir = %source.dir(paths).display(), %error, "Cannot list files"),
        }
    }
    evidence
}

fn modified(path: &Path) -> io::Result<SystemTime> {
    fs::metadata(path)?.modified()
}

fn millis(time: SystemTime) -> i64 {
    DateTime::<Utc>::from(time).timestamp_millis()
}

fn name_index(db: &Db, paths: &VrchatPaths) -> Result<AvatarNameIndex> {
    let mut index = AvatarNameIndex::new();
    index.load_osc_dir(&paths.osc_avatars_dir)?;
    let mut query = db
        .conn
        .prepare("SELECT name, id FROM avatar WHERE name IS NOT NULL")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        index.add(&row.get::<_, String>(0)?, &row.get::<_, String>(1)?);
    }
    Ok(index)
}

struct Lookup<'a> {
    live: LiveIds<'a>,
    live_after: Option<i64>,
}

impl IdLookup for Lookup<'_> {
    fn live_id(&mut self, switch_ts: i64) -> Option<String> {
        self.live_after.filter(|&start| switch_ts >= start)?;
        self.live.live_id(switch_ts)
    }

    fn by_name(&self, name: &str) -> NameMatch {
        self.live.by_name(name)
    }

    fn set_oscquery_port(&mut self, port: u16) {
        self.live.set_oscquery_port(port);
    }
}

pub struct Summary {
    pub files: usize,
    pub sessions: i64,
    pub snapshots: i64,
}

pub struct CatchUp {
    pub summary: Summary,
    index: AvatarNameIndex,
    retries: Vec<(Source, PathBuf)>,
    newest: Option<PathBuf>,
}

fn saved_logs(db: &Db, archive: &Path, live: &[PathBuf]) -> Result<BTreeMap<String, PathBuf>> {
    let mut copies = BTreeMap::new();
    let mut directories = Vec::new();
    for entry in optional_dir(archive)?.into_iter().flatten() {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("pre-install-")
            && entry.file_type()?.is_dir()
        {
            directories.push(entry.path());
        }
    }
    directories.sort_unstable();
    let mut logged = db
        .conn
        .prepare("SELECT EXISTS (SELECT 1 FROM log_file WHERE file_name = ?1)")?;
    for dir in directories {
        for path in output_logs(&dir)? {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let exists: bool = logged.query_row([name], |row| row.get(0))?;
            if !exists && !live.iter().any(|file| file.file_name() == path.file_name()) {
                copies.insert(name.to_owned(), path);
            }
        }
    }
    Ok(copies)
}

pub fn catch_up(db: &Db, data: &Path, paths: &VrchatPaths, skip_newest: bool) -> Result<CatchUp> {
    let index = name_index(db, paths)?;
    let mut ids = Lookup {
        live: LiveIds {
            port: None,
            now_ms: Box::new(|| 0),
            index: &index,
        },
        live_after: None,
    };
    let archive = data.join("logs-archive");
    let mut live = output_logs(&paths.root)?;
    let saved = saved_logs(db, &archive, &live)?;
    let newest = if skip_newest { live.pop() } else { None };

    let mut logs: Vec<_> = live.into_iter().map(|path| (path, !skip_newest)).collect();
    logs.extend(saved.into_values().map(|path| (path, false)));
    logs.sort_unstable_by(|a, b| a.0.file_name().cmp(&b.0.file_name()));
    let mut files = 0;
    for (path, may_be_active) in logs {
        let active = may_be_active && recently_modified(&path, Duration::from_secs(600));
        match ingest_file_once(db, &path, &archive, &mut ids, active) {
            Ok(_) => files += 1,
            Err(Error::Io(error)) => warn!(path = %path.display(), %error, "Cannot ingest log"),
            Err(error) => return Err(error),
        }
    }
    drop(ids);

    let mut retries = Vec::new();
    for source in [Source::Osc, Source::Lad] {
        for path in source_files(source, paths)? {
            if !save_file(db, source, &path)? && source == Source::Lad {
                retries.push((source, path));
            }
        }
    }
    let (sessions, snapshots) = db.conn.query_row(
        "SELECT (SELECT count(*) FROM session), (SELECT count(*) FROM settings_snapshot)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(CatchUp {
        summary: Summary {
            files,
            sessions,
            snapshots,
        },
        index,
        retries,
        newest,
    })
}

fn recently_modified(path: &Path, age: Duration) -> bool {
    modified(path).is_ok_and(|time| time.elapsed().unwrap_or_default() < age)
}

fn save_file(db: &Db, source: Source, path: &Path) -> Result<bool> {
    let Some(avatar_id) = source.avatar_id(path) else {
        return Ok(true);
    };
    let read = || -> io::Result<_> {
        let file = File::open(path)?;
        let raw = hub_core::read_json_bytes(&file)?;
        Ok((raw, millis(file.metadata()?.modified()?)))
    };
    let (raw, timestamp) = match read() {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(true),
        Err(error) => {
            warn!(path = %path.display(), %error, "Cannot read avatar file");
            return Ok(false);
        }
    };
    match source {
        Source::Lad => {
            if record_snapshot(db, avatar_id, timestamp, &raw)? == SnapshotOutcome::Invalid {
                warn!(path = %path.display(), "Invalid saved settings");
                return Ok(false);
            }
        }
        Source::Osc => match parse_osc_avatar_file(&raw) {
            Ok(avatar) => store_params(db, &avatar, timestamp)?,
            Err(error) => {
                warn!(path = %path.display(), %error, "Invalid OSC avatar file");
                return Ok(false);
            }
        },
    }
    Ok(true)
}

pub enum Message {
    Files(notify::Result<Event>),
    Report,
    Quit,
}

trait Clock {
    fn local_now(&self) -> DateTime<Local>;
    fn instant(&self) -> Instant;
    fn wait(
        &self,
        messages: &Receiver<Message>,
        time: Duration,
    ) -> std::result::Result<Message, RecvTimeoutError>;
}

struct SystemClock;

impl Clock for SystemClock {
    fn local_now(&self) -> DateTime<Local> {
        Local::now()
    }
    fn instant(&self) -> Instant {
        Instant::now()
    }
    fn wait(
        &self,
        messages: &Receiver<Message>,
        time: Duration,
    ) -> std::result::Result<Message, RecvTimeoutError> {
        messages.recv_timeout(time)
    }
}

pub fn run(
    data: &Path,
    root: &Path,
    sender: Sender<Message>,
    messages: Receiver<Message>,
    send: impl Fn(TrayEvent),
) -> Result<()> {
    let db = Db::open(&data.join("hub.db"))?;
    let clock = SystemClock;
    let now = clock.instant();
    let started_ms = clock.local_now().timestamp_millis();
    let run_id = start_run(&db, started_ms)?;
    let fav_port = Arc::new(AtomicU16::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let favourites = crate::favourites::spawn(data.to_path_buf(), fav_port.clone(), stop.clone());
    let mut worker = Worker {
        db: &db,
        data,
        root,
        sender,
        send,
        clock,
        started_ms,
        run_id,
        next_poll: now,
        next_beat: now + MINUTE,
        next_discovery: now,
        backup_day: None,
        account: None,
        fav_port,
        last_event: None,
        state: None,
        hotkey: None,
    };
    let result = worker.run_loop(&messages);
    stop.store(true, Ordering::Relaxed);
    favourites.thread().unpark();
    if favourites.join().is_err() {
        warn!("Favourites worker panicked");
    }
    let final_beat = beat(&db, run_id, Local::now().timestamp_millis());
    result.and(final_beat)
}

struct Worker<'a, C, F> {
    db: &'a Db,
    data: &'a Path,
    root: &'a Path,
    sender: Sender<Message>,
    send: F,
    clock: C,
    started_ms: i64,
    run_id: i64,
    next_poll: Instant,
    next_beat: Instant,
    next_discovery: Instant,
    backup_day: Option<NaiveDate>,
    account: Option<Account>,
    fav_port: Arc<AtomicU16>,
    last_event: Option<i64>,
    state: Option<State>,
    hotkey: Option<String>,
}

impl<C: Clock, F: Fn(TrayEvent)> Worker<'_, C, F> {
    fn run_loop(&mut self, messages: &Receiver<Message>) -> Result<()> {
        loop {
            let now = self.clock.instant();
            let result = if now >= self.next_poll {
                self.next_poll = now + POLL;
                self.poll(now)
            } else {
                Ok(())
            };
            if let Err(error) = result {
                self.error(error);
            }

            if let Some(account) = &mut self.account {
                if let Err(error) = account.update_files(self.db, now) {
                    self.error(error);
                }
            }

            let deadline = self.account.as_ref().map_or(self.next_poll, |account| {
                account
                    .pending
                    .values()
                    .copied()
                    .min()
                    .map_or(self.next_poll, |time| time.min(self.next_poll))
            });
            match self.clock.wait(
                messages,
                deadline.saturating_duration_since(self.clock.instant()),
            ) {
                Ok(Message::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    self.fav_port.store(0, Ordering::Relaxed);
                    if let Some(active) = self
                        .account
                        .as_mut()
                        .and_then(|account| account.active.as_mut())
                    {
                        active.archive(self.db, &self.data.join("logs-archive"), now)?;
                    }
                    return Ok(());
                }
                Ok(Message::Report) => {
                    if let Err(error) = self.report() {
                        self.error(error);
                    }
                }
                Ok(Message::Files(Ok(event))) => {
                    if let Some(account) = &mut self.account {
                        let now = self.clock.instant();
                        if account.changed(event, now) {
                            self.next_poll = self.next_poll.min(now + POLL);
                        }
                    }
                }
                Ok(Message::Files(Err(error))) => self.error(error),
                Err(RecvTimeoutError::Timeout) => (),
            }
        }
    }

    fn poll(&mut self, now: Instant) -> Result<()> {
        let setting = hub_core::hotkey::setting(self.db)?;
        if self.hotkey.as_ref() != Some(&setting) {
            (self.send)(TrayEvent::HotkeySetting(setting.clone()));
            self.hotkey = Some(setting);
        }
        let local = self.clock.local_now();
        let today = local.date_naive();
        let wall_ms = local.timestamp_millis();
        if now >= self.next_beat {
            self.next_beat = now + MINUTE;
            beat(self.db, self.run_id, wall_ms)?;
        }
        if self.backup_day != Some(today) {
            if self.db.vacuum_after_param_migration()? {
                info!("Reclaimed database pages after compacting parameter definitions");
            }
            if let Some(path) = self
                .db
                .backup_daily(&self.data.join("backups"), &today.to_string())?
            {
                info!(path = %path.display(), "Database backup written");
            }
            self.backup_day = Some(today);
        }

        if self
            .account
            .as_ref()
            .is_some_and(|a| !a.paths.root.is_dir())
        {
            self.fav_port.store(0, Ordering::Relaxed);
            if let Some(account) = &mut self.account {
                if let Some(active) = &mut account.active {
                    let mut ids = active.lookup(&account.index, wall_ms, None);
                    active.finish(self.db, &self.data.join("logs-archive"), now, &mut ids)?;
                }
            }
            self.account = None;
            self.next_discovery = now;
        }
        if self.account.is_none() && now >= self.next_discovery {
            self.next_discovery = now + DISCOVER;
            match discover(self.db, self.root) {
                Ok(paths) => {
                    let caught_up = catch_up(self.db, self.data, &paths, true)?;
                    info!(
                        files = caught_up.summary.files,
                        sessions = caught_up.summary.sessions,
                        snapshots = caught_up.summary.snapshots,
                        "Catch-up complete"
                    );
                    self.account = Some(Account::new(
                        paths,
                        caught_up,
                        self.sender.clone(),
                        now,
                        self.fav_port.clone(),
                    )?);
                }
                Err(error) if missing_source(&error) => {
                    info!("Waiting for VRChat. Turn on OSC and wear an avatar.")
                }
                Err(error) => return Err(error),
            }
        }
        let mode = if let Some(account) = &mut self.account {
            let (mode, interval) = account.poll(
                self.db,
                &self.data.join("logs-archive"),
                now,
                wall_ms,
                self.started_ms,
                &self.clock,
            )?;
            self.next_poll = now + interval;
            if let Some(timestamp) = account
                .active
                .as_ref()
                .and_then(|active| active.tail.last_event_ts())
            {
                self.last_event = self.last_event.max(Some(timestamp));
            }
            mode
        } else {
            let interval = poll_interval(tray::vrchat_running()?, false);
            self.next_poll = (now + interval).min(self.next_discovery);
            Mode::Waiting
        };
        self.publish(mode);
        Ok(())
    }

    fn report(&self) -> Result<()> {
        let now = self.clock.local_now();
        let path = self.data.join("report-today.txt");
        let mut output = io::BufWriter::new(File::create(&path)?);
        crate::write_report(
            self.db,
            now.date_naive(),
            now.timestamp_millis(),
            self.account.as_ref().map(|a| &a.paths),
            &mut output,
        )?;
        io::Write::flush(&mut output)?;
        (self.send)(TrayEvent::OpenReport(path));
        Ok(())
    }

    fn publish(&mut self, mode: Mode) {
        let state = State {
            mode,
            last_event: self.last_event,
        };
        if self.state.as_ref() != Some(&state) {
            (self.send)(TrayEvent::Status(state.clone()));
            self.state = Some(state);
        }
    }

    fn error(&mut self, error: impl std::fmt::Display) {
        warn!(%error, "Logger error");
        self.publish(Mode::Error(error.to_string()));
    }
}

struct Account {
    paths: VrchatPaths,
    index: AvatarNameIndex,
    watcher: RecommendedWatcher,
    watched: [bool; 2],
    pending: HashMap<(Source, PathBuf), Instant>,
    active: Option<ActiveLog>,
    fav_port: Arc<AtomicU16>,
    last_log: Option<PathBuf>,
    process_running: bool,
    reported_missing_osc: bool,
}

impl Account {
    fn new(
        paths: VrchatPaths,
        caught_up: CatchUp,
        sender: Sender<Message>,
        now: Instant,
        fav_port: Arc<AtomicU16>,
    ) -> Result<Self> {
        let mut watcher = notify::recommended_watcher(move |event| {
            let _ = sender.send(Message::Files(event));
        })
        .map_err(|error| Error::Other(error.to_string()))?;
        watcher
            .watch(&paths.root, RecursiveMode::NonRecursive)
            .map_err(|error| Error::Other(error.to_string()))?;
        Ok(Self {
            paths,
            index: caught_up.index,
            watcher,
            watched: [false; 2],
            pending: caught_up
                .retries
                .into_iter()
                .map(|file| (file, now + POLL))
                .collect(),
            active: caught_up.newest.clone().map(ActiveLog::new),
            fav_port,
            last_log: caught_up.newest,
            process_running: false,
            reported_missing_osc: false,
        })
    }

    fn watch_dirs(&mut self, now: Instant) -> Result<()> {
        for (i, source) in Source::ALL.into_iter().enumerate() {
            let dir = source.dir(&self.paths);
            match (self.watched[i], dir.is_dir()) {
                (false, true) => {
                    self.watcher
                        .watch(dir, RecursiveMode::NonRecursive)
                        .map_err(|error| Error::Other(error.to_string()))?;
                    self.watched[i] = true;
                    for path in source_files(source, &self.paths)? {
                        self.pending.entry((source, path)).or_insert(now + DEBOUNCE);
                    }
                }
                (true, false) => {
                    let _ = self.watcher.unwatch(dir);
                    self.watched[i] = false;
                }
                _ => (),
            }
        }
        Ok(())
    }

    fn poll(
        &mut self,
        db: &Db,
        archive: &Path,
        now: Instant,
        wall_ms: i64,
        started_ms: i64,
        clock: &impl Clock,
    ) -> Result<(Mode, Duration)> {
        let osc_available = self.paths.root.join("OSC").is_dir();
        if !osc_available && !self.reported_missing_osc {
            info!("OSC folder missing: wear log continues without parameter snapshots");
            self.reported_missing_osc = true;
        }
        let mut logs = output_logs(&self.paths.root)?;
        let newest = logs.pop();
        if self
            .active
            .as_ref()
            .is_some_and(|active| Some(&active.path) != newest.as_ref())
        {
            self.fav_port.store(0, Ordering::Relaxed);
            if let Some(active) = &mut self.active {
                let final_poll = active.poll(db, &self.index, wall_ms, None);
                match final_poll {
                    Ok(result) => queue_saves(
                        &mut self.pending,
                        &self.paths.lad_dir,
                        result.saved_avatar_ids,
                        clock.instant(),
                    ),
                    Err(error) if missing_source(&error) => (),
                    Err(error) => return Err(error),
                }
                let mut ids = active.lookup(&self.index, wall_ms, None);
                active.finish(db, archive, now, &mut ids)?;
            }
            self.active = None;
        }
        let new_log = newest.filter(|path| self.last_log.as_ref().is_none_or(|last| path > last));
        let new_log_appeared = new_log.is_some();
        if let Some(path) = new_log {
            // A restart can leave more than one new log between polls.
            for older in logs {
                if self.last_log.as_ref().is_none_or(|last| &older > last) {
                    let mut old = ActiveLog::new(older.clone());
                    old.poll(db, &self.index, wall_ms, None)?;
                    let mut ids = old.lookup(&self.index, wall_ms, None);
                    old.finish(db, archive, now, &mut ids)?;
                    self.last_log = Some(older);
                }
            }
            self.last_log = Some(path.clone());
            self.active = Some(ActiveLog::new(path));
        }
        let running = tray::vrchat_running()?;
        if !running {
            self.fav_port.store(0, Ordering::Relaxed);
        }
        let stopped = self.process_running && !running;
        self.process_running = running;
        let mut recent = false;
        if let Some(active) = &mut self.active {
            recent = active.recent_growth(now, new_log_appeared)?;
            let live_after = (running && osc_available).then_some(started_ms);
            let result = active.poll(db, &self.index, wall_ms, live_after)?;
            let port = if running && !result.saw_quit && !active.closed && !active.finishing {
                active.port.unwrap_or(0)
            } else {
                0
            };
            self.fav_port.store(port, Ordering::Relaxed);
            queue_saves(
                &mut self.pending,
                &self.paths.lad_dir,
                result.saved_avatar_ids,
                clock.instant(),
            );
            if active.finishing
                || (!active.closed && (result.saw_quit || stopped || (!running && !recent)))
            {
                let mut ids = active.lookup(&self.index, wall_ms, live_after);
                active.finish(db, archive, now, &mut ids)?;
            } else if !active.closed
                && active
                    .archived_at
                    .is_none_or(|last| now.duration_since(last) >= MINUTE)
            {
                active.archive(db, archive, now)?;
            }
        }
        self.watch_dirs(now)?;
        let interval = poll_interval(running, recent);
        let mode = if interval == POLL {
            Mode::Logging
        } else {
            Mode::Waiting
        };
        Ok((mode, interval))
    }

    fn changed(&mut self, event: Event, now: Instant) -> bool {
        if matches!(event.kind, EventKind::Access(_)) {
            return false;
        }
        let mut log_changed = false;
        for path in event.paths {
            log_changed |= path.parent() == Some(self.paths.root.as_path())
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("output_log_") && name.ends_with(".txt"));
            for source in Source::ALL {
                if path.parent() == Some(source.dir(&self.paths))
                    && source.avatar_id(&path).is_some()
                {
                    self.pending.insert((source, path.clone()), now + DEBOUNCE);
                }
            }
        }
        log_changed
    }

    fn update_files(&mut self, db: &Db, now: Instant) -> Result<()> {
        let ready: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, time)| **time <= now)
            .map(|(file, _)| file.clone())
            .collect();
        let mut refresh_index = false;
        for (source, path) in ready {
            match save_file(db, source, &path) {
                Ok(saved) if saved || source == Source::Osc => {
                    refresh_index |= source == Source::Osc;
                    self.pending.remove(&(source, path));
                }
                result => {
                    self.pending.insert((source, path), now + POLL);
                    result?;
                }
            }
        }
        if refresh_index {
            self.index = name_index(db, &self.paths)?;
        }
        Ok(())
    }
}

fn queue_saves(
    pending: &mut HashMap<(Source, PathBuf), Instant>,
    lad_dir: &Path,
    avatar_ids: Vec<String>,
    now: Instant,
) {
    for avatar_id in avatar_ids {
        pending.insert((Source::Lad, lad_dir.join(avatar_id)), now + DEBOUNCE);
    }
}

struct ActiveLog {
    path: PathBuf,
    tail: LogTail,
    port: Option<u16>,
    archived_at: Option<Instant>,
    closed: bool,
    finishing: bool,
    length: Option<u64>,
    growth_at: Option<Instant>,
}

impl ActiveLog {
    fn new(path: PathBuf) -> Self {
        Self {
            tail: LogTail::new_local(path.clone()),
            path,
            port: None,
            archived_at: None,
            closed: false,
            finishing: false,
            length: None,
            growth_at: None,
        }
    }

    fn recent_growth(&mut self, now: Instant, new_log: bool) -> io::Result<bool> {
        let metadata = fs::metadata(&self.path)?;
        let length = metadata.len();
        match self.length.replace(length) {
            Some(previous) if length > previous => self.growth_at = Some(now),
            None if new_log => self.growth_at = Some(now),
            None => {
                let age = metadata.modified()?.elapsed().unwrap_or_default();
                self.growth_at = now.checked_sub(age.min(LOG_IDLE));
            }
            _ => (),
        }
        Ok(self
            .growth_at
            .is_some_and(|growth| now.duration_since(growth) < LOG_IDLE))
    }

    fn poll(
        &mut self,
        db: &Db,
        index: &AvatarNameIndex,
        wall_ms: i64,
        live_after: Option<i64>,
    ) -> Result<hub_core::ingest::PollResult> {
        let mut ids = self.lookup(index, wall_ms, live_after);
        let result = self.tail.poll(db, &mut ids);
        self.port = ids.live.port;
        result
    }

    fn lookup<'a>(
        &self,
        index: &'a AvatarNameIndex,
        wall_ms: i64,
        live_after: Option<i64>,
    ) -> Lookup<'a> {
        Lookup {
            live: LiveIds {
                port: self.port,
                now_ms: Box::new(move || wall_ms),
                index,
            },
            live_after,
        }
    }

    fn archive(&mut self, db: &Db, dir: &Path, now: Instant) -> Result<()> {
        match self.tail.archive(db, dir) {
            Ok(()) => self.archived_at = Some(now),
            Err(error) if missing_source(&error) && !self.path.exists() => (),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn finish(&mut self, db: &Db, dir: &Path, now: Instant, ids: &mut Lookup<'_>) -> Result<()> {
        self.finishing = true;
        self.tail.close(db, ids)?;
        self.archive(db, dir, now)?;
        self.closed = true;
        self.finishing = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::OpenOptions;
    use std::io::Write;

    use chrono::TimeZone;

    use super::*;

    #[test]
    fn poll_interval_backs_off_when_idle() {
        assert_eq!(poll_interval(false, false), Duration::from_secs(15));
        assert_eq!(poll_interval(false, true), Duration::from_secs(2));
        assert_eq!(poll_interval(true, false), Duration::from_secs(2));
        assert_eq!(poll_interval(true, true), Duration::from_secs(2));
    }

    struct TestClock {
        instant: Cell<Instant>,
        local: DateTime<Local>,
    }

    impl Clock for TestClock {
        fn local_now(&self) -> DateTime<Local> {
            self.local
        }

        fn instant(&self) -> Instant {
            self.instant.get()
        }

        fn wait(
            &self,
            _messages: &Receiver<Message>,
            _time: Duration,
        ) -> std::result::Result<Message, RecvTimeoutError> {
            panic!("polling the worker directly requires no waiting");
        }
    }

    #[test]
    fn osc_folder_removed_mid_session_keeps_logging() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("VRChat");
        let data = temp.path().join("data");
        let osc = root.join("OSC");
        let user = osc.join("usr_test");
        let avatars = user.join("Avatars");
        fs::create_dir_all(&avatars).unwrap();
        let log = root.join("output_log_2027-01-01_12-00-00.txt");
        fs::write(
            &log,
            "2027.01.01 12:00:00 Log - post login checks for Owner (usr_test)\n",
        )
        .unwrap();
        let mut log = OpenOptions::new().append(true).open(log).unwrap();

        let db = Db::open(&data.join("hub.db")).unwrap();
        let now = Instant::now();
        let local = Local.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        let started_ms = local.timestamp_millis();
        let (sender, _messages) = std::sync::mpsc::channel();
        let mut worker = Worker {
            db: &db,
            data: &data,
            root: &root,
            sender,
            send: |_| (),
            clock: TestClock {
                instant: Cell::new(now),
                local,
            },
            started_ms,
            run_id: start_run(&db, started_ms).unwrap(),
            next_poll: now,
            next_beat: now + MINUTE,
            next_discovery: now,
            backup_day: None,
            account: None,
            fav_port: Arc::default(),
            last_event: None,
            state: None,
            hotkey: None,
        };
        worker.poll(now).unwrap();

        writeln!(
            log,
            "2027.01.01 12:00:01 Log - [Behaviour] Switching Owner to avatar First\n\
             2027.01.01 12:00:02 Log - Loading Avatar Data:avtr_first"
        )
        .unwrap();
        worker.clock.instant.set(now + POLL);
        worker.poll(now + POLL).unwrap();
        let archived_at = worker
            .account
            .as_ref()
            .and_then(|account| account.active.as_ref())
            .and_then(|active| active.archived_at);
        assert_eq!(archived_at, Some(now));

        fs::remove_dir(&avatars).unwrap();
        fs::remove_dir(&user).unwrap();
        fs::remove_dir(&osc).unwrap();
        worker.clock.instant.set(now + 2 * POLL);
        worker.poll(now + 2 * POLL).unwrap();
        let active = worker.account.as_ref().unwrap().active.as_ref().unwrap();
        assert!(!active.closed);
        assert_eq!(
            active.archived_at, archived_at,
            "the active log was reopened"
        );

        writeln!(
            log,
            "2027.01.01 12:00:05 Log - [Behaviour] Switching Owner to avatar Second\n\
             2027.01.01 12:00:06 Log - Loading Avatar Data:avtr_second"
        )
        .unwrap();
        worker.clock.instant.set(now + 3 * POLL);
        worker.poll(now + 3 * POLL).unwrap();

        let mut query = db
            .conn
            .prepare("SELECT log_file_id, name_raw, start_ms, end_ms, end_kind FROM session ORDER BY start_ms")
            .unwrap();
        let sessions = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        let [first, second] = sessions.as_slice() else {
            panic!("expected two wear sessions, got {sessions:?}");
        };
        assert_eq!(first.0, second.0);
        assert_eq!(first.1, "First");
        assert_eq!(second.1, "Second");
        assert_eq!(first.3, Some(second.2));
        assert_eq!(first.4, "Switch");
        assert_eq!(second.3, None);
        assert_eq!(second.4, "Open");
    }

    #[test]
    fn worker_waits_recovers_and_delays_saved_settings() {
        const USER: &str = "usr_00000013-0000-0000-0000-000000000000";
        const SAVED: &str = "avtr_00000009-0000-0000-0000-000000000000";
        const OLD: &str = "output_log_2026-12-02_06-32-33.txt";
        const NEW: &str = "output_log_2026-12-03_06-28-11.txt";

        let temp = tempfile::tempdir().unwrap();
        let fixtures =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../hub-core/tests/fixtures/logs");
        let root = temp.path().join("VRChat");
        let data = temp.path().join("data");
        let db = Db::open(&data.join("hub.db")).unwrap();
        let now = Instant::now();
        let local = Local.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        let started_ms = local.timestamp_millis();
        let (sender, _messages) = std::sync::mpsc::channel();
        let mut worker = Worker {
            db: &db,
            data: &data,
            root: &root,
            sender,
            send: |_| (),
            clock: TestClock {
                instant: Cell::new(now),
                local,
            },
            started_ms,
            run_id: start_run(&db, started_ms).unwrap(),
            next_poll: now,
            next_beat: now + MINUTE,
            next_discovery: now,
            backup_day: None,
            account: None,
            fav_port: Arc::default(),
            last_event: None,
            state: None,
            hotkey: None,
        };
        worker.poll(now).unwrap();
        assert!(matches!(worker.state.as_ref().unwrap().mode, Mode::Waiting));

        assert!(!root.exists());
        assert!(!hub_core::archive::enabled(&db).unwrap());
        hub_core::archive::set_enabled(&db, true).unwrap();
        let pre_install = data.join("logs-archive/pre-install-test");
        fs::create_dir_all(&pre_install).unwrap();
        fs::create_dir_all(root.join("OSC").join(USER).join("Avatars")).unwrap();
        fs::copy(fixtures.join(OLD), pre_install.join(OLD)).unwrap();
        fs::copy(fixtures.join(NEW), root.join(NEW)).unwrap();
        worker.poll(now + DISCOVER - POLL).unwrap();
        assert!(worker.account.is_none());

        let finished_poll = now + DISCOVER + POLL;
        worker.clock.instant.set(finished_poll);
        worker.poll(now + DISCOVER).unwrap();
        let account = worker.account.as_ref().unwrap();
        let saved = account.paths.lad_dir.join(SAVED);
        assert_eq!(
            account.pending[&(Source::Lad, saved)],
            finished_poll + DEBOUNCE
        );
        assert!(data.join(format!("logs-archive/{OLD}.gz")).is_file());
        assert!(data.join(format!("logs-archive/{NEW}.gz")).is_file());
        let sessions: i64 = db
            .conn
            .query_row("SELECT count(*) FROM session", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 10);
    }
}
