use std::fs;

use hub_core::db::Db;
use hub_core::looks::save_look_from_snapshot;
use hub_core::notes::{
    attach_audio, avatar_notes_markdown, capture_context, create_note, export_note_file,
    note_markdown, open_notes, set_note_status, set_transcript, update_note_text,
};
use hub_core::paths::VrchatPaths;
use hub_core::sessions::{EndKind, IdSource, Session, WorldStint};
use hub_core::snapshots::record_snapshot;
use hub_core::store::{replace_sessions, upsert_log_file};
use tempfile::tempdir_in;

const AVATAR: &str = "avtr_00000000-0000-0000-0000-000000000001";
const NOW: i64 = 1_798_804_800_000; // 2027-01-01 noon UTC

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
            name_raw: "OC Test".into(),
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
    record_snapshot(&db, AVATAR, NOW - 80, include_bytes!("fixtures/lad/a.json")).unwrap();
    save_look_from_snapshot(&db, AVATAR, "White hair", NOW - 70).unwrap();
    db
}

#[test]
fn context_privacy() {
    let db = fixture_db();
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fs::create_dir_all(dir.path().join("OSC/usr_owner/Avatars")).unwrap();
    fs::write(
        dir.path().join("output_log_2026-12-02_06-00-00.txt"),
        "older log\n",
    )
    .unwrap();
    let log = concat!(
        "2026.12.03 06:00:00 Log - [Authentication] Post ignored\n",
        "2026.12.03 06:00:01 Log - [Authentication] Performing post login checks for Owner (usr_owner)\n",
    );
    let padding: String = (0..50).map(|i| format!("padding {i}\n")).collect();
    let tail = concat!(
        "2026.12.03 06:00:02 Log - [Behaviour] Switching Owner to avatar OC Test\n",
        "2026.12.03 06:00:03 Log - [Behaviour] Switching Player4 to avatar Private Other\n",
        "2026.12.03 06:00:04 Log - [AssetBundleDownloadManager] Unpacking Avatar (x by y)\n",
        "2026.12.03 06:00:05 Log - [Behaviour] OnPlayerJoined Bob (usr_bob)\n",
        "2026.12.03 06:00:06 Log - [Behaviour] OnPlayerLeft Alice (usr_alice)\n",
        "2026.12.03 06:00:07 Log - [Behaviour] Entering Room: Test Studio\n",
    );
    fs::write(
        dir.path().join("output_log_2026-12-03_06-00-00.txt"),
        format!("{log}{padding}{tail}"),
    )
    .unwrap();
    let vrchat = VrchatPaths::discover(dir.path()).unwrap();
    let ctx = capture_context(&db, Some(&vrchat), None, NOW).unwrap();
    assert_eq!(ctx.log_tail.len(), 46);
    assert_eq!(ctx.log_tail.first().unwrap(), "padding 6");
    assert_eq!(ctx.log_tail[44], tail.lines().next().unwrap());
    assert_eq!(ctx.log_tail[45], tail.lines().last().unwrap());
    for sensitive in [
        "Player4",
        "Unpacking Avatar",
        "OnPlayerJoined",
        "OnPlayerLeft",
    ] {
        assert!(ctx.log_tail.iter().all(|line| !line.contains(sensitive)));
    }
}

#[test]
fn only_recognized_local_avatar_lines_reach_copies_and_notes() {
    use flate2::read::GzDecoder;
    use std::io::Read;

    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fs::create_dir_all(dir.path().join("OSC/usr_test/Avatars")).unwrap();
    let path = dir.path().join("output_log_2026-12-03_06-00-00.txt");
    fs::write(&path, concat!(
        "2026.12.03 06:00:00 Log - [Behaviour] Switching Tester to avatar PrivateBlue\n",
        "2026.12.03 06:00:00 Log - Loading Avatar Data:avtr_private\n",
        "2026.12.03 06:00:00 Log - [Behaviour]  Switching Player2 to avatar PrivateBlue\n",
        "2026.12.03 06:00:01 Log - post login checks for Tester (usr_test)\n",
        "2026.12.03 06:00:02 Log - [Behaviour] Switching Tester to avatar Player2 to avatar PrivateBlue\n",
        "2026.12.03 06:00:03 Log - [Behaviour]  Switching Player2 to avatar PrivateBlue\n",
        "2026.12.03 06:00:04 Log - SWITCHING\tPlayer2 TO  AvAtAr PrivateBlue\n",
        "2026.12.03 06:00:05 Log - unknown AVTR_private\n",
        "2026.12.03 06:00:06 Log - unknown AvatarPart\n",
        "  Player2\nPrivateBlue\n",
        "2026.12.03 06:00:07 Log - ordinary message\ncontinued\n",
        "2026.12.03 06:00:08 Log - [Behaviour] Switching Tester to avatar LocalGreen\n",
        "2026.12.03 06:00:09 Log - Saving Avatar Data:avtr_local\n",
    )).unwrap();
    let archive = hub_core::archive::archive_log(&path, dir.path()).unwrap();
    let mut gzip = String::new();
    GzDecoder::new(fs::File::open(archive).unwrap())
        .read_to_string(&mut gzip)
        .unwrap();
    let db = fixture_db();
    let vrchat = VrchatPaths::discover(dir.path()).unwrap();
    let ctx = capture_context(&db, Some(&vrchat), None, NOW).unwrap();
    let id = create_note(&db, None, "bug", "Test", &ctx, NOW).unwrap();
    let stored: String = db
        .conn
        .query_row("SELECT context FROM note WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .unwrap();
    let markdown = fs::read_to_string(export_note_file(&db, id, dir.path()).unwrap()).unwrap();
    for output in [gzip, stored, markdown] {
        for private in [
            "Player2",
            "PrivateBlue",
            "avtr_private",
            "AVTR_private",
            "AvatarPart",
        ] {
            assert!(!output.contains(private), "{output}");
        }
        for kept in ["ordinary message", "continued", "LocalGreen", "avtr_local"] {
            assert!(output.contains(kept), "{output}");
        }
    }
}

#[test]
fn note_roundtrip() {
    let db = fixture_db();
    let ctx = capture_context(&db, None, None, NOW).unwrap();
    assert_eq!(ctx.avatar_id.as_deref(), Some(AVATAR));
    assert_eq!(ctx.name_as_worn.as_deref(), Some("OC Test"));
    assert_eq!(ctx.world.as_deref(), Some("Test Studio"));
    assert_eq!(ctx.look_match.as_deref(), Some("White hair"));
    assert_eq!(ctx.at_ms, NOW);
    assert!(ctx.settings.contains(&("Glasses".into(), 1.0)));

    let id = create_note(&db, Some(AVATAR), "bug", "Original", &ctx, NOW).unwrap();
    let second = create_note(&db, Some(AVATAR), "idea", "Second", &ctx, NOW + 1).unwrap();
    let general_ctx = capture_context(&Db::open_in_memory().unwrap(), None, None, NOW).unwrap();
    let general = create_note(&db, None, "idea", "General", &general_ctx, NOW + 2).unwrap();
    assert!(create_note(&db, Some(AVATAR), "other", "Invalid", &ctx, NOW).is_err());
    update_note_text(&db, id, "Edited").unwrap();
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let audio = dir.path().join("notes-audio").join(format!("{id}.wav"));
    attach_audio(&db, id, &audio).unwrap();
    set_transcript(&db, id, "Voice", "base.en-q5_1").unwrap();

    let groups = open_notes(&db).unwrap();
    assert_eq!(groups[0].0, None);
    assert_eq!(groups[0].1[0].id, general);
    assert_eq!(groups[1].0.as_deref(), Some(AVATAR));
    assert_eq!(groups[1].1[0].id, second);
    let note = &groups[1].1[1];
    assert_eq!(note.id, id);
    assert_eq!(note.kind, "bug");
    assert_eq!(note.text, "Edited");
    assert_eq!(note.context, ctx);
    assert_eq!(note.audio_path.as_deref(), Some(audio.as_path()));
    assert_eq!(note.transcript.as_deref(), Some("Voice"));
    assert_eq!(note.transcript_model.as_deref(), Some("base.en-q5_1"));

    set_note_status(&db, id, true, Some("3.6.6")).unwrap();
    assert_eq!(open_notes(&db).unwrap()[1].1.len(), 1);
    assert!(note_markdown(&db, id).unwrap().contains("3.6.6"));
    assert!(!avatar_notes_markdown(&db, AVATAR)
        .unwrap()
        .contains("Edited"));
    set_note_status(&db, id, false, None).unwrap();
    assert_eq!(open_notes(&db).unwrap()[1].1.len(), 2);
}

#[test]
fn recording_paths_are_private_in_exports_and_copies() {
    let db = fixture_db();
    let ctx = capture_context(&db, None, Some(AVATAR), NOW).unwrap();
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let id = create_note(&db, Some(AVATAR), "bug", "Test", &ctx, NOW).unwrap();
    let previous = std::path::Path::new("X:").join(r"\Users\usr_x\notes-audio\test.wav");
    attach_audio(&db, id, &previous).unwrap();
    let exported = note_markdown(&db, id).unwrap();
    assert!(!exported.contains("usr_x"));
    assert!(exported.contains(r"%USERPROFILE%\notes-audio\test.wav"));
    let folder = previous.ancestors().nth(2).unwrap().display().to_string();
    for path in [
        folder.clone(),
        previous.display().to_string().replace('\\', r"\\"),
        previous.display().to_string().replace('\\', "/"),
        std::env::var("USERPROFILE").unwrap(),
        std::env::var("LOCALAPPDATA").unwrap().replace('\\', r"\\"),
    ] {
        for text in [
            path.clone(),
            format!("see \"{path}\" please"),
            format!("{path}\nnext"),
        ] {
            let id = create_note(&db, Some(AVATAR), "bug", &text, &ctx, NOW).unwrap();
            let shared = note_markdown(&db, id).unwrap();
            assert!(!shared.contains(&path), "{shared}");
            assert!(!shared.contains("usr_x"), "{shared}");
            assert!(shared.contains("%USERPROFILE%") || shared.contains("%LOCALAPPDATA%"));
        }
    }
    for (key, prefix) in [
        ("LOCALAPPDATA", "%LOCALAPPDATA%"),
        ("USERPROFILE", "%USERPROFILE%"),
    ] {
        let folder = std::path::PathBuf::from(std::env::var_os(key).unwrap());
        let path = folder.join("avatar-hub/notes-audio/test.wav");
        attach_audio(&db, id, &path).unwrap();
        for text in [
            note_markdown(&db, id).unwrap(),
            avatar_notes_markdown(&db, AVATAR).unwrap(),
            hub_core::diff::ai_bundle_markdown(&db, AVATAR).unwrap(),
            fs::read_to_string(export_note_file(&db, id, dir.path()).unwrap()).unwrap(),
        ] {
            assert!(text.contains(prefix));
            assert!(text.contains("test.wav"));
            assert!(!text.contains(folder.to_string_lossy().as_ref()));
        }
        assert_eq!(
            hub_core::notes::note_by_id(&db, id).unwrap().audio_path,
            Some(path)
        );
    }
}

#[test]
fn markdown_has_context() {
    let db = fixture_db();
    let mut ctx = capture_context(&db, None, Some(AVATAR), NOW).unwrap();
    ctx.log_tail.push("Entering Room: Test Studio".into());
    let id = create_note(&db, Some(AVATAR), "bug", "Fix sleeves", &ctx, NOW).unwrap();
    attach_audio(&db, id, std::path::Path::new("notes-audio/1.wav")).unwrap();
    set_transcript(&db, id, "Clips when I wave", "base.en-q5_1").unwrap();
    let markdown = note_markdown(&db, id).unwrap();
    for snippet in [
        AVATAR,
        "OC Test",
        "Test Studio",
        "2027-01-01",
        "White hair",
        "Glasses",
        "Entering Room: Test Studio",
        "Fix sleeves",
        "Clips when I wave",
        "notes-audio/1.wav",
    ] {
        assert!(
            markdown.contains(snippet),
            "missing {snippet:?} in {markdown}"
        );
    }
    assert!(avatar_notes_markdown(&db, AVATAR)
        .unwrap()
        .contains("Fix sleeves"));
}

#[test]
fn export_path_and_overwrite() {
    let db = fixture_db();
    let ctx = capture_context(&db, None, None, NOW).unwrap();
    let id = create_note(&db, Some(AVATAR), "bug", "Original", &ctx, NOW).unwrap();
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let root = dir.path().join("notes");
    let output = export_note_file(&db, id, &root).unwrap();
    assert_eq!(
        output,
        root.join("OC Test").join(format!("2027-01-01-{id}.md"))
    );
    assert!(fs::read_to_string(&output).unwrap().contains("Original"));
    update_note_text(&db, id, "Revised").unwrap();
    assert_eq!(export_note_file(&db, id, &root).unwrap(), output);
    let text = fs::read_to_string(&output).unwrap();
    assert!(text.contains("Revised"));
    assert!(!text.contains("Original"));
}

#[test]
fn context_drops_notifications_and_other_user_ids() {
    let db = fixture_db();
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    fs::create_dir_all(dir.path().join("OSC/usr_owner/Avatars")).unwrap();
    let log = concat!(
        "2026.12.03 06:00:01 Log - [Authentication] Performing post login checks for Owner (usr_owner)\n",
        "2026.12.03 06:00:02 Log - Received Notification: <Notification from username:Friend, sender user id:usr_friend>\n",
        "2026.12.03 06:00:03 Log - [Behaviour] Destination fetching: wrld_x:1~private(usr_someone)~region(us)\n",
        "2026.12.03 06:00:04 Log - [Behaviour] Joining wrld_x:1~private(usr_owner)~region(us)\n",
    );
    fs::write(dir.path().join("output_log_2026-12-03_06-00-00.txt"), log).unwrap();
    let vrchat = VrchatPaths::discover(dir.path()).unwrap();
    let ctx = capture_context(&db, Some(&vrchat), None, NOW).unwrap();
    for sensitive in ["Friend", "usr_friend", "usr_someone"] {
        assert!(
            ctx.log_tail.iter().all(|line| !line.contains(sensitive)),
            "{sensitive}"
        );
    }
    assert!(ctx
        .log_tail
        .iter()
        .any(|line| line.contains("Joining wrld_x")));
}
