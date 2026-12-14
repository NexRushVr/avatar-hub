use std::fs;
use std::io;
use std::sync::Barrier;
use std::thread;
use std::time::Duration;

use flate2::read::GzDecoder;
use hub_core::db::Db;
use rusqlite::Connection;
use tempfile::tempdir_in;

#[test]
fn opens_and_migrates() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let db = Db::open(&dir.path().join("data/hub.db")).unwrap();

    assert_eq!(db.schema_version().unwrap(), 4);
    let journal_mode: String = db
        .conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, "wal");
}

#[test]
fn reopen_is_noop() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("hub.db");
    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), 4);
    drop(db);

    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap(), 4);
}

#[test]
fn concurrent_migrate_once() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("hub.db");
    let original = Connection::open(&path).unwrap();
    original
        .execute_batch(include_str!("../migrations/0001_init.sql"))
        .unwrap();
    original
        .execute_batch("BEGIN; SELECT count(*) FROM avatar;")
        .unwrap();

    let start = Barrier::new(3);
    thread::scope(|scope| {
        let open = || {
            start.wait();
            Db::open(&path).unwrap().schema_version().unwrap()
        };
        let app = scope.spawn(open);
        let logger = scope.spawn(open);
        start.wait();
        // Keep a reader on the v1 database while both openers try to enable WAL.
        thread::sleep(Duration::from_millis(50));
        original.execute_batch("COMMIT").unwrap();
        assert_eq!(app.join().unwrap(), 4);
        assert_eq!(logger.join().unwrap(), 4);
    });
    assert_eq!(Db::open(&path).unwrap().schema_version().unwrap(), 4);
}

#[test]
fn migration_4_preserves_params() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("hub.db");
    let v3 = Connection::open(&path).unwrap();
    v3.execute_batch(include_str!("../migrations/0001_init.sql"))
        .unwrap();
    v3.execute_batch(include_str!("../migrations/0002_features.sql"))
        .unwrap();
    v3.execute_batch(include_str!("../migrations/0003_api.sql"))
        .unwrap();
    v3.execute_batch(
        r#"INSERT INTO param VALUES
            ('a', 'Hair/"Bright"', 'Int', 10),
            ('a', 'Glow', 'Float', 15),
            ('b', 'Glow', 'Bool', 7);"#,
    )
    .unwrap();
    let rows = |conn: &Connection, sql| {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<(String, String, String)>>>()
            .unwrap()
    };
    let before = rows(
        &v3,
        "SELECT avatar_id, name, ty FROM param ORDER BY avatar_id, name",
    );
    drop(v3);

    let migrated = Db::open(&path).unwrap();
    assert_eq!(migrated.schema_version().unwrap(), 4);
    assert_eq!(
        rows(
            &migrated.conn,
            "SELECT avatar_id, json_extract(value, '$[0]'), json_extract(value, '$[1]')
              FROM param_set, json_each(params) ORDER BY 1, 2"
        ),
        before
    );
    let newest: i64 = migrated
        .conn
        .query_row(
            "SELECT seen_ms FROM param_set WHERE avatar_id = 'a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(newest, 15);
    let old_table_exists: bool = migrated
        .conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'param')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!old_table_exists);
}

#[test]
fn backup_daily_gzip() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let backups = dir.path().join("backups");
    let db = Db::open(&dir.path().join("hub.db")).unwrap();
    db.conn
        .execute_batch(
            "INSERT INTO avatar (id, name) VALUES ('a', 'First'), ('b', 'Second');
         INSERT INTO avatar_name VALUES ('a', 'First', 'First', 10, 10);",
        )
        .unwrap();

    let archive = db.backup_daily(&backups, "2026-12-04").unwrap().unwrap();
    assert_eq!(archive, backups.join("hub-2026-12-04.db.gz"));
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 1);
    let restored_path = dir.path().join("restored.db");
    let mut gzip = GzDecoder::new(fs::File::open(archive).unwrap());
    io::copy(&mut gzip, &mut fs::File::create(&restored_path).unwrap()).unwrap();
    let restored = Db::open_read_only(&restored_path).unwrap();
    assert_eq!(
        restored.schema_version().unwrap(),
        db.schema_version().unwrap()
    );
    let integrity: String = restored
        .conn
        .pragma_query_value(None, "integrity_check", |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let counts = |db: &Db| {
        db.conn
            .query_row(
                "SELECT (SELECT count(*) FROM avatar), (SELECT count(*) FROM avatar_name)",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap()
    };
    assert_eq!(counts(&restored), counts(&db));
}

#[test]
fn backup_daily_once() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    for day in 1..=31 {
        fs::write(dir.path().join(format!("hub-2026-10-{day:02}.db.gz")), []).unwrap();
    }
    let legacy = dir.path().join("hub-2026-12-03.db");
    fs::write(&legacy, b"legacy backup").unwrap();
    let db = Db::open_in_memory().unwrap();

    assert_eq!(
        db.backup_daily(dir.path(), "2026-12-03").unwrap(),
        Some(dir.path().join("hub-2026-12-03.db.gz"))
    );
    assert_eq!(db.backup_daily(dir.path(), "2026-12-03").unwrap(), None);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 31);
    assert_eq!(fs::read(&legacy).unwrap(), b"legacy backup");
    assert!(!dir.path().join("hub-2026-10-02.db.gz").exists());
    assert!(dir.path().join("hub-2026-10-03.db.gz").exists());
}
