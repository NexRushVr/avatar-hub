use hub_core::db::Db;
use hub_core::favourites::{apply, last_applied, set_slot, slot, slots, FavTarget, Watcher, PARAM};
use hub_core::looks::{delete_look, save_look_from_values};
use hub_core::osc::ParamValue;
use hub_core::snapshots::record_snapshot;
use hub_core::switcher::SwitchIo;
use hub_core::{Error, Result};

const WORN: &str = "avtr_worn";
const OTHER: &str = "avtr_other";

fn fixture_db() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.conn
        .execute(
            "INSERT INTO avatar (id, name, owned) VALUES (?1, 'Worn', 1), (?2, 'Other', 1)",
            [WORN, OTHER],
        )
        .unwrap();
    db
}

#[derive(Debug, PartialEq)]
enum Call {
    Change(String),
    Param(String, ParamValue),
}

struct FakeIo {
    current: String,
    calls: Vec<Call>,
    fail_change: bool,
    change_on_lookup: bool,
}

impl FakeIo {
    fn wearing() -> Self {
        Self {
            current: WORN.into(),
            calls: Vec::new(),
            fail_change: false,
            change_on_lookup: false,
        }
    }
}

impl SwitchIo for FakeIo {
    fn send_change(&mut self, avatar_id: &str) -> Result<()> {
        self.calls.push(Call::Change(avatar_id.into()));
        if self.fail_change {
            return Err(Error::Other("switch failed".into()));
        }
        self.current = avatar_id.into();
        Ok(())
    }

    fn send_param(&mut self, name: &str, value: &ParamValue) -> Result<()> {
        self.calls.push(Call::Param(name.into(), value.clone()));
        Ok(())
    }

    fn current_avatar(&mut self) -> Option<String> {
        Some(self.current.clone())
    }

    fn known_params(&mut self) -> Option<Vec<(String, String)>> {
        if self.change_on_lookup {
            self.current = OTHER.into();
        }
        Some(vec![("Glasses".into(), "Bool".into())])
    }

    fn sleep(&mut self, _: u64) {}

    fn now_ms(&mut self) -> i64 {
        0
    }
}

fn reset() -> Call {
    Call::Param(PARAM.into(), ParamValue::Int(0))
}

#[test]
fn slots_round_trip_and_clear() {
    let db = fixture_db();
    let look = FavTarget::Look(
        save_look_from_values(&db, WORN, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap(),
    );
    let avatar = FavTarget::Avatar(OTHER.into());
    set_slot(&db, WORN, 1, Some(&look)).unwrap();
    set_slot(&db, WORN, 8, Some(&avatar)).unwrap();
    assert_eq!(
        slots(&db, WORN).unwrap(),
        [Some(look), None, None, None, None, None, None, Some(avatar)]
    );
    assert!(slots(&db, OTHER).unwrap().iter().all(Option::is_none));
    set_slot(&db, WORN, 1, None).unwrap();
    let key_exists: bool = db
        .conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key = 'fav:avtr_worn:1')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!key_exists);
    assert!(set_slot(&db, WORN, 0, None).is_err());
    assert!(set_slot(&db, WORN, 9, None).is_err());
}

#[test]
fn dangling_targets_read_as_empty() {
    let db = fixture_db();
    let look = save_look_from_values(&db, WORN, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap();
    set_slot(&db, WORN, 1, Some(&FavTarget::Look(look))).unwrap();
    delete_look(&db, look).unwrap();
    set_slot(
        &db,
        WORN,
        2,
        Some(&FavTarget::Avatar("avtr_unknown".into())),
    )
    .unwrap();
    assert_eq!(slot(&db, WORN, 1).unwrap(), None);
    assert_eq!(slot(&db, WORN, 2).unwrap(), None);
    let mut io = FakeIo::wearing();
    assert_eq!(apply(&mut io, &db, WORN, 1).unwrap(), None);
    assert_eq!(io.calls, [reset()]);
    assert_eq!(last_applied(&db).unwrap(), None);

    let replacement =
        save_look_from_values(&db, WORN, "Replacement", &[("Glasses".into(), 1.0)], 0).unwrap();
    assert_eq!(replacement, look, "SQLite reused the deleted row ID");
    assert_eq!(slot(&db, WORN, 1).unwrap(), None);
}

#[test]
fn watcher_fires_once_per_press() {
    let mut watcher = Watcher::default();
    assert_eq!(
        [0, 3, 3, 3, 0, 3].map(|value| watcher.observe(value)),
        [None, Some(3), None, None, None, Some(3)]
    );
    assert_eq!(
        [2, 3].map(|value| watcher.observe(value)),
        [Some(2), Some(3)]
    );
    assert_eq!([0, 9, -1].map(|value| watcher.observe(value)), [None; 3]);
}

#[test]
fn avatar_change_cancels_favourite_without_reset_or_success() {
    let db = fixture_db();
    let look = save_look_from_values(&db, WORN, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap();
    set_slot(&db, WORN, 1, Some(&FavTarget::Look(look))).unwrap();
    let mut io = FakeIo::wearing();
    io.change_on_lookup = true;
    assert_eq!(
        apply(&mut io, &db, WORN, 1).unwrap_err().to_string(),
        "You changed avatar, so the look wasn't applied."
    );
    assert!(io.calls.is_empty());
    assert_eq!(last_applied(&db).unwrap(), None);
}

#[test]
fn apply_look_sends_params_then_resets() {
    let db = fixture_db();
    let look = save_look_from_values(&db, WORN, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap();
    set_slot(&db, WORN, 1, Some(&FavTarget::Look(look))).unwrap();
    let mut io = FakeIo::wearing();
    let applied = apply(&mut io, &db, WORN, 1).unwrap();
    assert_eq!(
        io.calls,
        [
            Call::Param("Glasses".into(), ParamValue::Bool(true)),
            reset()
        ]
    );
    assert_eq!(applied.as_ref().unwrap().label, "Glasses");
    assert_eq!(last_applied(&db).unwrap(), applied);
}

#[test]
fn apply_avatar_switches_with_last_used_look() {
    let db = fixture_db();
    save_look_from_values(&db, OTHER, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap();
    record_snapshot(&db, OTHER, 10, include_bytes!("fixtures/lad/a.json")).unwrap();
    set_slot(&db, WORN, 1, Some(&FavTarget::Avatar(OTHER.into()))).unwrap();
    let mut io = FakeIo::wearing();
    let applied = apply(&mut io, &db, WORN, 1).unwrap().unwrap();
    assert_eq!(
        (applied.label.as_str(), applied.avatar_id.as_str()),
        ("Other", OTHER)
    );
    let glasses = || Call::Param("Glasses".into(), ParamValue::Bool(true));
    assert_eq!(io.calls, [Call::Change(OTHER.into()), glasses(), reset()]);

    set_slot(&db, OTHER, 1, Some(&FavTarget::Avatar(OTHER.into()))).unwrap();
    io.calls.clear();
    apply(&mut io, &db, OTHER, 1).unwrap();
    assert_eq!(io.calls, [glasses(), reset()]);

    let mut io = FakeIo::wearing();
    io.fail_change = true;
    let before = last_applied(&db).unwrap();
    assert!(apply(&mut io, &db, WORN, 1).is_err());
    assert_eq!(io.calls, [Call::Change(OTHER.into())]);
    assert_eq!(last_applied(&db).unwrap(), before);
}

#[test]
fn apply_empty_slot_only_resets() {
    let db = fixture_db();
    let mut io = FakeIo::wearing();
    set_slot(&db, WORN, 1, Some(&FavTarget::Avatar(WORN.into()))).unwrap();
    let applied = apply(&mut io, &db, WORN, 1).unwrap();
    assert!(applied.is_some());
    io.calls.clear();
    assert_eq!(apply(&mut io, &db, WORN, 2).unwrap(), None);
    assert_eq!(io.calls, [reset()]);
    assert_eq!(last_applied(&db).unwrap(), applied);
}
