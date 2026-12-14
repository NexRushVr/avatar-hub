use std::path::Path;

use hub_core::db::Db;
use hub_core::folders::{
    add_item, children, create_folder, delete_folder, folder_contents, move_folder, remove_item,
    unsorted_avatars, update_folder, Cond, ItemRef, Rule,
};
use hub_core::looks::{looks_for, save_look_from_values};
use hub_core::queries::{avatars, view_counts, AvatarView};
use hub_core::snapshots::{parse_osc_avatar_file, store_params};
use rusqlite::params;
use tempfile::tempdir_in;

const OC: &str = "avtr_00000000-0000-0000-0000-000000000001";
const DEER: &str = "avtr_00000000-0000-0000-0000-000000000002";
const NOW: i64 = 1_000_000;

fn fixture_db() -> Db {
    let db = Db::open_in_memory().unwrap();
    for raw in [
        include_bytes!("fixtures/osc/avtr_00000000-0000-0000-0000-000000000001.json").as_slice(),
        include_bytes!("fixtures/osc/avtr_00000000-0000-0000-0000-000000000002.json").as_slice(),
    ] {
        let avatar = parse_osc_avatar_file(raw).unwrap();
        db.conn
            .execute(
                "INSERT INTO avatar (id, name, owned) VALUES (?1, ?2, 1)",
                params![avatar.id, avatar.name],
            )
            .unwrap();
        store_params(&db, &avatar, NOW).unwrap();
    }
    db
}

fn oc_rule() -> Rule {
    Rule {
        all: vec![Cond::NameStartsWith {
            text: "TS-OC".into(),
        }],
    }
}

fn ruled_folder(db: &Db) -> i64 {
    let folder = create_folder(db, None, "OC").unwrap();
    update_folder(db, folder, None, None, None, Some(Some(&oc_rule()))).unwrap();
    folder
}

#[test]
fn create_and_nest() {
    let db = fixture_db();
    let root = create_folder(&db, None, "TesterOC").unwrap();
    let white = create_folder(&db, Some(root), "White hair").unwrap();
    let black = create_folder(&db, Some(root), "Black hair").unwrap();
    assert_eq!(children(&db, None).unwrap()[0].name, "TesterOC");
    let nested = children(&db, Some(root)).unwrap();
    assert_eq!(
        (nested[0].id, nested[0].name.as_str()),
        (black, "Black hair")
    );
    assert_eq!(
        (nested[1].id, nested[1].name.as_str()),
        (white, "White hair")
    );
    assert!(nested.iter().all(|folder| folder.parent_id == Some(root)));
    move_folder(&db, white, Some(root), -1).unwrap();
    assert_eq!(children(&db, Some(root)).unwrap()[0].id, white);
}

#[test]
fn rule_fills() {
    let db = fixture_db();
    let folder = ruled_folder(&db);
    assert_eq!(
        folder_contents(&db, folder, NOW).unwrap(),
        vec![ItemRef::Avatar(OC.into())]
    );
}

#[test]
fn hand_add_survives_rule() {
    let db = fixture_db();
    let folder = ruled_folder(&db);
    let deer = ItemRef::Avatar(DEER.into());
    add_item(&db, folder, &deer).unwrap();
    let contents = folder_contents(&db, folder, NOW).unwrap();
    assert_eq!(contents.len(), 2);
    assert!(contents.contains(&deer));
    assert!(contents.contains(&ItemRef::Avatar(OC.into())));
    remove_item(&db, folder, &deer).unwrap();
    assert_eq!(folder_contents(&db, folder, NOW).unwrap().len(), 1);
}

#[test]
fn remove_rule_match_excludes() {
    let db = fixture_db();
    let folder = ruled_folder(&db);
    let oc = ItemRef::Avatar(OC.into());
    remove_item(&db, folder, &oc).unwrap();
    assert!(folder_contents(&db, folder, NOW).unwrap().is_empty());
    let excluded: bool = db
        .conn
        .query_row(
            "SELECT excluded FROM folder_item WHERE folder_id = ?1 AND ref_id = ?2",
            params![folder, OC],
            |row| row.get(0),
        )
        .unwrap();
    assert!(excluded);
    add_item(&db, folder, &oc).unwrap();
    assert_eq!(folder_contents(&db, folder, NOW).unwrap(), vec![oc]);
}

#[test]
fn cycle_refused() {
    let db = fixture_db();
    let root = create_folder(&db, None, "root").unwrap();
    let child = create_folder(&db, Some(root), "child").unwrap();
    let grandchild = create_folder(&db, Some(child), "grandchild").unwrap();
    assert!(move_folder(&db, root, Some(grandchild), 0).is_err());
    assert!(move_folder(&db, root, Some(root), 0).is_err());
    assert_eq!(children(&db, None).unwrap()[0].id, root);
    assert_eq!(children(&db, Some(child)).unwrap()[0].id, grandchild);
}

#[test]
fn ten_deep() {
    let db = fixture_db();
    let root = create_folder(&db, None, "1").unwrap();
    let mut leaf = root;
    for depth in 2..=10 {
        let next = create_folder(&db, Some(leaf), &depth.to_string()).unwrap();
        assert_eq!(children(&db, Some(leaf)).unwrap()[0].id, next);
        leaf = next;
    }
    let item = ItemRef::Avatar(OC.into());
    add_item(&db, leaf, &item).unwrap();
    add_item(&db, root, &item).unwrap();
    assert_eq!(folder_contents(&db, root, NOW).unwrap(), vec![item]);
}

#[test]
fn delete_needs_flag() {
    let db = fixture_db();
    let root = create_folder(&db, None, "root").unwrap();
    let child = create_folder(&db, Some(root), "child").unwrap();
    let item = ItemRef::Avatar(OC.into());
    add_item(&db, child, &item).unwrap();
    assert!(delete_folder(&db, root, false).is_err());
    assert_eq!(folder_contents(&db, root, NOW).unwrap(), vec![item]);
    delete_folder(&db, root, true).unwrap();
    assert!(children(&db, None).unwrap().is_empty());
    assert!(children(&db, Some(root)).unwrap().is_empty());
    let items: i64 = db
        .conn
        .query_row("SELECT count(*) FROM folder_item", [], |row| row.get(0))
        .unwrap();
    assert_eq!(items, 0);
}

#[test]
fn delete_subtree_preserves_avatars_looks_and_other_folders() {
    let db = fixture_db();
    let root = create_folder(&db, None, "Parent").unwrap();
    let child = create_folder(&db, Some(root), "Child").unwrap();
    let keep = create_folder(&db, None, "Keep").unwrap();
    let avatar = ItemRef::Avatar(OC.into());
    let other = ItemRef::Avatar(DEER.into());
    let look =
        save_look_from_values(&db, OC, "Keep this look", &[("Glasses".into(), 1.0)], NOW).unwrap();
    add_item(&db, root, &ItemRef::Look(look)).unwrap();
    add_item(&db, child, &avatar).unwrap();
    add_item(&db, keep, &other).unwrap();

    assert!(delete_folder(&db, root, false).is_err());
    assert_eq!(
        folder_contents(&db, root, NOW).unwrap(),
        vec![ItemRef::Look(look), avatar]
    );
    delete_folder(&db, root, true).unwrap();
    assert!(folder_contents(&db, root, NOW).unwrap().is_empty());
    assert_eq!(
        children(&db, None)
            .unwrap()
            .iter()
            .map(|f| f.id)
            .collect::<Vec<_>>(),
        vec![keep]
    );
    assert_eq!(unsorted_avatars(&db, NOW).unwrap(), vec![OC]);
    assert_eq!(looks_for(&db, OC).unwrap()[0].id, look);
    assert_eq!(folder_contents(&db, keep, NOW).unwrap(), vec![other]);
}

#[test]
fn unsorted_shrinks_when_filed() {
    let db = fixture_db();
    assert_eq!(unsorted_avatars(&db, NOW).unwrap(), vec![OC, DEER]);
    let folder = ruled_folder(&db);
    assert_eq!(unsorted_avatars(&db, NOW).unwrap(), vec![DEER]);
    let cards = avatars(&db, AvatarView::Unsorted, Path::new("")).unwrap();
    assert_eq!(
        cards
            .iter()
            .map(|card| card.id.as_str())
            .collect::<Vec<_>>(),
        vec![DEER]
    );
    assert_eq!(view_counts(&db).unwrap().2, 1);
    add_item(&db, folder, &ItemRef::Avatar(DEER.into())).unwrap();
    assert!(unsorted_avatars(&db, NOW).unwrap().is_empty());
    assert!(avatars(&db, AvatarView::Unsorted, Path::new(""))
        .unwrap()
        .is_empty());
}

#[test]
fn rule_json_roundtrip() {
    let rule = Rule {
        all: vec![
            Cond::NameContains { text: "OC".into() },
            Cond::NameStartsWith { text: "TS".into() },
            Cond::Family {
                field: "version".into(),
                equals: "3.5.4".into(),
            },
            Cond::WornWithinDays { days: 7 },
            Cond::NeverWorn,
            Cond::HasLookNamed {
                text: "White hair".into(),
            },
        ],
    };
    let json = serde_json::to_value(&rule).unwrap();
    assert_eq!(json["all"][3]["kind"], "worn_within_days");
    assert_eq!(serde_json::from_value::<Rule>(json).unwrap(), rule);
    let db = fixture_db();
    let id = create_folder(&db, None, "Rules").unwrap();
    update_folder(&db, id, None, None, None, Some(Some(&rule))).unwrap();
    assert_eq!(children(&db, None).unwrap()[0].rule.as_ref(), Some(&rule));
}

#[test]
#[ignore = "set AVATAR_HUB_V1_COPY to a prepared, standalone v1 database copy"]
fn migration_on_real_copy() {
    let source =
        std::env::var_os("AVATAR_HUB_V1_COPY").expect("provide a prepared v1 database copy");
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("hub.db");
    std::fs::copy(source, &path).unwrap();
    let counts = |db: &Db| {
        db.conn
            .query_row(
                "SELECT (SELECT count(*) FROM session), (SELECT count(*) FROM avatar)",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap()
    };
    let before = Db::open_read_only(&path).unwrap();
    assert_eq!(before.schema_version().unwrap(), 1);
    let expected = counts(&before);
    drop(before);

    let after = Db::open(&path).unwrap();
    assert_eq!(after.schema_version().unwrap(), 4);
    assert_eq!(counts(&after), expected);
}
