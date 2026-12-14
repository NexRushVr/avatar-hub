use hub_core::db::Db;
use hub_core::levels::{level, set_level, Level};

#[test]
fn level_defaults_to_standard_and_round_trips() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(level(&db).unwrap(), Level::Standard);
    for level_to_save in [Level::Minimal, Level::Standard, Level::Everything] {
        set_level(&db, level_to_save).unwrap();
        assert_eq!(level(&db).unwrap(), level_to_save);
    }
    for index in 0..=2 {
        assert_eq!(Level::from_index(index).unwrap().index(), index);
    }
    assert_eq!(Level::from_index(3), None);
}

#[test]
fn unknown_level_value_reads_as_standard() {
    let db = Db::open_in_memory().unwrap();
    db.conn
        .execute("INSERT INTO meta VALUES ('ui_level','bogus')", [])
        .unwrap();
    assert_eq!(level(&db).unwrap(), Level::Standard);
}
