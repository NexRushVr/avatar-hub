use std::fs;
use std::path::Path;

use chrono::{Days, Local, TimeDelta, Utc};
use hub_core::db::Db;
use hub_core::gaps::start_run;
use hub_core::ingest::{ingest_file_once, LogTail};
use hub_core::names::NameMatch;
use hub_core::queries::{
    avatar_detail, avatars, logger_status, now_wearing, view_counts, AvatarView,
};
use hub_core::sessions::IdLookup;
use hub_core::snapshots::{store_params, OscAvatar};
use hub_core::vrcx::import_vrcx;
use rusqlite::{Connection, ErrorCode};
use tempfile::{tempdir_in, TempDir};

const MAIN_ID: &str = "avtr_00000006-0000-0000-0000-000000000000";
const VRCX_ONLY: &str = "avtr_00000000-0000-0000-0000-000000000100";
const OWNED_ONLY: &str = "avtr_00000000-0000-0000-0000-000000000101";
const FIXTURES: [(&str, &str, u64); 3] = [
    (
        "output_log_2026-12-02_06-32-33.txt",
        include_str!("fixtures/logs/output_log_2026-12-02_06-32-33.txt"),
        31,
    ),
    (
        "output_log_2026-12-03_06-28-11.txt",
        include_str!("fixtures/logs/output_log_2026-12-03_06-28-11.txt"),
        1,
    ),
    (
        "output_log_2026-12-03_06-46-47.txt",
        include_str!("fixtures/logs/output_log_2026-12-03_06-46-47.txt"),
        1,
    ),
];

struct FixtureIds;

impl IdLookup for FixtureIds {
    fn live_id(&mut self, _switch_ts: i64) -> Option<String> {
        None
    }

    fn by_name(&self, _name_raw: &str) -> NameMatch {
        NameMatch::None
    }
}

fn temp_dir() -> TempDir {
    tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn import_synthetic_vrcx(db: &Db, dir: &Path) {
    let path = dir.join("fixture.sqlite3");
    let source = Connection::open(&path).unwrap();
    source
        .execute_batch(
            "CREATE TABLE usrfixture_avatar_history (avatar_id TEXT, created_at TEXT, time INTEGER);
             CREATE TABLE cache_avatar (id TEXT, name TEXT, author_id TEXT, release_status TEXT,
                                        thumbnail_image_url TEXT);",
        )
        .unwrap();
    let now = Utc::now();
    let last_used = (now - TimeDelta::days(4)).to_rfc3339();
    source
        .execute(
            "INSERT INTO usrfixture_avatar_history VALUES (?1, ?2, 3600000)",
            [VRCX_ONLY, &last_used],
        )
        .unwrap();
    source
        .execute(
            "INSERT INTO cache_avatar VALUES (?1, 'Imported Only', 'usr_fixture', 'private', NULL)",
            [VRCX_ONLY],
        )
        .unwrap();
    drop(source);
    import_vrcx(
        db,
        &path,
        "usr_fixture",
        (now - TimeDelta::days(3)).timestamp_millis(),
    )
    .unwrap();
}

fn fixture_db(dir: &Path) -> Db {
    let db = Db::open(&dir.join("hub.db")).unwrap();
    let today = Local::now().date_naive();
    for (file_name, log, days_ago) in FIXTURES {
        // Preserve the fixture's events and times of day as its dates age out of Recent.
        let date = (today - Days::new(days_ago)).format("%Y.%m.%d").to_string();
        let old_date = file_name[11..21].replace('-', ".");
        let path = dir.join(file_name);
        fs::write(&path, log.replace(&old_date, &date)).unwrap();
        ingest_file_once(&db, &path, &dir.join("archive"), &mut FixtureIds, false).unwrap();
    }
    import_synthetic_vrcx(&db, dir);
    db
}

#[test]
fn recent_order() {
    let dir = temp_dir();
    let db = fixture_db(dir.path());
    let recent = avatars(&db, AvatarView::Recent, dir.path()).unwrap();
    assert_eq!(recent[0].id, MAIN_ID);
    assert_eq!(recent[0].name, "TS-OC-3.5.4");
    assert!(recent
        .windows(2)
        .all(|pair| pair[0].last_worn_ms >= pair[1].last_worn_ms));
    assert!(recent.iter().all(|card| card.id != VRCX_ONLY));
    assert_eq!(recent.len(), 4);
    assert_eq!(view_counts(&db).unwrap(), (4, 8, 8));
}

#[test]
fn all_includes_vrcx_only() {
    let dir = temp_dir();
    let db = fixture_db(dir.path());
    db.conn
        .execute(
            "INSERT INTO avatar (id, name, owned) VALUES (?1, 'A new avatar', 1)",
            [OWNED_ONLY],
        )
        .unwrap();
    db.conn
        .execute(
            "INSERT INTO avatar (id, name) VALUES ('avtr_unused', 'Unused metadata')",
            [],
        )
        .unwrap();

    let thumbs = dir.path().join("thumbs");
    fs::create_dir(&thumbs).unwrap();
    let thumbnail = thumbs.join(format!("{VRCX_ONLY}.jpg"));
    fs::write(&thumbnail, []).unwrap();
    let all = avatars(&db, AvatarView::All, dir.path()).unwrap();
    assert_eq!(all[0].id, OWNED_ONLY);
    assert!(all.iter().all(|card| card.id != "avtr_unused"));
    let imported = all.iter().find(|card| card.id == VRCX_ONLY).unwrap();
    assert_eq!(imported.name, "Imported Only");
    assert!(imported.owned);
    assert!(imported.last_worn_ms.is_some());
    assert_eq!(
        (imported.logged_ms, imported.vrcx_ms, imported.combined_ms),
        (0, 3_600_000, 3_600_000)
    );
    assert_eq!(imported.thumb_path.as_deref(), Some(thumbnail.as_path()));
    let unsorted = avatars(&db, AvatarView::Unsorted, dir.path()).unwrap();
    assert!(all
        .iter()
        .map(|card| &card.id)
        .eq(unsorted.iter().map(|card| &card.id)));
}

#[test]
fn detail_has_name_history() {
    let dir = temp_dir();
    let db = fixture_db(dir.path());
    let now = Utc::now().timestamp_millis();
    store_params(
        &db,
        &OscAvatar {
            id: MAIN_ID.into(),
            name: "TS-OC-3\u{2024}6\u{2024}5".into(),
            params: Vec::new(),
        },
        now,
    )
    .unwrap();

    let detail = avatar_detail(&db, MAIN_ID, dir.path()).unwrap().unwrap();
    assert_eq!(detail.card.id, MAIN_ID);
    assert_eq!(detail.card.name, "TS-OC-3.6.5");
    assert_eq!(detail.card.looks, 0);
    assert_eq!(detail.card.colour, None);
    assert_eq!(detail.sessions_7d, 5);
    assert_eq!(detail.top_world.as_deref(), Some("Test Home ⁄ Studio"));
    assert_eq!(detail.names.len(), 2);
    let previous = detail
        .names
        .iter()
        .find(|name| name.name == "TS-OC-3.5.4")
        .unwrap();
    let current = detail
        .names
        .iter()
        .find(|name| name.name == "TS-OC-3.6.5")
        .unwrap();
    assert!(previous.first_ms < previous.last_ms && previous.last_ms < current.first_ms);
    assert_eq!((current.first_ms, current.last_ms), (now, now));
}

#[test]
fn now_wearing_none_after_quit() {
    let dir = temp_dir();
    let db = fixture_db(dir.path());
    assert!(now_wearing(&db).unwrap().is_none());

    let path = dir.path().join(FIXTURES[2].0);
    let log = fs::read_to_string(&path).unwrap();
    let before_switch = log
        .split_inclusive('\n')
        .take_while(|line| !line.contains("07:21:43"))
        .map(str::len)
        .sum::<usize>();
    fs::write(&path, &log.as_bytes()[..before_switch]).unwrap();
    let mut tail = LogTail::new_local(path.clone());
    tail.poll(&db, &mut FixtureIds).unwrap();
    let wearing = now_wearing(&db).unwrap().unwrap();
    assert_eq!(wearing.avatar_id.as_deref(), Some(MAIN_ID));
    assert_eq!(wearing.name, "TS-OC-3.5.4");

    fs::write(&path, log).unwrap();
    assert!(tail.poll(&db, &mut FixtureIds).unwrap().saw_quit);
    assert!(now_wearing(&db).unwrap().is_none());
}

#[test]
fn empty_db_ok() {
    let dir = temp_dir();
    let db = Db::open_in_memory().unwrap();
    for view in [AvatarView::Recent, AvatarView::All, AvatarView::Unsorted] {
        assert!(avatars(&db, view, dir.path()).unwrap().is_empty());
    }
    assert!(avatar_detail(&db, MAIN_ID, dir.path()).unwrap().is_none());
    assert!(now_wearing(&db).unwrap().is_none());
    assert_eq!(view_counts(&db).unwrap(), (0, 0, 0));
    let status = logger_status(&db, 1_000_000).unwrap();
    assert_eq!(status.last_beat_ms, None);
    assert!(!status.alive);

    let beat = 1_000_000;
    start_run(&db, beat).unwrap();
    let status = logger_status(&db, beat + 179_999).unwrap();
    assert_eq!(status.last_beat_ms, Some(beat));
    assert!(status.alive);
    assert!(!logger_status(&db, beat + 180_000).unwrap().alive);

    let unmigrated = dir.path().join("unmigrated.db");
    Connection::open(&unmigrated)
        .unwrap()
        .execute_batch("CREATE TABLE fixture (id INTEGER)")
        .unwrap();
    assert_eq!(
        Db::open_read_only(&unmigrated)
            .unwrap()
            .schema_version()
            .unwrap(),
        0
    );
}

#[test]
fn read_only_while_writer() {
    let dir = temp_dir();
    let writer = fixture_db(dir.path());
    writer
        .conn
        .execute_batch(
            "BEGIN IMMEDIATE;
         INSERT INTO avatar (id, name, owned) VALUES ('avtr_uncommitted', 'Uncommitted', 1);",
        )
        .unwrap();

    let reader = Db::open_read_only(&dir.path().join("hub.db")).unwrap();
    let cards = avatars(&reader, AvatarView::All, dir.path()).unwrap();
    assert_eq!(cards.len(), 8);
    assert!(cards.iter().all(|card| card.id != "avtr_uncommitted"));
    writer.conn.execute_batch("COMMIT").unwrap();

    let busy_timeout: u32 = reader
        .conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .unwrap();
    assert_eq!(busy_timeout, 5000);
    let error = reader.conn.execute("DELETE FROM avatar", []).unwrap_err();
    assert_eq!(error.sqlite_error_code(), Some(ErrorCode::ReadOnly));
}
