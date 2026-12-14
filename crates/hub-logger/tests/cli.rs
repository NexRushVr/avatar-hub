use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use hub_core::db::Db;

const USER_ID: &str = "usr_00000013-0000-0000-0000-000000000000";

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    data: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        Self {
            root: temp.path().join("VRChat"),
            data: temp.path().join("data"),
            _temp: temp,
        }
    }

    fn populate(&self) {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hub-core/tests/fixtures");
        let osc = self.root.join("OSC").join(USER_ID).join("Avatars");
        let lad = self.root.join("LocalAvatarData").join(USER_ID);
        fs::create_dir_all(&osc).unwrap();
        fs::create_dir_all(&lad).unwrap();
        for (source, target) in [("logs", &self.root), ("osc", &osc)] {
            for entry in fs::read_dir(fixtures.join(source)).unwrap() {
                let entry = entry.unwrap();
                fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
            }
        }
        fs::copy(
            fixtures.join("lad/a.json"),
            lad.join("avtr_00000000-0000-0000-0000-000000000001"),
        )
        .unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_hub-logger"))
            .args(args)
            .arg("--data-dir")
            .arg(&self.data)
            .arg("--vrchat-dir")
            .arg(&self.root)
            .output()
            .unwrap()
    }

    fn once(&self) {
        let output = self.run(&["once"]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn once_on_fixtures() {
    let fixture = Fixture::new();
    fixture.populate();
    fixture.once();

    let db = Db::open(&fixture.data.join("hub.db")).unwrap();
    let (sessions, snapshots): (i64, i64) = db
        .conn
        .query_row(
            "SELECT (SELECT count(*) FROM session), (SELECT count(*) FROM settings_snapshot)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((sessions, snapshots), (15, 1));
}

#[test]
fn once_missing_root() {
    let fixture = Fixture::new();
    let output = fixture.run(&["once"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("VRChat folder not found"));
}

#[test]
fn report_lists_day() {
    let fixture = Fixture::new();
    fixture.populate();
    fixture.once();

    let output = fixture.run(&["report", "--day", "2026-12-03"]);
    assert_eq!(output.status.code(), Some(0));
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains("Light Lime Sample FT"));
    assert!(report.contains("TS-OC-3.5.4"));
}
