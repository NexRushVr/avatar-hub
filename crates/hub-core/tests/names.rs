use std::path::Path;

use hub_core::names::{normalize_name, AvatarNameIndex, NameMatch};

const FIRST: &str = "avtr_00000000-0000-0000-0000-000000000001";
const SECOND: &str = "avtr_00000000-0000-0000-0000-000000000002";
const THIRD: &str = "avtr_00000000-0000-0000-0000-000000000003";

fn osc_dir() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/osc"))
}

fn fixture_index() -> AvatarNameIndex {
    let mut index = AvatarNameIndex::new();
    index.load_osc_dir(osc_dir()).unwrap();
    index
}

#[test]
fn normalizes() {
    assert_eq!(normalize_name(" TS-OC-3\u{2024}5\u{2024}4 "), "TS-OC-3.5.4");
}

#[test]
fn one_match() {
    assert_eq!(
        fixture_index().lookup("TS-OC-3.5.4"),
        NameMatch::One(FIRST.into())
    );
}

#[test]
fn duplicate_names_are_many() {
    assert_eq!(
        fixture_index().lookup("Deer"),
        NameMatch::Many(vec![SECOND.into(), THIRD.into()])
    );
}

#[test]
fn bad_json_skipped() {
    let mut index = AvatarNameIndex::new();
    assert_eq!(index.load_osc_dir(osc_dir()).unwrap(), 3);
}

#[test]
fn unknown_is_none() {
    assert_eq!(fixture_index().lookup("Unknown"), NameMatch::None);
}
