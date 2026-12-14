use std::cell::Cell;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use hub_core::db::Db;
use hub_core::gem::text_on;
use hub_core::levels::Level;
use hub_core::looks::{self, Look};
use hub_core::names::next_suggestion;
use hub_core::paths::{data_dir_instance_name, default_vrchat_root, vrchat_running, VrchatPaths};
use hub_core::queries::{self, AvatarDetail};
use hub_core::secret::TokenStore;
use hub_core::switcher::{self, ApiSwitch, LiveSwitchIo, SwitchOutcome};
use hub_core::vrcapi::{ApiClient, LoginStep, API_BASE};
use hub_core::{Error, Result};
use rusqlite::{Transaction, TransactionBehavior};
use slint::{ComponentHandle, Model};

use super::folder_ui::{colour, hex_colour, model};
use super::{quantity, report_error, rgb, ui_level, wear_time, Catalog};
use crate::worker::run_local_switch;
use crate::{AppWindow, FolderTile, LookAction, LookEditorMode, ToastKind};

const PAGE_SIZE: usize = 10;
pub(super) const SWITCH_BUSY: &str = "A switch is still going";

/// Which look a switch applies. `LastUsed` is resolved on the worker thread from the newest
/// saved settings (double-clicking an avatar tile).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LookTarget {
    Fixed(Option<i64>),
    LastUsed,
}

impl From<Option<i64>> for LookTarget {
    fn from(look: Option<i64>) -> Self {
        Self::Fixed(look)
    }
}

pub(super) struct AvatarSelection {
    pub detail: AvatarDetail,
    pub looks: LookView,
    pub family_line: String,
}

impl AvatarSelection {
    pub fn read(db: &Db, dir: &Path, id: &str) -> Result<Option<Self>> {
        let Some(detail) = queries::avatar_detail(db, id, dir)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            detail,
            looks: LookView::read(db, id)?,
            family_line: super::family_ui::read_line(db, id)?,
        }))
    }
}

#[derive(Default)]
pub(super) struct LookView {
    looks: Vec<Look>,
    most_used: String,
    favourites_count: i32,
}

impl LookView {
    fn read(db: &Db, avatar: &str) -> Result<Self> {
        let looks = looks::looks_for(db, avatar)?;
        let mut most_used = String::new();
        if !looks.is_empty() {
            let usage = looks::look_usage(db, avatar)?;
            if let Some((look, ms)) = looks
                .iter()
                .filter_map(|look| {
                    usage
                        .iter()
                        .find(|(id, _)| *id == look.id)
                        .map(|(_, ms)| (look, *ms))
                })
                .max_by_key(|(look, ms)| (*ms, std::cmp::Reverse(look.id)))
            {
                most_used = format!("{} · {}", look.name, wear_time(ms, " "));
            }
            if let Some((_, ms)) = usage.iter().find(|(id, _)| *id == 0) {
                if !most_used.is_empty() {
                    most_used.push_str(" · ");
                }
                most_used.push_str(&format!("own mix {}", wear_time(*ms, " ")));
            }
            if most_used.is_empty() {
                most_used = "No recorded wear yet".into();
            }
        }
        Ok(Self {
            looks,
            most_used,
            favourites_count: super::favourites_ui::count_slots(&hub_core::favourites::slots(
                db, avatar,
            )?),
        })
    }

    pub fn show(self, app: &AppWindow) {
        app.set_most_used_look(self.most_used.into());
        app.set_favourites_count(self.favourites_count);
        app.set_look_catalog(model(self.looks.iter().map(|look| {
            let fill = look
                .colour
                .as_deref()
                .and_then(hex_colour)
                .unwrap_or_else(|| "#554263".into());
            FolderTile {
                id: look.id.to_string().into(),
                name: look.name.as_str().into(),
                icon: "".into(),
                count: quantity("option", look.params.len()).into(),
                fill: rgb(&fill),
                ink: rgb(text_on(&fill)),
                editable: true,
            }
        })));
        show_page(app, app.get_look_page());
    }
}

fn show_page(app: &AppWindow, requested: i32) {
    let catalog = app.get_look_catalog();
    let pages = catalog.row_count().div_ceil(PAGE_SIZE);
    let page = (requested.max(0) as usize).min(pages.saturating_sub(1));
    app.set_look_page_count(pages as i32);
    app.set_look_page(page as i32);
    app.set_look_tiles(model(catalog.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE)));
}

#[derive(Copy, Clone)]
pub(super) enum LookAvailability {
    Offline,
    NoOsc,
    Ready,
}

impl LookAvailability {
    pub(super) fn dimmed(self) -> bool {
        !matches!(self, Self::Ready)
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Offline => "Start VRChat to use looks",
            Self::NoOsc => "Enable OSC in VRChat to use looks",
            Self::Ready => "",
        }
    }

    pub fn show(self, app: &AppWindow) {
        app.set_looks_dimmed(self.dimmed());
        app.set_looks_overlay(self.message().into());
    }
}

fn live_io(db: &Db) -> Result<Option<LiveSwitchIo>> {
    match VrchatPaths::discover(&default_vrchat_root()) {
        Ok(paths) => switcher::live_io(db, &paths),
        Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

static LOOKS_LIVE_FOR_SNAPSHOT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Demo screenshots only (`--snapshot --demo-live`): draw Looks as when VRChat runs with OSC.
pub fn force_looks_live_for_snapshot() {
    LOOKS_LIVE_FOR_SNAPSHOT.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn read_look_availability(db: &Db) -> LookAvailability {
    if LOOKS_LIVE_FOR_SNAPSHOT.load(std::sync::atomic::Ordering::Relaxed) {
        return LookAvailability::Ready;
    }
    let availability = (|| match vrchat_running()? {
        false => Ok(LookAvailability::Offline),
        true if live_io(db)?.is_some() => Ok(LookAvailability::Ready),
        true => Ok(LookAvailability::NoOsc),
    })();
    availability.unwrap_or_else(|error| {
        report_error(&error);
        LookAvailability::NoOsc
    })
}

pub(super) enum SwitchResult {
    Local(SwitchOutcome),
    Server,
}

impl SwitchResult {
    pub(super) fn message(&self) -> (&'static str, ToastKind) {
        match self {
            Self::Local(SwitchOutcome::Switched { .. } | SwitchOutcome::AlreadyWearing { .. }) => {
                ("Done", ToastKind::Ok)
            }
            Self::Local(SwitchOutcome::AvatarChanged) => {
                (switcher::AVATAR_CHANGED, ToastKind::Warn)
            }
            Self::Local(SwitchOutcome::NotConfirmed) => (switcher::NOT_CONFIRMED, ToastKind::Warn),
            Self::Local(SwitchOutcome::GameNotRunning) => (
                "Start VRChat. Wear this avatar with OSC on, then click the look.",
                ToastKind::Warn,
            ),
            Self::Server => (
                "VRChat accepted the request. Check your avatar when you next join.",
                ToastKind::Info,
            ),
        }
    }
}

pub(super) fn web_switch(client: &mut ApiClient, avatar: &str) -> Result<SwitchResult> {
    if !matches!(client.current_user(), Ok(LoginStep::SignedIn { .. })) {
        return Err(Error::Other(
            "Couldn't check your saved sign-in. Try again in VRChat account.".into(),
        ));
    }
    ApiSwitch::new(client)
        .select_avatar(avatar)
        .map_err(|_| Error::Other(switcher::SWITCH_FAILED.into()))?;
    Ok(SwitchResult::Server)
}

pub(super) fn switch_avatar(
    db: &Db,
    dir: &Path,
    avatar: &str,
    look: Option<i64>,
    revoked: Option<Arc<std::sync::atomic::AtomicBool>>,
    setting_options: impl FnOnce(usize),
) -> Result<SwitchResult> {
    // The main window and quick switcher have separate workers but target the same avatar.
    let switch_lock = data_dir_instance_name(dir, r"Local\avatar-hub-switch");
    let _switch =
        crate::named_instance(&switch_lock)?.ok_or_else(|| Error::Other(SWITCH_BUSY.into()))?;
    if !queries::avatar_is_listed(db, avatar)? {
        return Err(Error::Other("Avatar is unavailable".into()));
    }
    if vrchat_running()? {
        let mut io = live_io(db)?.ok_or_else(|| Error::Other(switcher::NOT_CONFIRMED.into()))?;
        return run_local_switch(&mut io, db, avatar, look, setting_options)
            .map(SwitchResult::Local);
    }
    if look.is_none() {
        let store = TokenStore::new(dir);
        if let Some(saved) = store
            .load()
            .map_err(|_| Error::Other("Couldn't check your saved sign-in".into()))?
        {
            // Quick runs in another process. Recheck the saved login after any
            // wait, including the gap between validation and selection.
            let mut client = ApiClient::new(API_BASE, Some(saved.clone()));
            client.cancel_when(move || {
                revoked
                    .as_ref()
                    .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
                    || store.load().ok().flatten().as_ref() != Some(&saved)
            });
            return web_switch(&mut client, avatar);
        }
    }
    Ok(SwitchResult::Local(SwitchOutcome::GameNotRunning))
}

#[derive(Clone)]
pub(super) struct MissingParams {
    avatar: String,
    look: i64,
    names: Vec<String>,
}

impl MissingParams {
    pub(super) fn from_result(
        avatar: &str,
        look: Option<i64>,
        outcome: &SwitchResult,
    ) -> Option<Self> {
        let look = look?;
        if let SwitchResult::Local(
            SwitchOutcome::Switched { missing, .. } | SwitchOutcome::AlreadyWearing { missing, .. },
        ) = outcome
        {
            if !missing.is_empty() {
                return Some(Self {
                    avatar: avatar.into(),
                    look,
                    names: missing.clone(),
                });
            }
        }
        None
    }

    pub(super) fn message(&self) -> String {
        if self.names.len() == 1 {
            "1 option no longer exists on this avatar".into()
        } else {
            format!(
                "{} options no longer exist on this avatar",
                self.names.len()
            )
        }
    }
}

pub(super) fn remove_missing(db: &Db, missing: &MissingParams) -> Result<()> {
    if !looks::looks_for(db, &missing.avatar)?
        .iter()
        .any(|look| look.id == missing.look)
    {
        return Err(Error::Other("This look is no longer available".into()));
    }
    looks::remove_params_from_look(db, missing.look, &missing.names)
}

fn save_named_look(
    db: &Db,
    avatar: &str,
    value: &str,
    suggestion: &str,
    save: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    if !value.is_empty() {
        return save(value);
    }
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    let looks = looks::looks_for(db, avatar)?;
    let suggestion_lower = suggestion.to_lowercase();
    // The other window may have saved a look while this editor was open.
    if suggestion.is_empty()
        || looks
            .iter()
            .any(|look| look.name.to_lowercase() == suggestion_lower)
    {
        let name = next_suggestion("Look", looks.into_iter().map(|look| look.name));
        save(&name)?;
    } else {
        save(suggestion)?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) struct PendingLook {
    avatar: String,
    values: Vec<(String, f64)>,
    recorded: Option<String>,
}

fn prepare_look(db: &Db, avatar: String, live: bool) -> Result<PendingLook> {
    let live_values = if live && vrchat_running()? {
        live_io(db)?
            .map(|mut io| io.current_values(&avatar))
            .transpose()?
            .flatten()
    } else {
        None
    };
    let (values, recorded) = match live_values {
        Some(values) => (values, None),
        None => {
            let (taken, settings) = looks::recorded_settings(db, &avatar)?;
            let time =
                super::local_time(taken).ok_or_else(|| Error::Other(looks::NO_OPTIONS.into()))?;
            (
                settings.params,
                Some(time.format("%Y-%m-%d %H:%M").to_string()),
            )
        }
    };
    Ok(PendingLook {
        avatar,
        values,
        recorded,
    })
}

impl Catalog {
    pub(super) fn bind_looks(self: &Arc<Self>, app: &AppWindow, snapshot: bool) {
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_switch_look(move |id| {
            if let Some(app) = weak.upgrade() {
                let look = if id.is_empty() {
                    None
                } else if let Ok(id) = id.parse() {
                    Some(id)
                } else {
                    return;
                };
                let avatar = app.get_avatar_info().card.id.to_string();
                data.start_switch_to(&app, avatar, look);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_switch_avatar_last_look(move |id| {
            if let Some(app) = weak.upgrade() {
                data.start_switch_to(&app, id.to_string(), LookTarget::LastUsed);
            }
        });
        let weak = app.as_weak();
        app.on_turn_look_page(move |page| {
            if let Some(app) = weak.upgrade() {
                show_page(&app, page);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_open_look_save(move |mix| {
            let Some(app) = weak.upgrade() else { return };
            if app.get_look_busy()
                || app.get_switch_busy()
                || app.get_avatar_info().card.id.is_empty()
                || (mix && ui_level(&app) < Level::Everything)
            {
                return;
            }
            let suggestion =
                next_suggestion("Look", app.get_look_catalog().iter().map(|tile| tile.name));
            app.set_look_suggestion(suggestion.into());
            if mix {
                app.set_look_editor_mode(LookEditorMode::SaveMix);
                return;
            }
            let avatar = app.get_avatar_info().card.id.to_string();
            *data.pending_look.lock().unwrap() = None;
            app.set_look_busy(true);
            app.set_look_ready(false);
            app.set_look_source("Reading options…".into());
            app.set_look_editor_mode(LookEditorMode::Save);
            data.run(&app, Box::new(move |db, _| prepare_look(db, avatar, !snapshot)),
                |data, app, result| {
                    app.set_look_busy(false);
                    match result {
                        Ok(pending) => {
                            let source = pending.recorded.as_ref().map_or_else(String::new, |time|
                                format!("Couldn't read live settings. This will save the options recorded on {time}."));
                            app.set_look_source(source.into());
                            *data.pending_look.lock().unwrap() = Some(pending);
                            app.set_look_ready(true);
                        }
                        Err(error) => app.set_look_source(error.to_string().into()),
                    }
                });
        });
        let weak = app.as_weak();
        app.on_look_context(move |id| {
            if let Some(app) = weak.upgrade() {
                if app.get_switch_busy() || app.get_look_busy() {
                    return;
                }
                if let Some(tile) = app.get_look_catalog().iter().find(|tile| tile.id == id) {
                    app.set_look_target(id);
                    app.set_look_name(tile.name);
                    app.set_look_colour(
                        format!(
                            "#{:02x}{:02x}{:02x}",
                            tile.fill.red(),
                            tile.fill.green(),
                            tile.fill.blue()
                        )
                        .into(),
                    );
                    app.set_look_editor_mode(LookEditorMode::Menu);
                }
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        let delete_until = Cell::new(None::<Instant>);
        app.on_look_action(move |action, value| {
            if let Some(app) = weak.upgrade() {
                if app.get_look_busy() || app.get_switch_busy() {
                    return;
                }
                if action == LookAction::Delete {
                    if !app.get_look_confirming()
                        || delete_until
                            .take()
                            .is_none_or(|until| Instant::now() >= until)
                    {
                        delete_until.set(Some(Instant::now() + Duration::from_secs(3)));
                        app.invoke_confirm_look_delete();
                        return;
                    }
                } else {
                    delete_until.set(None);
                }
                if let Err(error) = data.edit_look(&app, action, value.to_string()) {
                    app.invoke_show_toast(error.to_string().into(), ToastKind::Warn);
                }
            }
        });
    }

    pub(super) fn start_switch_to(
        self: &Arc<Self>,
        app: &AppWindow,
        avatar: String,
        look: impl Into<LookTarget>,
    ) {
        if app.get_switch_busy() {
            app.invoke_show_toast(SWITCH_BUSY.into(), ToastKind::Info);
            return;
        }
        let mut wanted = look.into();
        if wanted == LookTarget::LastUsed && app.get_looks_dimmed() {
            // Looks need the game running; a plain switch still works (or selects on the server).
            wanted = LookTarget::Fixed(None);
        }
        let fixed = match wanted {
            LookTarget::Fixed(look) => look,
            LookTarget::LastUsed => None,
        };
        if avatar.is_empty() || app.get_look_busy() || (fixed.is_some() && app.get_looks_dimmed()) {
            return;
        }
        let target = avatar.clone();
        let progress = app.as_weak();
        let (weak, data) = (app.as_weak(), self.clone());
        let resolved = Arc::new(Mutex::new(fixed));
        let resolved_in_worker = resolved.clone();
        let revoked = self.account.revocation();
        let accepted = self.worker.try_switch(
            Box::new(move |db, dir| {
                let look = match wanted {
                    LookTarget::Fixed(look) => look,
                    LookTarget::LastUsed => looks::last_used_look(db, &target)?,
                };
                *resolved_in_worker.lock().unwrap() = look;
                switch_avatar(db, dir, &target, look, Some(revoked), move |count| {
                    let _ = progress.upgrade_in_event_loop(move |app| {
                        app.set_switch_message(
                            format!("Setting {}…", quantity("option", count)).into(),
                        );
                    });
                })
            }),
            move |result| {
                let look = *resolved.lock().unwrap();
                let _ = weak.upgrade_in_event_loop(move |app| {
                    app.set_switch_busy(false);
                    app.set_switch_target("".into());
                    let (message, kind) = match result {
                        Ok(outcome) => {
                            if app.get_selected_avatar() == avatar.as_str() {
                                let missing = MissingParams::from_result(&avatar, look, &outcome);
                                app.set_missing_message(
                                    missing
                                        .as_ref()
                                        .map(MissingParams::message)
                                        .unwrap_or_default()
                                        .into(),
                                );
                                *data.missing_params.lock().unwrap() = missing;
                            }
                            let (message, kind) = outcome.message();
                            (message.to_owned(), kind)
                        }
                        Err(error) => (error.to_string(), ToastKind::Error),
                    };
                    if app.get_selected_avatar() == avatar.as_str() {
                        app.set_switch_message(message.into());
                    } else {
                        app.set_switch_message("".into());
                        app.invoke_show_toast(message.into(), kind);
                    }
                });
            },
        );
        if accepted {
            app.set_switch_busy(true);
            app.set_switch_target(fixed.map(|id| id.to_string()).unwrap_or_default().into());
            app.set_switch_message("Switching…".into());
            app.set_missing_message("".into());
            *self.missing_params.lock().unwrap() = None;
        } else {
            app.invoke_show_toast(SWITCH_BUSY.into(), ToastKind::Info);
        }
    }

    fn edit_look(
        self: &Arc<Self>,
        app: &AppWindow,
        action: LookAction,
        value: String,
    ) -> Result<()> {
        let avatar = app.get_avatar_info().card.id.to_string();
        if avatar.is_empty() || (action == LookAction::SaveMix && ui_level(app) < Level::Everything)
        {
            return Ok(());
        }
        let target = app.get_look_target().parse::<i64>();
        let value = value.trim().to_owned();
        if action == LookAction::Rename && value.is_empty() {
            app.set_look_editor_mode(LookEditorMode::Closed);
            return Ok(());
        }
        let suggestion = app.get_look_suggestion();
        let colour = (action == LookAction::Colour)
            .then(|| colour(&value))
            .transpose()?
            .flatten();
        let missing = if action == LookAction::RemoveMissing {
            self.missing_params.lock().unwrap().clone()
        } else {
            None
        };
        let mix = if action == LookAction::SaveMix {
            self.own_mix.lock().unwrap().clone()
        } else {
            None
        };
        let requested = avatar.clone();
        let pending = if action == LookAction::Save {
            self.pending_look
                .lock()
                .unwrap()
                .take()
                .filter(|p| p.avatar == avatar)
        } else {
            None
        };
        let recorded = pending.as_ref().and_then(|p| p.recorded.clone());
        app.set_look_busy(true);
        self.run(
            app,
            Box::new(move |db, _| {
                let id = || {
                    target
                        .clone()
                        .map_err(|_| Error::Other("Choose a look first".into()))
                };
                match action {
                    LookAction::Save => {
                        let look = pending.ok_or_else(|| Error::Other(looks::NO_OPTIONS.into()))?;
                        save_named_look(db, &requested, &value, &suggestion, |name| {
                            looks::save_look_from_values(
                                db,
                                &requested,
                                name,
                                &look.values,
                                Utc::now().timestamp_millis(),
                            )?;
                            Ok(())
                        })?;
                    }
                    LookAction::SaveMix => {
                        let mix = mix.as_ref().ok_or_else(|| {
                            Error::Other("This mix is no longer available".into())
                        })?;
                        save_named_look(db, &requested, &value, &suggestion, |name| {
                            super::extras_ui::save_mix_look(db, &requested, name, mix)
                        })?;
                    }
                    LookAction::Rename => looks::rename_look(db, id()?, &value)?,
                    LookAction::Colour => looks::recolour_look(db, id()?, colour.as_deref())?,
                    LookAction::Delete => looks::delete_look(db, id()?)?,
                    LookAction::RemoveMissing => {
                        if let Some(missing) = missing
                            .as_ref()
                            .filter(|missing| missing.avatar == requested)
                        {
                            remove_missing(db, missing)?;
                        }
                    }
                }
                LookView::read(db, &requested)
            }),
            move |data, app, result| {
                app.set_look_busy(false);
                match result {
                    Ok(view) => {
                        if app.get_selected_avatar() == avatar.as_str() {
                            view.show(&app);
                            app.set_look_editor_mode(LookEditorMode::Closed);
                            data.refresh_mix(&app, avatar.clone());
                            if matches!(action, LookAction::RemoveMissing | LookAction::Delete) {
                                app.set_missing_message("".into());
                                *data.missing_params.lock().unwrap() = None;
                            }
                        }
                        if let Some(time) = recorded {
                            app.invoke_show_toast(
                                format!("Look saved using options recorded on {time}.").into(),
                                ToastKind::Info,
                            );
                        } else if action != LookAction::SaveMix
                            || ui_level(&app) == Level::Everything
                        {
                            app.invoke_show_toast(
                                match action {
                                    LookAction::Delete => "Look deleted",
                                    LookAction::RemoveMissing => "Removed unavailable options",
                                    _ => "Look saved",
                                }
                                .into(),
                                ToastKind::Ok,
                            );
                        }
                        data.refresh_live(&app);
                    }
                    Err(error)
                        if action != LookAction::SaveMix || ui_level(&app) == Level::Everything =>
                    {
                        if action == LookAction::Save {
                            app.set_look_ready(false);
                            app.set_look_source(error.to_string().into());
                        }
                        app.invoke_show_toast(error.to_string().into(), ToastKind::Error)
                    }
                    Err(error) => report_error(&error),
                }
            },
        );
        Ok(())
    }
}
