use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hub_core::audio::note_audio_path;
use hub_core::db::Db;
use hub_core::notes::{self, note_by_id};
use hub_core::paths::VrchatPaths;
use hub_core::transcribe::{InstallPlan, ModelChoice, Transcriber};
use hub_core::{Error, Result};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
use tempfile::TempPath;

#[path = "note_controller.rs"]
mod controller;
pub(super) use controller::bind_notes;
pub use controller::InitialNotes;

const MODEL_KEY: &str = "speech_model";
const MIN_RECORDING: Duration = Duration::from_millis(500);

fn playback_path(dir: &Path, id: i64, stored: Option<PathBuf>) -> Result<PathBuf> {
    let wav = note_audio_path(dir, id);
    if stored.as_ref() != Some(&wav)
        || !wav.is_file()
        || wav.canonicalize()? != note_audio_path(&dir.canonicalize()?, id)
    {
        return Err(Error::Other("The recording could not be found".into()));
    }
    Ok(wav)
}

struct NoteDraft {
    avatar_id: Option<String>,
    kind: String,
    text: String,
    at_ms: i64,
    audio: Option<Arc<TempPath>>,
}

fn finish_recording(
    data_dir: &Path,
    stop: impl FnOnce(&Path) -> Result<Duration>,
) -> Result<Option<TempPath>> {
    let folder = data_dir.join("notes-audio");
    fs::create_dir_all(&folder)?;
    let wav = tempfile::Builder::new()
        .prefix(".recording-")
        .suffix(".wav")
        .tempfile_in(folder)?
        .into_temp_path();
    Ok((stop(&wav)? >= MIN_RECORDING).then_some(wav))
}

fn save_note(
    db: &Db,
    data_dir: &Path,
    notes_root: &Path,
    vrchat: Option<&VrchatPaths>,
    draft: &NoteDraft,
) -> Result<i64> {
    if draft.text.trim().is_empty() && draft.audio.is_none() {
        return Err(Error::Other(
            "Add text or record audio to save a note".into(),
        ));
    }
    let context = match draft.avatar_id.as_deref() {
        Some(avatar) => notes::capture_context(db, vrchat, Some(avatar), draft.at_ms)?,
        None => notes::capture_general_context(vrchat, draft.at_ms)?,
    };
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let id = notes::create_note(
        db,
        draft.avatar_id.as_deref(),
        &draft.kind,
        &draft.text,
        &context,
        draft.at_ms,
    )?;
    let audio = draft.audio.as_ref().map(|_| note_audio_path(data_dir, id));
    let mut linked = false;
    let mut exported = None;
    let result = (|| {
        if let (Some(source), Some(path)) = (&draft.audio, &audio) {
            fs::hard_link(source.as_ref(), path)?;
            linked = true;
            notes::attach_audio(db, id, path)?;
        }
        exported = Some(notes::export_note_file(db, id, notes_root)?);
        tx.commit()?;
        Ok(id)
    })();
    if result.is_err() {
        if let Some(path) = audio.filter(|_| linked) {
            let _ = fs::remove_file(path);
        }
        if let Some(path) = exported {
            let _ = fs::remove_file(path);
        }
    }
    result
}

fn update_and_export(
    db: &Db,
    id: i64,
    notes_root: &Path,
    update: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    update()?;
    notes::export_note_file(db, id, notes_root)?;
    if let Err(error) = tx.commit() {
        // SQLite rolled back the update. Restore the export to match the stored note.
        let _ = notes::export_note_file(db, id, notes_root);
        return Err(error.into());
    }
    Ok(())
}

enum CopyTarget {
    Note(i64),
    Avatar(String),
}

fn copy_markdown(db: &Db, target: CopyTarget) -> Result<String> {
    match target {
        CopyTarget::Note(id) => notes::note_markdown(db, id),
        CopyTarget::Avatar(id) => notes::avatar_notes_markdown(db, &id),
    }
}

fn speech_model(db: &Db) -> Result<ModelChoice> {
    let setting: Option<String> = db
        .conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [MODEL_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(
        if setting.as_deref() == Some(ModelChoice::TinyEnQ5.filename()) {
            ModelChoice::TinyEnQ5
        } else {
            ModelChoice::BaseEnQ5
        },
    )
}

fn set_speech_model(db: &Db, choice: ModelChoice) -> Result<()> {
    db.conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [MODEL_KEY, choice.filename()],
    )?;
    Ok(())
}

struct SpeechJob {
    note_id: i64,
    wav: PathBuf,
    transcriber: Transcriber,
    install: bool,
}

struct DownloadConsent {
    plan: InstallPlan,
    job: SpeechJob,
}

impl DownloadConsent {
    fn resolve(self, approved: bool) -> Option<SpeechJob> {
        approved.then_some(self.job)
    }
}

enum Transcription {
    Ready(SpeechJob),
    Ask(DownloadConsent),
}

fn check_transcription(db: &Db, note_id: i64, transcriber: Transcriber) -> Result<Transcription> {
    let wav = note_by_id(db, note_id)?
        .audio_path
        .filter(|path| path.is_file())
        .ok_or_else(|| Error::Other("The recording could not be found".into()))?;
    let install = !transcriber.is_installed();
    let job = SpeechJob {
        note_id,
        wav,
        transcriber,
        install,
    };
    if install {
        Ok(Transcription::Ask(DownloadConsent {
            plan: job.transcriber.install_plan(),
            job,
        }))
    } else {
        Ok(Transcription::Ready(job))
    }
}

#[cfg(test)]
#[path = "note_tests.rs"]
mod tests;
