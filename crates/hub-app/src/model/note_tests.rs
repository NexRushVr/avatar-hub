use std::fs;
use std::path::Path;
use std::time::Duration;

use hub_core::audio::{note_audio_path, write_wav_16k};
use hub_core::db::Db;
use hub_core::notes::{export_note_file, note_by_id, open_notes, set_transcript};
use hub_core::sessions::{EndKind, IdSource, Session, WorldStint};
use hub_core::store::{replace_sessions, upsert_log_file};
use hub_core::transcribe::{DownloadSource, ModelChoice, Transcriber};

use super::{
    check_transcription, copy_markdown, finish_recording, save_note, CopyTarget, NoteDraft,
    Transcription,
};

const AVATAR: &str = "avtr_test";
const NOW: i64 = 1_798_804_800_000;

#[test]
fn playback_only_accepts_the_notes_own_wav() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let wav = note_audio_path(root, 1);
    fs::create_dir_all(wav.parent().unwrap()).unwrap();
    fs::write(&wav, b"test").unwrap();
    assert!(super::playback_path(root, 1, Some(wav.clone())).is_ok());
    for other in [
        root.join("1.wav"),
        wav.with_extension("exe"),
        note_audio_path(root, 2),
    ] {
        fs::write(&other, b"test").unwrap();
        assert!(super::playback_path(root, 1, Some(other)).is_err());
    }
    assert!(super::playback_path(root, 1, None).is_err());
}

fn fixture_db() -> Db {
    let db = Db::open_in_memory().unwrap();
    let log = upsert_log_file(&db, "output_log_fixture.txt", None, None, 0, None, false).unwrap();
    replace_sessions(
        &db,
        log,
        &[Session {
            start_ms: NOW - 100,
            end_ms: None,
            end_kind: EndKind::Open,
            avatar_id: Some(AVATAR.into()),
            name_raw: "Test Avatar".into(),
            id_source: IdSource::LoadLine,
            candidates: vec![],
            worlds: vec![WorldStint {
                start_ms: NOW - 90,
                end_ms: None,
                world_id: Some("wrld_test".into()),
                world_name: Some("Test Studio".into()),
            }],
        }],
    )
    .unwrap();
    db
}

fn draft(kind: &str, text: &str, at_ms: i64) -> NoteDraft {
    NoteDraft {
        avatar_id: Some(AVATAR.into()),
        kind: kind.into(),
        text: text.into(),
        at_ms,
        audio: None,
    }
}

fn fake_recording(dir: &Path, samples: usize) -> Option<tempfile::TempPath> {
    finish_recording(dir, |path| {
        write_wav_16k(path, &vec![0; samples])?;
        Ok(Duration::from_secs_f64(samples as f64 / 16_000.0))
    })
    .unwrap()
}

#[test]
fn refusing_download_changes_nothing() {
    let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let root = dir.path().join("exports");
    let mut entry = draft("bug", "Check the sleeves", NOW);
    entry.audio = fake_recording(dir.path(), 8_000).map(Into::into);
    let db = fixture_db();
    let id = save_note(&db, dir.path(), &root, None, &entry).unwrap();
    let before = note_by_id(&db, id).unwrap();
    let wav = before.audio_path.as_ref().unwrap();
    let bytes = fs::read(wav).unwrap();
    let export = root.join("Test Avatar").join(format!("2027-01-01-{id}.md"));
    let md = fs::read(&export).unwrap();
    let source = |file| DownloadSource {
        url: format!("http://127.0.0.1:1/{file}"),
        size: 1_000_000,
        sha256: String::new(),
    };
    let check = || {
        check_transcription(
            &db,
            id,
            Transcriber::with_sources(
                dir.path(),
                ModelChoice::BaseEnQ5,
                source("binary"),
                source("model"),
            ),
        )
        .unwrap()
    };
    let Transcription::Ask(consent) = check() else {
        panic!("download must ask first")
    };
    assert_eq!(consent.plan.items.len(), 2);
    assert!(consent.resolve(false).is_none());
    assert!(!dir.path().join("models").exists());
    assert_eq!(fs::read(wav).unwrap(), bytes);
    assert_eq!(fs::read(export).unwrap(), md);
    assert_eq!(note_by_id(&db, id).unwrap(), before);
    assert!(
        matches!(check(), Transcription::Ask(_)),
        "Transcribe remains available"
    );
}

#[test]
fn note_saved_and_exported() {
    let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let root = dir.path().join("exports");
    let db = fixture_db();
    assert!(fake_recording(dir.path(), 7_999).is_none());
    let mut entry = draft("idea", "Add a toggle\nfor the sleeves", NOW);
    entry.audio = Some(fake_recording(dir.path(), 8_000).unwrap().into());
    let id = save_note(&db, dir.path(), &root, None, &entry).unwrap();
    let note = note_by_id(&db, id).unwrap();
    assert_eq!(note.kind, "idea");
    assert_eq!(note.text, entry.text);
    assert_eq!(note.context.avatar_id.as_deref(), Some(AVATAR));
    assert_eq!(note.context.name_as_worn.as_deref(), Some("Test Avatar"));
    assert_eq!(note.context.world.as_deref(), Some("Test Studio"));
    let wav = note_audio_path(dir.path(), id);
    assert_eq!(note.audio_path.as_deref(), Some(wav.as_path()));
    assert_eq!(&fs::read(&wav).unwrap()[..4], b"RIFF");
    assert_eq!(open_notes(&db).unwrap()[0].1[0].id, id);
    let md =
        fs::read_to_string(root.join("Test Avatar").join(format!("2027-01-01-{id}.md"))).unwrap();
    for snippet in [
        "Test Avatar",
        "Test Studio",
        &entry.text,
        &format!(r"notes-audio\{id}.wav"),
    ] {
        assert!(md.contains(snippet), "missing {snippet:?}");
    }
}

#[test]
fn copy_for_ai_text() {
    let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let root = dir.path().join("exports");
    let db = fixture_db();
    let mut entry = draft("bug", "Fix the sleeves", NOW);
    entry.audio = fake_recording(dir.path(), 8_000).map(Into::into);
    let id = save_note(&db, dir.path(), &root, None, &entry).unwrap();
    set_transcript(&db, id, "Clips when I wave", "ggml-base.en-q5_1.bin").unwrap();
    let one = copy_markdown(&db, CopyTarget::Note(id)).unwrap();
    for snippet in [
        AVATAR,
        "Test Avatar",
        "Test Studio",
        "Fix the sleeves",
        "Clips when I wave",
        "Audio:",
    ] {
        assert!(one.contains(snippet), "missing {snippet:?}");
    }
    assert_eq!(
        fs::read_to_string(export_note_file(&db, id, &root).unwrap()).unwrap(),
        one
    );
    save_note(
        &db,
        dir.path(),
        &root,
        None,
        &draft("idea", "New toggle", NOW + 1),
    )
    .unwrap();
    let all = copy_markdown(&db, CopyTarget::Avatar(AVATAR.into())).unwrap();
    assert!(all.starts_with("# idea"));
    assert!(all.contains("New toggle"));
    assert!(all.ends_with(&one));
}
