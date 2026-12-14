use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::FixedOffset;
use flate2::read::GzDecoder;
use hub_core::archive::archive_log;
use hub_core::db::Db;
use hub_core::ingest::{ingest_file_once, LogTail};
use hub_core::logparse::{is_other_player_avatar_line, LogParser};
use hub_core::names::NameMatch;
use hub_core::sessions::IdLookup;
use hub_core::time::parse_log_ts;
use sha2::{Digest, Sha256};

const DEC_02: &str = "output_log_2026-12-02_06-32-33.txt";
const DEC_03_0628: &str = "output_log_2026-12-03_06-28-11.txt";
const DEC_03_0646: &str = "output_log_2026-12-03_06-46-47.txt";
const NATIVE_ID: &str = "avtr_00000009-0000-0000-0000-000000000000";
const MAIN_ID: &str = "avtr_00000006-0000-0000-0000-000000000000";
const MAIN_RAW: &str = "TS-OC-3\u{2024}5\u{2024}4";

#[derive(Default)]
struct FixtureIds(Option<&'static str>);

impl IdLookup for FixtureIds {
    fn live_id(&mut self, _switch_ts: i64) -> Option<String> {
        self.0.map(str::to_owned)
    }

    fn by_name(&self, _name_raw: &str) -> NameMatch {
        NameMatch::None
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/logs")
        .join(name)
}

fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn offset() -> FixedOffset {
    FixedOffset::west_opt(7 * 3600).unwrap()
}

fn time(hhmmss: &str) -> i64 {
    parse_log_ts(&format!("2026.12.03 {hhmmss}"), offset()).unwrap()
}

#[test]
fn oversized_switch_across_polls_is_skipped_through_its_newline() {
    let tmp = temp_dir();
    let path = tmp.path().join(DEC_03_0628);
    let db = Db::open_in_memory().unwrap();
    let mut tail = LogTail::new(path.clone(), offset());
    let mut ids = FixtureIds::default();
    let prefix = "2026.12.03 06:00:02 Log - [Behaviour] Switching Tester to avatar ";
    fs::write(&path, format!("2026.12.03 06:00:01 Log - post login checks for Tester (usr_test)\n{prefix}Oversized{}", "x".repeat(2 * 1024 * 1024))).unwrap();
    assert_eq!(tail.poll(&db, &mut ids).unwrap().new_events, 1);
    writeln!(
        OpenOptions::new().append(true).open(&path).unwrap(),
        "Hidden\ncontinuation\n{prefix}LocalGreen"
    )
    .unwrap();
    assert_eq!(tail.poll(&db, &mut ids).unwrap().new_events, 1);
    let archive = archive_log(&path, tmp.path()).unwrap();
    let mut log = String::new();
    GzDecoder::new(fs::File::open(archive).unwrap())
        .read_to_string(&mut log)
        .unwrap();
    assert!(!log.contains("Oversized") && !log.contains("Hidden") && !log.contains("continuation"));
    assert!(log.contains("LocalGreen"));
}

#[test]
fn archive_filtered_round_trip() {
    let tmp = temp_dir();
    let source = fixture(DEC_02);
    let raw = fs::read(&source).unwrap();
    let hash = Sha256::digest(&raw);
    let modified = fs::metadata(&source).unwrap().modified().unwrap();
    let original = std::str::from_utf8(&raw).unwrap();
    let mut parser = LogParser::new(offset());
    let mut expected = String::new();
    for line in original.split_inclusive('\n') {
        if !is_other_player_avatar_line(line, parser.own_name()) {
            expected.push_str(line);
        }
        parser.parse(line);
    }

    let archive = archive_log(&source, tmp.path()).unwrap();
    assert_eq!(archive, tmp.path().join(format!("{DEC_02}.gz")));
    let mut inflated = String::new();
    GzDecoder::new(fs::File::open(archive).unwrap())
        .read_to_string(&mut inflated)
        .unwrap();
    assert_eq!(inflated, expected);
    assert!(!inflated.contains("Switching Player"));
    assert!(!inflated.contains("Loading avatar for Player"));
    assert!(inflated
        .lines()
        .all(|line| !(line.contains("[API]") && line.contains("avtr_"))));
    let owner_switches = |log: &str| {
        log.lines()
            .filter(|line| line.contains("Switching Tester"))
            .count()
    };
    assert_eq!(owner_switches(&inflated), owner_switches(original));
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), hash);
    assert_eq!(fs::metadata(&source).unwrap().modified().unwrap(), modified);
}

#[test]
fn ingest_is_idempotent() {
    let tmp = temp_dir();
    let db = Db::open_in_memory().unwrap();
    let mut first_log_id = None;
    let mut ids = FixtureIds(Some("avtr_previous"));
    for _ in 0..2 {
        let log_id = ingest_file_once(&db, &fixture(DEC_02), tmp.path(), &mut ids, false).unwrap();
        assert_eq!(*first_log_id.get_or_insert(log_id), log_id);
        let count: i64 = db
            .conn
            .query_row("SELECT count(*) FROM session", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 6);
        let name: String = db
            .conn
            .query_row(
                "SELECT name_norm FROM avatar_name WHERE avatar_id = ?1",
                [NATIVE_ID],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(name, "TS-OC-XY-FaceTest");
    }

    ingest_file_once(&db, &fixture(DEC_03_0646), tmp.path(), &mut ids, false).unwrap();
    let names: Vec<(String, String)> = db
        .conn
        .prepare("SELECT name_norm, name_raw FROM avatar_name WHERE avatar_id = ?1")
        .unwrap()
        .query_map([MAIN_ID], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(names, [("TS-OC-3.5.4".into(), MAIN_RAW.into())]);
}

#[test]
fn partial_line_waits() {
    let tmp = temp_dir();
    let path = tmp.path().join(DEC_03_0628);
    let bytes = fs::read(fixture(DEC_03_0628)).unwrap();
    let log = std::str::from_utf8(&bytes).unwrap();
    let switch = log
        .find("2026.12.03 06:29:43 Debug      -  [Behaviour] Switching")
        .unwrap();
    let cut = switch + log[switch..].find('\u{2024}').unwrap() + 1;
    fs::write(&path, &bytes[..cut]).unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut tail = LogTail::new(path.clone(), offset());
    let mut ids = FixtureIds::default();
    let first = tail.poll(&db, &mut ids).unwrap();
    assert!(!first.saw_quit);
    assert_eq!(first.saved_avatar_ids, [NATIVE_ID]);
    let (count, id, end_kind): (i64, String, String) = db
        .conn
        .query_row(
            "SELECT count(*), avatar_id, end_kind FROM session",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (count, id.as_str(), end_kind.as_str()),
        (1, NATIVE_ID, "Open")
    );

    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&bytes[cut..])
        .unwrap();
    let second = tail.poll(&db, &mut ids).unwrap();
    assert!(second.saw_quit);
    let sessions = db
        .conn
        .prepare(
            "SELECT start_ms, end_ms, end_kind, avatar_id, name_raw, id_source
             FROM session ORDER BY start_ms",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        sessions,
        [
            (
                time("06:28:30"),
                time("06:29:43"),
                "Switch".into(),
                NATIVE_ID.into(),
                "TS-OC-XY-FaceTest".into(),
                "load-line".into(),
            ),
            (
                time("06:29:43"),
                time("06:32:07"),
                "Switch".into(),
                MAIN_ID.into(),
                MAIN_RAW.into(),
                "load-line".into(),
            ),
            (
                time("06:32:07"),
                time("06:32:15"),
                "Switch".into(),
                NATIVE_ID.into(),
                "TS-OC-XY-FaceTest".into(),
                "same-session".into(),
            ),
            (
                time("06:32:15"),
                time("06:39:55"),
                "Quit".into(),
                MAIN_ID.into(),
                MAIN_RAW.into(),
                "same-session".into(),
            ),
        ]
    );
    assert_eq!(tail.poll(&db, &mut ids).unwrap().new_events, 0);
}

#[test]
fn live_read_deferred_until_settled() {
    struct FakeIds {
        now: i64,
        reads: Vec<i64>,
    }

    impl IdLookup for FakeIds {
        fn live_id(&mut self, switch_ts: i64) -> Option<String> {
            if switch_ts != time("06:29:43") {
                return None;
            }
            let age = self.now - switch_ts;
            self.reads.push(age);
            Some(if age < 3_000 { NATIVE_ID } else { MAIN_ID }.into())
        }

        fn by_name(&self, _name_raw: &str) -> NameMatch {
            NameMatch::None
        }
    }

    let tmp = temp_dir();
    let path = tmp.path().join(DEC_03_0628);
    let log = fs::read_to_string(fixture(DEC_03_0628)).unwrap();
    let start = log.find("2026.12.03 06:29:43").unwrap();
    let end = log.find("2026.12.03 06:30:45").unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut tail = LogTail::new(path.clone(), offset());
    let mut ids = FakeIds {
        now: time("06:29:43"),
        reads: Vec::new(),
    };

    fs::write(&path, &log.as_bytes()[..start]).unwrap();
    let mut append = OpenOptions::new().append(true).open(&path).unwrap();
    tail.poll(&db, &mut ids).unwrap();
    let load = log.find("2026.12.03 06:29:45").unwrap();
    append.write_all(&log.as_bytes()[start..load]).unwrap();
    tail.poll(&db, &mut ids).unwrap();
    ids.now = time("06:29:45");
    append.write_all(&log.as_bytes()[load..end]).unwrap();
    tail.poll(&db, &mut ids).unwrap();

    let session: (String, String) = db
        .conn
        .query_row(
            "SELECT avatar_id, id_source FROM session WHERE start_ms = ?1",
            [time("06:29:43")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(session, (MAIN_ID.into(), "load-line".into()));

    ids.now = time("06:29:46");
    writeln!(
        append,
        "2026.12.03 06:29:46 Debug      -  Saving Avatar Data:{MAIN_ID}"
    )
    .unwrap();
    tail.poll(&db, &mut ids).unwrap();
    tail.poll(&db, &mut ids).unwrap();
    assert_eq!(ids.reads, [3_000]);

    let count = |key| -> i64 {
        db.conn
            .query_row(
                "SELECT coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key = ?1), 0)",
                [key],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(count("live_agreements"), 1);
    assert_eq!(count("live_disagreements"), 0);
}

#[test]
fn live_previous_id_is_not_ready() {
    let tmp = temp_dir();
    let path = tmp.path().join(DEC_03_0628);
    let log = fs::read_to_string(fixture(DEC_03_0628)).unwrap();
    let switch = log.find("2026.12.03 06:29:43").unwrap();
    let end = log.find("2026.12.03 06:30:45").unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut tail = LogTail::new(path.clone(), offset());
    let mut ids = FixtureIds::default();
    fs::write(&path, &log.as_bytes()[..switch]).unwrap();
    tail.poll(&db, &mut ids).unwrap();

    ids.0 = Some(NATIVE_ID);
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&log.as_bytes()[switch..end])
        .unwrap();
    writeln!(
        OpenOptions::new().append(true).open(&path).unwrap(),
        "2026.12.03 06:29:46 Debug      -  Saving Avatar Data:{MAIN_ID}"
    )
    .unwrap();
    tail.poll(&db, &mut ids).unwrap();

    let session: (String, String) = db
        .conn
        .query_row(
            "SELECT avatar_id, id_source FROM session WHERE start_ms = ?1",
            [time("06:29:43")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(session, (MAIN_ID.into(), "load-line".into()));
    let disagreements: i64 = db.conn.query_row(
        "SELECT coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'live_disagreements'), 0)",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(disagreements, 0);
}

#[test]
fn growing_file_open_session() {
    let tmp = temp_dir();
    let path = tmp.path().join(DEC_03_0628);
    let log = fs::read_to_string(fixture(DEC_03_0628)).unwrap();
    let cut = log.find("2026.12.03 06:28:34").unwrap();
    fs::write(&path, &log.as_bytes()[..cut]).unwrap();
    let db = Db::open_in_memory().unwrap();
    let mut tail = LogTail::new(path.clone(), offset());
    let mut ids = FixtureIds(Some("avtr_previous"));
    tail.poll(&db, &mut ids).unwrap();
    let count: i64 = db
        .conn
        .query_row("SELECT count(*) FROM session", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    let disagreements = || -> i64 {
        db.conn
            .query_row(
                "SELECT coalesce((SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'live_disagreements'), 0)",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(disagreements(), 0);

    let next_switch = log.find("2026.12.03 06:29:43").unwrap();
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(&log.as_bytes()[cut..next_switch])
        .unwrap();
    tail.poll(&db, &mut ids).unwrap();
    let (end_ms, kind, id): (Option<i64>, String, String) = db
        .conn
        .query_row(
            "SELECT end_ms, end_kind, avatar_id FROM session",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(end_ms, None);
    assert_eq!(kind, "Open");
    assert_eq!(id, NATIVE_ID);
    let (count, id): (i64, String) = db
        .conn
        .query_row(
            "SELECT count(*), min(avatar_id) FROM avatar_name",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((count, id.as_str()), (1, NATIVE_ID));
    assert_eq!(disagreements(), 1);
    tail.poll(&db, &mut ids).unwrap();
    tail.close(&db, &mut ids).unwrap();
    assert_eq!(disagreements(), 1);
}

#[test]
fn existing_library_keeps_archiving_until_disabled() {
    let db = Db::open_in_memory().unwrap();
    hub_core::store::upsert_log_file(&db, "older.txt", None, None, 0, None, true).unwrap();
    assert!(hub_core::archive::enabled(&db).unwrap());
    db.conn.execute("DELETE FROM log_file", []).unwrap();
    assert!(hub_core::archive::enabled(&db).unwrap());
    hub_core::archive::set_enabled(&db, false).unwrap();
    assert!(!hub_core::archive::enabled(&db).unwrap());
}

#[test]
fn fresh_library_tracks_wear_without_creating_copies() {
    for live in [false, true] {
        let tmp = temp_dir();
        let db = Db::open_in_memory().unwrap();
        let copies = tmp.path().join("copies");
        let mut ids = FixtureIds::default();
        if live {
            let mut tail = LogTail::new_local(fixture(DEC_02));
            tail.poll(&db, &mut ids).unwrap();
            tail.archive(&db, &copies).unwrap();
        } else {
            ingest_file_once(&db, &fixture(DEC_02), &copies, &mut ids, false).unwrap();
        }
        assert!(!hub_core::archive::enabled(&db).unwrap());
        assert!(!copies.exists());
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM session", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            6
        );
        hub_core::archive::set_enabled(&db, true).unwrap();
        ingest_file_once(&db, &fixture(DEC_02), &copies, &mut ids, false).unwrap();
        assert!(copies.join(format!("{DEC_02}.gz")).is_file());
        hub_core::archive::set_enabled(&db, false).unwrap();
        ingest_file_once(&db, &fixture(DEC_03_0628), &copies, &mut ids, false).unwrap();
        assert!(!copies.join(format!("{DEC_03_0628}.gz")).exists());
    }
}
