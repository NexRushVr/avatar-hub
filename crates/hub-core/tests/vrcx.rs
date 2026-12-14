use std::fs;
use std::path::{Path, PathBuf};

use hub_core::db::Db;
use hub_core::vrcx::{import_vrcx, vrcx_table_prefix};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

const USER_ID: &str = "usr_00000013-0000-0000-0000-000000000000";
const TABLE_PREFIX: &str = "usr00000013000000000000000000000000";

fn fake_vrcx(dir: &Path) -> PathBuf {
    let path = dir.join("VRCX #100%.sqlite3");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE usr00000013000000000000000000000000_avatar_history (
            avatar_id TEXT PRIMARY KEY, created_at TEXT, time INTEGER
         );
         CREATE TABLE cache_avatar (
            id TEXT PRIMARY KEY, name TEXT, author_id TEXT, release_status TEXT, thumbnail_image_url TEXT
         );
         INSERT INTO usr00000013000000000000000000000000_avatar_history VALUES
            ('avtr_a', '2026-12-03T13:47:07Z', 3600000),
            ('avtr_b', '2026-12-03T06:47:07-07:00', 1234),
            ('avtr_c', '2026-12-03T13:47:08.123Z', 60000);
         INSERT INTO cache_avatar VALUES ('avtr_b', 'Visiting', 'usr_other', 'public', NULL);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cache_avatar VALUES ('avtr_a', 'Home', ?1, 'private', ?2)",
        params![USER_ID, "https://example.invalid/home.png"],
    )
    .unwrap();
    path
}

#[test]
fn imports_totals() {
    let dir = tempfile::tempdir().unwrap();
    let source = fake_vrcx(dir.path());
    let db = Db::open_in_memory().unwrap();
    let summary = import_vrcx(&db, &source, USER_ID, 123).unwrap();
    assert_eq!(
        (summary.avatars, summary.total_ms, summary.import_ms),
        (3, 3_661_234, 123)
    );

    let mut query = db
        .conn
        .prepare("SELECT avatar_id, total_ms, last_switched_ms FROM vrcx_total ORDER BY avatar_id")
        .unwrap();
    let totals = query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<(String, i64, i64)>>>()
        .unwrap();
    assert_eq!(
        totals,
        vec![
            ("avtr_a".into(), 3_600_000, 1_796_305_627_000),
            ("avtr_b".into(), 1_234, 1_796_305_627_000),
            ("avtr_c".into(), 60_000, 1_796_305_628_123),
        ]
    );
    let avatar: (String, i64, String, String, String) = db.conn.query_row(
        "SELECT name, owned, release_status, thumbnail_url, sources FROM avatar WHERE id = 'avtr_a'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    ).unwrap();
    assert_eq!(
        avatar,
        (
            "Home".into(),
            1,
            "private".into(),
            "https://example.invalid/home.png".into(),
            "vrcx".into()
        )
    );
    let owned: i64 = db
        .conn
        .query_row("SELECT owned FROM avatar WHERE id = 'avtr_b'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(owned, 0);
}

#[test]
fn rerun_no_double() {
    let dir = tempfile::tempdir().unwrap();
    let source = fake_vrcx(dir.path());
    let db = Db::open_in_memory().unwrap();
    import_vrcx(&db, &source, USER_ID, 123).unwrap();
    db.conn
        .execute("INSERT INTO vrcx_total VALUES ('avtr_stale', 5, NULL)", [])
        .unwrap();
    import_vrcx(&db, &source, USER_ID, 456).unwrap();
    let totals: (i64, i64) = db
        .conn
        .query_row(
            "SELECT count(*), sum(total_ms) FROM vrcx_total",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(totals, (3, 3_661_234));
    let import_ms: String = db
        .conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'vrcx_import_ms'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(import_ms, "456");
    let sources: String = db
        .conn
        .query_row(
            "SELECT sources FROM avatar WHERE id = 'avtr_a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sources, "vrcx");
}

#[test]
fn prefix() {
    assert_eq!(vrcx_table_prefix(USER_ID), TABLE_PREFIX);
}

#[test]
fn source_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let source = fake_vrcx(dir.path());
    let before = Sha256::digest(fs::read(&source).unwrap());
    let db = Db::open_in_memory().unwrap();
    import_vrcx(&db, &source, USER_ID, 123).unwrap();
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);

    let lock = Connection::open(&source).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let summary = import_vrcx(&db, &source, USER_ID, 456).unwrap();
    assert_eq!((summary.avatars, summary.import_ms), (3, 456));
    lock.execute_batch("ROLLBACK").unwrap();
    assert_eq!(Sha256::digest(fs::read(&source).unwrap()), before);
}
