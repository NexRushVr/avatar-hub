use std::path::Path;

use chrono::Utc;
use hub_core::db::Db;
use hub_core::looks::save_look_from_values;
use hub_core::sessions::{EndKind, IdSource, Session};
use hub_core::store::{replace_sessions, upsert_log_file};

use super::quick_ui::QuickCatalog;

#[test]
fn fuzzy_order() {
    let db = Db::open_in_memory().unwrap();
    let now = Utc::now().timestamp_millis();
    db.conn
        .execute_batch(
            "INSERT INTO avatar (id, name, owned) VALUES
         ('recent', 'Moon Dust', 1), ('exact', 'md', 1),
         ('prefix', 'MD Suit', 1), ('parent', 'Stage Kit', 1),
         ('hidden', 'MD Hidden', 0);",
        )
        .unwrap();
    let look =
        save_look_from_values(&db, "parent", "Midnight", &[("Glasses".into(), 1.0)], now).unwrap();
    let log = upsert_log_file(&db, "test.log", None, None, 0, None, true).unwrap();
    replace_sessions(
        &db,
        log,
        &[Session {
            start_ms: now - 60_000,
            end_ms: Some(now),
            end_kind: EndKind::EndOfLog,
            avatar_id: Some("recent".into()),
            name_raw: "Moon Dust".into(),
            id_source: IdSource::LoadLine,
            candidates: Vec::new(),
            worlds: Vec::new(),
        }],
    )
    .unwrap();

    let catalog = QuickCatalog::read(&db, Path::new(".")).unwrap();
    let rows = catalog.search("mD");
    let names: Vec<_> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["Moon Dust", "md", "MD Suit", "Midnight"]);
    assert_eq!(rows[3].subtitle.as_str(), "look of Stage Kit");
    let picks = catalog.search("stage kit");
    assert_eq!(picks[1].avatar_id.as_str(), "parent");
    assert_eq!(picks[1].look_id.as_str(), look.to_string());
    assert!(catalog.search("no match").is_empty());
}
