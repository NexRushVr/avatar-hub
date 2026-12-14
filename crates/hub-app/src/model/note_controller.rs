use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

use chrono::Utc;
use hub_core::audio::Recorder;
use hub_core::db::Db;
use hub_core::levels::Level;
use hub_core::names::normalize_name;
use hub_core::notes::{self, NoteRow};
use hub_core::paths::{default_data_dir, default_vrchat_root, VrchatPaths};
use hub_core::queries;
use hub_core::Result;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{
    check_transcription, copy_markdown, finish_recording, save_note, set_speech_model,
    speech_model, update_and_export, CopyTarget, DownloadConsent, ModelChoice, NoteDraft,
    SpeechJob, Transcriber, Transcription,
};
use crate::model::{local_time, report_error, ui_level};
use crate::note_platform;
use crate::worker::{Job, Worker};
use crate::{AppWindow, NoteCard, NoteGroupView, Notes, NotesPage, ToastKind};

#[derive(Default)]
struct DraftState {
    avatar_id: Option<String>,
    audio: Option<Arc<tempfile::TempPath>>,
    stop: Option<mpsc::Sender<()>>,
}

struct NotesController {
    worker: Worker,
    data_dir: PathBuf,
    export_dir: PathBuf,
    draft: Mutex<DraftState>,
    consent: Mutex<Option<DownloadConsent>>,
}

type Groups = Vec<(Option<String>, String, Vec<NoteRow>)>;

pub enum InitialNotes {
    None,
    Current,
    Selection,
    List,
}

pub(in crate::model) fn bind_notes(
    app: &AppWindow,
    db: &Db,
    data_dir: &Path,
    initial: InitialNotes,
) -> Result<()> {
    let export_dir = if data_dir == std::path::absolute(default_data_dir())? {
        notes::default_notes_root()
    } else {
        data_dir.join("notes")
    };
    let controller = Arc::new(NotesController {
        worker: Worker::spawn(data_dir.join("hub.db"), data_dir.to_owned()),
        data_dir: data_dir.to_owned(),
        export_dir,
        draft: Mutex::default(),
        consent: Mutex::default(),
    });
    let ui = app.global::<Notes>();
    ui.set_count(note_count(db)?);
    ui.set_model_index(i32::from(speech_model(db)? == ModelChoice::TinyEnQ5));

    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_mark(move || {
        if let Some(app) = weak.upgrade() {
            let avatar = app.get_avatar_info().card;
            if !avatar.id.is_empty() {
                state.open_draft(&app, Some(avatar.id.to_string()), avatar.name);
            }
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_mark_current(move || {
        if let Some(app) = weak.upgrade().filter(notes_visible) {
            state.run(
                &app,
                Box::new(|db, _| queries::now_wearing(db)),
                |state, app, result| match result {
                    _ if !notes_visible(&app) => (),
                    Ok(wearing) => {
                        let (id, name) = wearing.map_or((None, "General note".into()), |w| {
                            (w.avatar_id, w.name.into())
                        });
                        state.open_draft(&app, id, name);
                    }
                    Err(error) => app.invoke_show_toast(error.to_string().into(), ToastKind::Error),
                },
            );
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_record(move |pressed| {
        if let Some(app) = weak.upgrade() {
            state.record(&app, pressed);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_discard_audio(move || {
        if let Some(app) = weak.upgrade().filter(voice_visible) {
            state.draft.lock().unwrap().audio = None;
            app.global::<Notes>().set_has_audio(false);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_save(move |kind, text| {
        if let Some(app) = weak.upgrade() {
            state.save(&app, kind, text);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_close(move || {
        if let Some(app) = weak.upgrade() {
            state.close(&app);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_open_list(move || {
        if let Some(app) = weak.upgrade().filter(notes_visible) {
            let ui = app.global::<Notes>();
            if ui.get_page() == NotesPage::Closed {
                ui.set_notice("".into());
                ui.set_search("".into());
                ui.set_groups(ModelRc::default());
                ui.set_page(NotesPage::List);
                state.refresh(&app);
            }
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_search_changed(move || {
        if let Some(app) = weak.upgrade() {
            state.refresh(&app);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_play(move |id| {
        if let Some(app) = weak.upgrade().filter(voice_visible) {
            let dir = state.data_dir.clone();
            state.act(&app, &id, "play", move |db, id| {
                let path = super::playback_path(&dir, id, notes::note_by_id(db, id)?.audio_path)?;
                note_platform::play_wav(&path)
            });
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_copy(move |id, all| {
        if let Some(app) = weak.upgrade() {
            state.copy(&app, id, all);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_transcribe(move |id| {
        if let Some(app) = weak.upgrade().filter(voice_visible) {
            state.transcribe(&app, id);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_approve_download(move |approved| {
        if let Some(app) = weak.upgrade().filter(voice_visible) {
            state.approve(&app, approved);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_finish_edit(move |id, value, transcript| {
        if let Some(app) = weak
            .upgrade()
            .filter(|app| !transcript || voice_visible(app))
        {
            state.finish_edit(&app, &id, value, transcript);
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_change_model(move |index| {
        if let Some(app) = weak.upgrade().filter(voice_visible) {
            let ui = app.global::<Notes>();
            if ui.get_model_busy() {
                return;
            }
            ui.set_model_busy(true);
            let choice = if index == 1 {
                ModelChoice::TinyEnQ5
            } else {
                ModelChoice::BaseEnQ5
            };
            state.run(
                &app,
                Box::new(move |db, _| set_speech_model(db, choice)),
                move |_, app, result| {
                    let ui = app.global::<Notes>();
                    ui.set_model_busy(false);
                    match result {
                        Ok(()) => ui.set_model_index(index),
                        Err(error) if voice_visible(&app) => {
                            app.invoke_show_toast(error.to_string().into(), ToastKind::Error)
                        }
                        Err(error) => report_error(&error),
                    }
                },
            );
        }
    });
    let weak = app.as_weak();
    let state = controller.clone();
    ui.on_hide_features(move || {
        if let Some(app) = weak.upgrade() {
            state.hide_features(&app);
        }
    });
    if !notes_visible(app) {
        return Ok(());
    }
    match initial {
        InitialNotes::None => (),
        InitialNotes::Current => {
            let (id, name) = queries::now_wearing(db)?.map_or((None, "General note".into()), |w| {
                (w.avatar_id, w.name.into())
            });
            controller.open_draft(app, id, name);
        }
        InitialNotes::Selection => ui.invoke_mark(),
        InitialNotes::List => {
            show_groups(&ui, note_count(db)?, read_groups(db, data_dir, "")?);
            ui.set_page(NotesPage::List);
        }
    }
    Ok(())
}

impl NotesController {
    fn run<T: Send + 'static>(
        self: &Arc<Self>,
        app: &AppWindow,
        job: Job<T>,
        done: impl FnOnce(&Arc<Self>, AppWindow, Result<T>) + Send + 'static,
    ) {
        let weak = app.as_weak();
        let state = self.clone();
        self.worker.run(job, move |result| {
            let _ = weak.upgrade_in_event_loop(move |app| done(&state, app, result));
        });
    }

    fn open_draft(&self, app: &AppWindow, avatar_id: Option<String>, name: SharedString) {
        let ui = app.global::<Notes>();
        if !notes_visible(app)
            || !matches!(ui.get_page(), NotesPage::Closed | NotesPage::List)
            || ui.get_busy()
        {
            return;
        }
        *self.draft.lock().unwrap() = DraftState {
            avatar_id,
            ..DraftState::default()
        };
        ui.set_avatar_name(name);
        ui.set_has_audio(false);
        ui.set_notice("".into());
        ui.set_page(NotesPage::Draft);
    }

    fn close(&self, app: &AppWindow) {
        let ui = app.global::<Notes>();
        if ui.get_busy() || ui.get_recording() || ui.get_record_finishing() {
            return;
        }
        match ui.get_page() {
            NotesPage::Consent => {
                self.consent.lock().unwrap().take();
                ui.set_page(NotesPage::List);
            }
            NotesPage::Edit => ui.set_page(NotesPage::List),
            _ => {
                *self.draft.lock().unwrap() = DraftState::default();
                ui.set_page(NotesPage::Closed);
            }
        }
    }

    fn hide_features(&self, app: &AppWindow) {
        if voice_visible(app) {
            return;
        }
        let ui = app.global::<Notes>();
        if self.draft.lock().unwrap().stop.take().is_some() {
            ui.set_recording(false);
            ui.set_record_finishing(true);
        }
        if ui.get_page() == NotesPage::Consent
            || (ui.get_page() == NotesPage::Edit && ui.get_editing_transcript())
        {
            self.consent.lock().unwrap().take();
            ui.set_page(NotesPage::List);
        }
        if ui.get_busy_action() == "transcribe" {
            ui.set_notice("".into());
        }
    }

    fn record(self: &Arc<Self>, app: &AppWindow, pressed: bool) {
        let ui = app.global::<Notes>();
        if !voice_visible(app) || ui.get_page() != NotesPage::Draft || ui.get_busy() {
            return;
        }
        if !pressed {
            if let Some(stop) = self.draft.lock().unwrap().stop.take() {
                ui.set_recording(false);
                ui.set_record_finishing(true);
                let _ = stop.send(());
            }
            return;
        }
        if ui.get_recording() || ui.get_record_finishing() {
            return;
        }
        let (stop, release) = mpsc::channel();
        self.draft.lock().unwrap().stop = Some(stop);
        ui.set_notice("".into());
        ui.set_recording(true);
        let weak = app.as_weak();
        let state = self.clone();
        let spawned = std::thread::Builder::new()
            .name("hub-note-recorder".into())
            .spawn(move || {
                let result = (|| {
                    if !matches!(release.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                        return Ok(None);
                    }
                    let recorder = Recorder::start()?;
                    if release.recv().is_err() {
                        return Ok(None);
                    }
                    finish_recording(&state.data_dir, |path| recorder.stop(path))
                })();
                let _ = weak.upgrade_in_event_loop(move |app| state.recorded(&app, result));
            });
        if let Err(error) = spawned {
            self.recorded(app, Err(error.into()));
        }
    }

    fn recorded(&self, app: &AppWindow, result: Result<Option<tempfile::TempPath>>) {
        let ui = app.global::<Notes>();
        let mut draft = self.draft.lock().unwrap();
        draft.stop = None;
        ui.set_recording(false);
        ui.set_record_finishing(false);
        if !voice_visible(app) {
            return;
        }
        match result {
            Ok(Some(audio)) => {
                draft.audio = Some(Arc::new(audio));
                ui.set_has_audio(true);
            }
            Ok(None) => ui.set_notice("Hold for at least 0.5 seconds to record audio.".into()),
            Err(error) => ui.set_notice(error.to_string().into()),
        }
    }

    fn save(self: &Arc<Self>, app: &AppWindow, kind: SharedString, text: SharedString) {
        let ui = app.global::<Notes>();
        if !notes_visible(app)
            || ui.get_page() != NotesPage::Draft
            || ui.get_busy()
            || ui.get_recording()
            || ui.get_record_finishing()
        {
            return;
        }
        let draft = {
            let state = self.draft.lock().unwrap();
            NoteDraft {
                avatar_id: state.avatar_id.clone(),
                kind: kind.to_string(),
                text: text.to_string(),
                at_ms: Utc::now().timestamp_millis(),
                audio: state.audio.clone(),
            }
        };
        ui.set_busy(true);
        ui.set_notice("".into());
        let export = self.export_dir.clone();
        self.run(
            app,
            Box::new(move |db, dir| {
                let vrchat = VrchatPaths::discover(&default_vrchat_root()).ok();
                save_note(db, dir, &export, vrchat.as_ref(), &draft)
            }),
            |state, app, result| {
                let ui = app.global::<Notes>();
                ui.set_busy(false);
                match result {
                    Ok(_) => {
                        state.close(&app);
                        ui.set_count(ui.get_count() + 1);
                        if notes_visible(&app) {
                            app.invoke_show_toast("Note saved".into(), ToastKind::Ok);
                        }
                    }
                    Err(error) => ui.set_notice(error.to_string().into()),
                }
            },
        );
    }

    fn refresh(self: &Arc<Self>, app: &AppWindow) {
        if !notes_visible(app) {
            return;
        }
        let ui = app.global::<Notes>();
        ui.set_loading(true);
        let search = ui.get_search().to_string();
        let requested = search.clone();
        self.run(
            app,
            Box::new(move |db, dir| Ok((note_count(db)?, read_groups(db, dir, &requested)?))),
            move |_, app, result| {
                let ui = app.global::<Notes>();
                if ui.get_search() != search.as_str() || ui.get_page() == NotesPage::Closed {
                    return;
                }
                ui.set_loading(false);
                match result {
                    Ok((count, groups)) => show_groups(&ui, count, groups),
                    Err(error) => ui.set_notice(error.to_string().into()),
                }
            },
        );
    }

    fn act(
        self: &Arc<Self>,
        app: &AppWindow,
        id: &str,
        action: &str,
        job: impl FnOnce(&Db, i64) -> Result<()> + Send + 'static,
    ) {
        let Ok(parsed) = id.parse() else {
            return;
        };
        if !begin(app, id, action) {
            return;
        }
        self.run(
            app,
            Box::new(move |db, _| job(db, parsed)),
            |state, app, result| {
                let ui = app.global::<Notes>();
                ui.set_busy(false);
                match result {
                    Ok(()) if ui.get_page() == NotesPage::Edit => {
                        ui.set_page(NotesPage::List);
                        state.refresh(&app);
                    }
                    Ok(()) => (),
                    Err(error) => ui.set_notice(error.to_string().into()),
                }
            },
        );
    }

    fn finish_edit(
        self: &Arc<Self>,
        app: &AppWindow,
        id: &str,
        value: SharedString,
        transcript: bool,
    ) {
        let export = self.export_dir.clone();
        let value = value.trim().to_owned();
        self.act(app, id, "edit", move |db, id| {
            update_and_export(db, id, &export, || {
                if transcript {
                    let note = notes::note_by_id(db, id)?;
                    notes::set_transcript(
                        db,
                        id,
                        &value,
                        note.transcript_model.as_deref().unwrap_or(""),
                    )
                } else {
                    notes::set_note_status(
                        db,
                        id,
                        true,
                        (!value.is_empty()).then_some(value.as_str()),
                    )
                }
            })
        });
    }

    fn copy(self: &Arc<Self>, app: &AppWindow, id: SharedString, all: bool) {
        let target = if all {
            CopyTarget::Avatar(id.to_string())
        } else {
            let Ok(id) = id.parse() else {
                return;
            };
            CopyTarget::Note(id)
        };
        if !begin(app, &id, "copy") {
            return;
        }
        self.run(
            app,
            Box::new(move |db, _| copy_markdown(db, target)),
            |_, app, result| {
                let ui = app.global::<Notes>();
                ui.set_busy(false);
                match result
                    .and_then(|text| note_platform::copy_for_ai(&app.get_window_title(), &text))
                {
                    Ok(()) => ui.set_notice("Copied Markdown to the clipboard.".into()),
                    Err(error) => ui.set_notice(error.to_string().into()),
                }
            },
        );
    }

    fn transcribe(self: &Arc<Self>, app: &AppWindow, id: SharedString) {
        let Ok(note_id) = id.parse() else {
            return;
        };
        if !begin(app, &id, "transcribe") {
            return;
        }
        self.run(
            app,
            Box::new(move |db, dir| {
                check_transcription(db, note_id, Transcriber::new(dir, speech_model(db)?))
            }),
            |state, app, result| {
                let ui = app.global::<Notes>();
                if !voice_visible(&app) {
                    ui.set_busy(false);
                    return;
                }
                match result {
                    Ok(Transcription::Ready(job)) => state.run_speech(&app, job),
                    Ok(Transcription::Ask(consent)) => {
                        let text = consent
                            .plan
                            .items
                            .iter()
                            .map(|(name, url, bytes)| {
                                let host = url
                                    .split_once("://")
                                    .map_or(url.as_str(), |(_, location)| location)
                                    .split('/')
                                    .next()
                                    .unwrap_or_default()
                                    .split(':')
                                    .next()
                                    .unwrap_or_default();
                                SharedString::from(format!(
                                    "{name} · {:.2} MB · {host}",
                                    *bytes as f64 / 1_000_000.0
                                ))
                            })
                            .collect::<Vec<_>>();
                        ui.set_download_items(ModelRc::new(VecModel::from(text)));
                        *state.consent.lock().unwrap() = Some(consent);
                        ui.set_busy(false);
                        ui.set_page(NotesPage::Consent);
                    }
                    Err(error) => {
                        ui.set_busy(false);
                        ui.set_notice(error.to_string().into());
                    }
                }
            },
        );
    }

    fn approve(self: &Arc<Self>, app: &AppWindow, approved: bool) {
        let ui = app.global::<Notes>();
        if ui.get_page() != NotesPage::Consent || ui.get_busy() {
            return;
        }
        let job = self
            .consent
            .lock()
            .unwrap()
            .take()
            .and_then(|consent| consent.resolve(approved));
        ui.set_page(NotesPage::List);
        if let Some(job) = job {
            ui.set_busy(true);
            self.run_speech(app, job);
        }
    }

    fn run_speech(self: &Arc<Self>, app: &AppWindow, job: SpeechJob) {
        let ui = app.global::<Notes>();
        ui.set_progress(0.0);
        ui.set_downloading(job.install);
        ui.set_notice(
            if job.install {
                "Downloading speech files…"
            } else {
                "Transcribing…"
            }
            .into(),
        );
        let export = self.export_dir.clone();
        let weak = app.as_weak();
        self.run(
            app,
            Box::new(move |db, _| {
                if job.install {
                    let mut last_percent = 0;
                    job.transcriber.install(&mut |done, total| {
                        let percent = done * 100 / total.max(1);
                        if percent != last_percent {
                            last_percent = percent;
                            let _ = weak.upgrade_in_event_loop(move |app| {
                                app.global::<Notes>().set_progress(percent as f32 / 100.0)
                            });
                        }
                    })?;
                    let _ = weak.upgrade_in_event_loop(|app| {
                        let ui = app.global::<Notes>();
                        ui.set_downloading(false);
                        if voice_visible(&app) {
                            ui.set_notice("Transcribing…".into());
                        }
                    });
                }
                let transcript = job.transcriber.transcribe(&job.wav)?;
                update_and_export(db, job.note_id, &export, || {
                    notes::set_transcript(
                        db,
                        job.note_id,
                        &transcript,
                        job.transcriber.model_choice().filename(),
                    )
                })
            }),
            |state, app, result| {
                let ui = app.global::<Notes>();
                ui.set_busy(false);
                ui.set_downloading(false);
                match result {
                    Ok(()) => {
                        if voice_visible(&app) {
                            ui.set_notice("Transcript saved.".into());
                        }
                        state.refresh(&app);
                    }
                    Err(error) if voice_visible(&app) => ui.set_notice(error.to_string().into()),
                    Err(error) => report_error(&error),
                }
            },
        );
    }
}

fn begin(app: &AppWindow, id: &str, action: &str) -> bool {
    let ui = app.global::<Notes>();
    if !notes_visible(app) || ui.get_busy() {
        return false;
    }
    ui.set_busy_id(id.into());
    ui.set_busy_action(action.into());
    ui.set_busy(true);
    ui.set_notice("".into());
    true
}

fn notes_visible(app: &AppWindow) -> bool {
    ui_level(app) >= Level::Standard
}

fn voice_visible(app: &AppWindow) -> bool {
    ui_level(app) == Level::Everything
}

fn note_count(db: &Db) -> Result<i32> {
    Ok(db.conn.query_row(
        "SELECT count(*) FROM note WHERE status = 'open'",
        [],
        |row| row.get(0),
    )?)
}

fn read_groups(db: &Db, dir: &Path, search: &str) -> Result<Groups> {
    let search = search.trim().to_lowercase();
    let mut result = Vec::new();
    for (id, mut notes) in notes::grouped_notes(db, !search.is_empty())? {
        let title = match &id {
            Some(id) => queries::avatar_detail(db, id, dir)?
                .map(|detail| detail.card.name)
                .unwrap_or_else(|| {
                    notes
                        .iter()
                        .find_map(|note| note.context.name_as_worn.as_deref())
                        .map_or_else(|| id.clone(), normalize_name)
                }),
            None => "General notes".into(),
        };
        if !search.is_empty() && !title.to_lowercase().contains(&search) {
            notes.retain(|note| {
                [
                    Some(note.text.as_str()),
                    Some(note.kind.as_str()),
                    note.fixed_in.as_deref(),
                    note.transcript.as_deref(),
                    note.context.name_as_worn.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|value| value.to_lowercase().contains(&search))
            });
        }
        if !notes.is_empty() {
            result.push((id, title, notes));
        }
    }
    result.sort_by_key(|(_, _, notes)| std::cmp::Reverse((notes[0].created_ms, notes[0].id)));
    Ok(result)
}

fn show_groups(ui: &Notes, count: i32, groups: Groups) {
    ui.set_count(count);
    let groups = groups
        .into_iter()
        .map(|(id, title, notes)| {
            let can_copy = id.is_some() && notes.iter().any(|note| note.status == "open");
            let cards = notes
                .into_iter()
                .map(|note| NoteCard {
                    id: note.id.to_string().into(),
                    kind: if note.kind == "idea" { "Idea" } else { "Bug" }.into(),
                    text: note.text.into(),
                    date: local_time(note.created_ms).map_or_else(SharedString::default, |time| {
                        time.format("%b %-d, %Y · %H:%M").to_string().into()
                    }),
                    has_audio: note.audio_path.is_some(),
                    has_transcript: note.transcript.is_some(),
                    transcript: note.transcript.unwrap_or_default().into(),
                    done: note.status == "done",
                    fixed_in: note.fixed_in.unwrap_or_default().into(),
                })
                .collect::<Vec<_>>();
            NoteGroupView {
                id: id.unwrap_or_default().into(),
                title: title.into(),
                can_copy,
                cards: ModelRc::new(VecModel::from(cards)),
            }
        })
        .collect::<Vec<_>>();
    ui.set_groups(ModelRc::new(VecModel::from(groups)));
}
