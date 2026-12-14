use hub_core::db::Db;
use hub_core::looks::{looks_for, save_look_from_values};
use hub_core::osc::ParamValue;
use hub_core::snapshots::{store_params, OscAvatar};
use hub_core::switcher::{switch_and_apply, SwitchIo, SwitchOutcome};
use hub_core::Result;

const AVATAR: &str = "avtr_00000000-0000-0000-0000-000000000001";
const OTHER: &str = "avtr_00000000-0000-0000-0000-000000000002";

#[derive(Debug, PartialEq)]
enum Call {
    Current(i64),
    Change(String),
    Sleep(u64),
    Known,
    Param(String, ParamValue),
}

#[derive(Default)]
struct FakeIo {
    after_lookup: Option<Option<&'static str>>,
    change_after_sends: Option<usize>,
    now: i64,
    initial_avatar: Option<&'static str>,
    confirms_at: Option<i64>,
    reverts_at: Option<i64>,
    missed_answers: usize,
    known: Option<Vec<(String, String)>>,
    calls: Vec<Call>,
}

impl SwitchIo for FakeIo {
    fn send_change(&mut self, avatar_id: &str) -> Result<()> {
        self.calls.push(Call::Change(avatar_id.into()));
        Ok(())
    }

    fn send_param(&mut self, name: &str, v: &ParamValue) -> Result<()> {
        self.calls.push(Call::Param(name.into(), v.clone()));
        Ok(())
    }

    fn current_avatar(&mut self) -> Option<String> {
        self.calls.push(Call::Current(self.now));
        if self.missed_answers > 0 && self.calls.contains(&Call::Known) {
            self.missed_answers -= 1;
            return None;
        }
        if self.reverts_at.is_some_and(|time| self.now >= time) {
            return self.initial_avatar.map(str::to_owned);
        }
        if self.change_after_sends.is_some_and(|n| {
            self.calls
                .iter()
                .filter(|c| matches!(c, Call::Param(..)))
                .count()
                >= n
        }) {
            return Some(OTHER.into());
        }
        if self.calls.contains(&Call::Known) {
            if let Some(current) = self.after_lookup {
                return current.map(str::to_owned);
            }
        }
        if self.confirms_at.is_some_and(|time| self.now >= time) {
            Some(AVATAR.into())
        } else {
            self.initial_avatar.map(str::to_owned)
        }
    }

    fn known_params(&mut self) -> Option<Vec<(String, String)>> {
        self.calls.push(Call::Known);
        self.known.clone()
    }

    fn sleep(&mut self, ms: u64) {
        self.calls.push(Call::Sleep(ms));
        self.now += ms as i64;
    }

    fn now_ms(&mut self) -> i64 {
        self.now
    }
}

#[test]
fn switch_then_apply() {
    let db = Db::open_in_memory().unwrap();
    let look =
        save_look_from_values(&db, AVATAR, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap();
    let mut io = FakeIo {
        initial_avatar: Some(OTHER),
        confirms_at: Some(500),
        known: Some(vec![("Glasses".into(), "Bool".into())]),
        ..FakeIo::default()
    };
    assert_eq!(
        switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap(),
        SwitchOutcome::Switched {
            sent_params: 1,
            missing: vec![]
        }
    );
    assert_eq!(
        io.calls,
        [
            Call::Current(0),
            Call::Change(AVATAR.into()),
            Call::Sleep(250),
            Call::Current(250),
            Call::Sleep(250),
            Call::Current(500),
            Call::Sleep(2000),
            Call::Known,
            Call::Current(2500),
            Call::Param("Glasses".into(), ParamValue::Bool(true)),
            Call::Current(2500),
        ]
    );
}

#[test]
fn already_wearing_skips_change() {
    let db = Db::open_in_memory().unwrap();
    store_params(
        &db,
        &OscAvatar {
            id: AVATAR.into(),
            name: "Fixture".into(),
            params: vec![("Hair/Color".into(), "Int".into())],
        },
        0,
    )
    .unwrap();
    let vals = [("Hair/Color".into(), 2.5), ("Scale".into(), 0.25)];
    let look = save_look_from_values(&db, AVATAR, "Hair", &vals, 0).unwrap();
    let mut io = FakeIo {
        initial_avatar: Some(AVATAR),
        ..FakeIo::default()
    };
    assert_eq!(
        switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap(),
        SwitchOutcome::AlreadyWearing {
            sent_params: 2,
            missing: vec![]
        }
    );
    assert_eq!(
        io.calls,
        [
            Call::Current(0),
            Call::Sleep(2000),
            Call::Known,
            Call::Current(2000),
            Call::Param("Hair/Color".into(), ParamValue::Int(3)),
            Call::Param("Scale".into(), ParamValue::Float(0.25)),
            Call::Current(2000),
        ]
    );
}

#[test]
fn plain_switch_that_reverts_during_loading_is_not_a_success() {
    let db = Db::open_in_memory().unwrap();
    let mut io = FakeIo {
        initial_avatar: Some(OTHER),
        confirms_at: Some(250),
        reverts_at: Some(500),
        ..FakeIo::default()
    };
    assert_eq!(
        switch_and_apply(&mut io, &db, AVATAR, None).unwrap(),
        SwitchOutcome::NotConfirmed
    );
}

#[test]
fn not_confirmed_sends_nothing() {
    let db = Db::open_in_memory().unwrap();
    let look =
        save_look_from_values(&db, AVATAR, "Glasses", &[("Glasses".into(), 1.0)], 0).unwrap();
    let mut io = FakeIo {
        confirms_at: Some(10_250),
        ..FakeIo::default()
    };
    assert_eq!(
        switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap(),
        SwitchOutcome::NotConfirmed
    );
    assert_eq!(io.now, 10_000);
    let mut expected = vec![Call::Current(0), Call::Change(AVATAR.into())];
    for time in (250..=10_000).step_by(250) {
        expected.extend([Call::Sleep(250), Call::Current(time)]);
    }
    assert_eq!(io.calls, expected);
}

#[test]
fn missing_params_reported() {
    let db = Db::open_in_memory().unwrap();
    store_params(
        &db,
        &OscAvatar {
            id: AVATAR.into(),
            name: "Old version".into(),
            params: vec![("RemovedInt".into(), "Int".into())],
        },
        0,
    )
    .unwrap();
    let vals = [("Glasses".into(), 1.0), ("RemovedInt".into(), 3.0)];
    let look = save_look_from_values(&db, AVATAR, "Glasses", &vals, 0).unwrap();
    let before = looks_for(&db, AVATAR).unwrap();
    let mut io = FakeIo {
        initial_avatar: Some(AVATAR),
        known: Some(vec![("Glasses".into(), "Bool".into())]),
        ..FakeIo::default()
    };
    assert_eq!(
        switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap(),
        SwitchOutcome::AlreadyWearing {
            sent_params: 1,
            missing: vec!["RemovedInt".into()]
        }
    );
    assert_eq!(
        io.calls,
        [
            Call::Current(0),
            Call::Sleep(2000),
            Call::Known,
            Call::Current(2000),
            Call::Param("Glasses".into(), ParamValue::Bool(true)),
            Call::Current(2000),
        ]
    );
    assert_eq!(looks_for(&db, AVATAR).unwrap(), before);
}

#[test]
fn checks_after_lookup_and_between_batches() {
    let db = Db::open_in_memory().unwrap();
    let values: Vec<_> = (0..33).map(|n| (format!("Option{n}"), 1.0)).collect();
    let look = save_look_from_values(&db, AVATAR, "Test", &values, 0).unwrap();
    for initial_avatar in [Some(AVATAR), Some(OTHER)] {
        for current in [Some(OTHER), None] {
            let mut io = FakeIo {
                initial_avatar,
                confirms_at: Some(250),
                after_lookup: Some(current),
                ..FakeIo::default()
            };
            let outcome = switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap();
            assert!(!matches!(
                outcome,
                SwitchOutcome::Switched { .. } | SwitchOutcome::AlreadyWearing { .. }
            ));
            assert!(!io.calls.iter().any(|c| matches!(c, Call::Param(..))));
        }
    }
    let mut io = FakeIo {
        initial_avatar: Some(AVATAR),
        change_after_sends: Some(16),
        ..FakeIo::default()
    };
    let outcome = switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap();
    assert!(!matches!(outcome, SwitchOutcome::AlreadyWearing { .. }));
    assert_eq!(
        io.calls
            .iter()
            .filter(|c| matches!(c, Call::Param(..)))
            .count(),
        16
    );
}

#[test]
fn change_after_the_last_option_is_not_reported_as_success() {
    let db = Db::open_in_memory().unwrap();
    let look = save_look_from_values(
        &db,
        AVATAR,
        "Two options",
        &[("Coat".into(), 1.0), ("Hat".into(), 1.0)],
        0,
    )
    .unwrap();
    for sends in [1, 2] {
        let mut io = FakeIo {
            initial_avatar: Some(AVATAR),
            change_after_sends: Some(sends),
            ..Default::default()
        };
        assert_eq!(
            switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap(),
            SwitchOutcome::AvatarChanged
        );
    }
}

#[test]
fn one_missed_answer_does_not_refuse_a_look() {
    let db = Db::open_in_memory().unwrap();
    let look = save_look_from_values(&db, AVATAR, "Hat", &[("Hat".into(), 1.0)], 0).unwrap();
    for (missed_answers, sent) in [(1, true), (3, true), (4, false)] {
        let mut io = FakeIo {
            initial_avatar: Some(AVATAR),
            missed_answers,
            ..Default::default()
        };
        let outcome = switch_and_apply(&mut io, &db, AVATAR, Some(look)).unwrap();
        assert_eq!(outcome != SwitchOutcome::NotConfirmed, sent);
        assert_eq!(io.calls.iter().any(|c| matches!(c, Call::Param(..))), sent);
    }
}
