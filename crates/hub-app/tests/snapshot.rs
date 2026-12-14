use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use chrono::{Days, Local, Utc};
use hub_core::db::Db;
use hub_core::ingest::ingest_file_once;
use hub_core::names::NameMatch;
use hub_core::queries::{avatar_detail, view_counts};
use hub_core::sessions::{EndKind, IdLookup, IdSource, Session};
use hub_core::store::{replace_sessions, upsert_log_file};
use tempfile::{tempdir_in, TempDir};

const MAIN_AVATAR: &str = "avtr_00000006-0000-0000-0000-000000000000";

struct FixtureIds;

impl IdLookup for FixtureIds {
    fn live_id(&mut self, _switch_ts: i64) -> Option<String> {
        None
    }

    fn by_name(&self, _name_raw: &str) -> NameMatch {
        NameMatch::None
    }
}

fn temp_dir() -> TempDir {
    tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn snapshot(dir: &Path, selection: &[&str]) -> Duration {
    let png = dir.join("snapshot.png");
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_hub-app"))
        .arg("--data-dir")
        .arg(dir)
        .arg("--snapshot")
        .arg(&png)
        .args(["--size", "1400x820"])
        .args(selection)
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "hub-app exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(png.is_file());
    let image = image::open(png).unwrap().into_rgb8();
    assert_eq!(image.dimensions(), (1400, 820));
    assert!(image.pixels().any(|pixel| pixel != image.get_pixel(0, 0)));
    elapsed
}

#[test]
fn snapshot_fixture() {
    let dir = temp_dir();
    let db = Db::open(&dir.path().join("hub.db")).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hub-core/tests/fixtures/logs");
    let date = (Local::now().date_naive() - Days::new(1))
        .format("%Y.%m.%d")
        .to_string();
    for name in [
        "output_log_2026-12-02_06-32-33.txt",
        "output_log_2026-12-03_06-28-11.txt",
        "output_log_2026-12-03_06-46-47.txt",
    ] {
        let log = fs::read_to_string(fixtures.join(name)).unwrap();
        let path = dir.path().join(name);
        fs::write(&path, log.replace(&name[11..21].replace('-', "."), &date)).unwrap();
        ingest_file_once(
            &db,
            &path,
            &dir.path().join("archive"),
            &mut FixtureIds,
            false,
        )
        .unwrap();
    }
    assert!(avatar_detail(&db, MAIN_AVATAR, dir.path())
        .unwrap()
        .is_some());
    drop(db);
    snapshot(dir.path(), &["--select-avatar", MAIN_AVATAR]);
}

#[test]
fn first_launch_without_a_library_or_game() {
    let dir = temp_dir();
    let profile = dir.path().join("empty-profile");
    let data = dir.path().join("library");
    let png = dir.path().join("first.png");
    let output = Command::new(env!("CARGO_BIN_EXE_hub-app"))
        .env("USERPROFILE", &profile)
        .env("APPDATA", &profile)
        .env("LOCALAPPDATA", &profile)
        .arg("--data-dir")
        .arg(&data)
        .arg("--snapshot")
        .arg(&png)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(image::open(png).unwrap().width() > 0);
    assert!(data.join("hub.db").is_file());
    assert!(!profile.join("AppData/LocalLow/VRChat").exists());
    assert!(!profile.join("VRCX").exists());
    assert!(!data.join("token.bin").exists());
}

#[test]
fn snapshot_empty() {
    let dir = temp_dir();
    drop(Db::open(&dir.path().join("hub.db")).unwrap());
    snapshot(dir.path(), &[]);
}

#[test]
fn snapshot_500() {
    let dir = temp_dir();
    let db = Db::open(&dir.path().join("hub.db")).unwrap();
    let now = Utc::now().timestamp_millis();
    let log_id = upsert_log_file(&db, "synthetic.txt", None, None, 0, None, true).unwrap();
    let sessions = (0..500)
        .map(|index| {
            let end_ms = now - index * 60_000;
            Session {
                start_ms: end_ms - 60_000,
                end_ms: Some(end_ms),
                end_kind: EndKind::Switch,
                avatar_id: Some(format!("avtr_00000000-0000-0000-0000-{index:012}")),
                name_raw: format!("Light Lime Sample FT Recording Avatar 3․5․{index}"),
                id_source: IdSource::LoadLine,
                candidates: Vec::new(),
                worlds: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    replace_sessions(&db, log_id, &sessions).unwrap();
    assert_eq!(view_counts(&db).unwrap(), (500, 500, 500));
    drop(db);
    let elapsed = snapshot(dir.path(), &[]);
    assert!(
        elapsed < Duration::from_secs(3),
        "snapshot took {elapsed:?}"
    );
}
