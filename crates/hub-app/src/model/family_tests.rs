use chrono::DateTime;
use hub_core::db::Db;
use hub_core::family::{family_of, set_family_field};
use hub_core::placement::unplaced_avatars;

use super::family_ui::{edit_field, editor_rows, FamilyView};

#[test]
fn family_tree_model() {
    let db = Db::open_in_memory().unwrap();
    let base = "avtr_main";
    let twin = "avtr_rec";
    let clone = "avtr_clone";
    let span = |date| {
        DateTime::parse_from_rfc3339(date)
            .unwrap()
            .timestamp_millis()
    };
    for (id, name, start, end) in [
        (
            base,
            "TS-OC-3.5.4",
            "2026-12-01T12:00:00Z",
            "2026-12-02T12:00:00Z",
        ),
        (
            base,
            "TS-OC-3.6.5",
            "2026-12-03T12:00:00Z",
            "2026-12-04T12:00:00Z",
        ),
        (
            twin,
            "TS-OC-3.6.5-Rec",
            "2026-12-03T12:00:00Z",
            "2026-12-04T12:00:00Z",
        ),
        (
            clone,
            "TS-OC-3.5.4-Clone",
            "2026-12-02T12:00:00Z",
            "2026-12-02T12:00:00Z",
        ),
    ] {
        db.conn.execute(
            "INSERT INTO avatar (id, name, owned) VALUES (?1, ?2, 1) ON CONFLICT(id) DO UPDATE SET name=excluded.name",
            [id, name],
        ).unwrap();
        db.conn.execute(
            "INSERT INTO avatar_name (avatar_id, name_norm, name_raw, first_seen_ms, last_seen_ms) VALUES (?1, ?2, ?2, ?3, ?4)",
            (id, name, span(start), span(end)),
        ).unwrap();
    }
    set_family_field(&db, base, "base", Some("TS-OC-3.x")).unwrap();
    for (id, version, relation) in [
        (twin, "3.6.5", "recording twin of"),
        (clone, "3.5.4", "clone of"),
    ] {
        set_family_field(&db, id, "version", Some(version)).unwrap();
        set_family_field(&db, id, "parent_id", Some(base)).unwrap();
        set_family_field(&db, id, "relation", Some(relation)).unwrap();
    }
    db.conn
        .execute(
            "INSERT INTO meta (key, value) VALUES ('family_releases:avtr_main', ?1)",
            [r#"{"3.6.5":{"date":"2026-12-03","title":"Tracking polish"}}"#],
        )
        .unwrap();

    let view = FamilyView::read(&db, twin).unwrap();
    assert_eq!(view.title, "TS-OC-3.x base");
    let root = &view.rows[0];
    assert_eq!(root.avatar_id, base);
    let versions = view
        .rows
        .iter()
        .filter(|row| row.avatar_id == base && !row.version.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].title, "TS-OC-3.6.5");
    assert_eq!(versions[0].date, "2026-12-03 – 2026-12-04");
    assert_eq!(versions[0].detail, "Tracking polish");
    assert_eq!(versions[1].title, "TS-OC-3.5.4");
    assert_eq!(versions[1].date, "2026-12-01 – 2026-12-02");
    for (id, parent_version, relation) in
        [(twin, "3.6.5", "Recording twin"), (clone, "3.5.4", "Clone")]
    {
        let branch = view
            .rows
            .iter()
            .position(|row| row.avatar_id == id && row.version.is_empty())
            .unwrap();
        let parent = &view.rows[branch - 1];
        assert_eq!(parent.version, parent_version);
        assert_eq!(view.rows[branch].depth, parent.depth + 1);
        assert_eq!(view.rows[branch].detail, relation);
    }
    assert!(edit_field(&db, base, "parent_id", twin).is_err());
    assert!(family_of(&db, base).unwrap().unwrap().parent_id.is_none());
}

#[test]
fn edit_marks_typed() {
    let db = Db::open_in_memory().unwrap();
    let avatar = "avtr_test";
    db.conn
        .execute("INSERT INTO avatar (id, owned) VALUES (?1, 1)", [avatar])
        .unwrap();
    db.conn.execute("INSERT INTO family (avatar_id, base, project) VALUES (?1, 'Seeded base', 'Seeded project')", [avatar]).unwrap();
    let before = editor_rows(&family_of(&db, avatar).unwrap().unwrap());
    assert!(before.iter().all(|row| !row.edited));
    assert!(unplaced_avatars(&db).unwrap().is_empty());

    edit_field(&db, avatar, "base", "My base").unwrap();
    edit_field(&db, avatar, "notes", "Fits this outfit").unwrap();
    edit_field(&db, avatar, "project", "").unwrap();
    let family = family_of(&db, avatar).unwrap().unwrap();
    assert_eq!(family.typed, ["base", "notes", "project"]);
    let rows = editor_rows(&family);
    assert_eq!(
        rows.iter()
            .filter(|row| row.edited)
            .map(|row| (row.key.as_str(), row.value.as_str()))
            .collect::<Vec<_>>(),
        [
            ("base", "My base"),
            ("project", ""),
            ("notes", "Fits this outfit")
        ]
    );
    edit_field(&db, avatar, "base", "").unwrap();
    assert_eq!(
        unplaced_avatars(&db).unwrap(),
        [(avatar.into(), avatar.into())]
    );
}
