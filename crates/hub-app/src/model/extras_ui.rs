use std::collections::BTreeSet;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use chrono::{Local, Utc};
use hub_core::db::Db;
use hub_core::family::family_of;
use hub_core::folders::{self, ItemRef};
use hub_core::hints::{self, OwnMix};
use hub_core::levels::Level;
use hub_core::paths::process_running;
use hub_core::steamvr::{self, SteamPaths};
use hub_core::{apisync, diff, hotkey, looks, photos, queries, stats, Error, Result};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use slint::{ComponentHandle, Model};
use windows_sys::Win32::System::Threading::DETACHED_PROCESS;

use crate::{AppWindow, DiffRow, ExtrasSetting, ToastKind};

use super::folder_ui::model;
use super::{report_error, ui_level, wear_time, Catalog};

const HINT_MUTED: &str = "world_hint_muted";
const MIX_MUTED: &str = "own_mix_muted";
const PHOTO_ROOT: &str = "photo_root";
const MIX_MIN_MS: i64 = 10 * 60_000;

pub(super) struct ExtraSettings {
    photo_root: String,
    hotkey: String,
    hint_muted: bool,
    mix_muted: bool,
    keep_logs: bool,
    auto_sync: bool,
    thumbnails: bool,
    steamvr_tile: bool,
}

impl ExtraSettings {
    pub fn read(db: &Db) -> Result<Self> {
        Ok(Self {
            photo_root: meta(db, PHOTO_ROOT)?.unwrap_or_default(),
            hotkey: hotkey::setting(db)?,
            hint_muted: muted(db, HINT_MUTED)?,
            mix_muted: muted(db, MIX_MUTED)?,
            keep_logs: hub_core::archive::enabled(db)?,
            auto_sync: apisync::auto_sync_enabled(db)?,
            thumbnails: apisync::thumbnails_enabled(db)?,
            steamvr_tile: tile_enabled(db)?,
        })
    }

    pub fn set_hint_muted(db: &Db, mute: bool) -> Result<()> {
        store_meta(db, HINT_MUTED, if mute { "1" } else { "0" })
    }

    pub fn photo_root(db: &Db) -> Result<PathBuf> {
        Ok(meta(db, PHOTO_ROOT)?
            .filter(|path| !path.is_empty())
            .map_or_else(photos::default_photo_root, PathBuf::from))
    }

    fn update(db: &Db, setting: ExtrasSetting, value: &str) -> Result<Self> {
        match setting {
            ExtrasSetting::WorldHint => Self::set_hint_muted(db, value == "1")?,
            ExtrasSetting::OwnMix => store_meta(db, MIX_MUTED, value)?,
            ExtrasSetting::KeepLogs => hub_core::archive::set_enabled(db, value == "1")?,
            ExtrasSetting::AutoSync => apisync::set_auto_sync(db, value == "1")?,
            ExtrasSetting::Thumbnails => apisync::set_thumbnails(db, value == "1")?,
            ExtrasSetting::Hotkey => {
                hotkey::set(db, value)?;
            }
            ExtrasSetting::PhotoRoot => {
                let path = value.trim();
                if !path.is_empty() && !Path::new(path).is_absolute() {
                    return Err(Error::Other(
                        "Enter the full path to your photos folder".into(),
                    ));
                }
                store_meta(db, PHOTO_ROOT, path)?;
            }
        }
        Self::read(db)
    }

    pub fn show(self, app: &AppWindow) {
        app.set_photo_root(self.photo_root.into());
        app.set_hotkey(self.hotkey.into());
        app.set_hint_muted(self.hint_muted);
        app.set_mix_muted(self.mix_muted);
        app.set_keep_logs(self.keep_logs);
        app.set_auto_sync(self.auto_sync);
        app.set_download_thumbs(self.thumbnails);
        if !app.get_steamvr_tile_busy() {
            show_tile_setting(app, self.steamvr_tile);
        }
    }
}

pub(super) fn tile_enabled(db: &Db) -> Result<bool> {
    Ok(steamvr::tile_setting(db)?
        && TileRegistration::installed()
            .is_ok_and(|target| steamvr::registered(&target.steam, &target.exe)))
}

pub(super) fn show_tile_setting(app: &AppWindow, on: bool) {
    app.set_steamvr_tile(on);
    app.set_steamvr_tile_choice(on);
}

pub(super) struct TileRegistration {
    steam: SteamPaths,
    exe: PathBuf,
    update_process: fn(&Path, &Path, bool) -> io::Result<()>,
}

impl TileRegistration {
    fn installed() -> Result<Self> {
        let steam = steamvr::steam_paths()
            .ok_or_else(|| Error::Other("SteamVR config folder was not found".into()))?;
        Ok(Self {
            steam,
            exe: std::env::current_exe()?,
            update_process: update_overlay_process,
        })
    }

    #[cfg(test)]
    pub(super) fn for_test(steam: SteamPaths, exe: PathBuf) -> Self {
        Self {
            steam,
            exe,
            update_process: |_, _, _| Ok(()),
        }
    }

    fn change(&self, db: &Db, dir: &Path, on: bool) -> Result<()> {
        if !self.store(db, dir, on)? {
            return Ok(());
        }
        if let Err(error) = (self.update_process)(&self.exe, dir, on) {
            if let Err(restore) = self.store(db, dir, !on) {
                return Err(Error::Other(format!(
                    "Could not {} the SteamVR tile: {error}. Could not restore the setting: {restore}",
                    if on { "start" } else { "stop" }
                )));
            }
            return Err(error.into());
        }
        Ok(())
    }

    fn store(&self, db: &Db, dir: &Path, on: bool) -> Result<bool> {
        // Serialize desktop and VR writes against the same DB. Drop the transaction before
        // signalling a stop because the overlay itself can initiate that stop.
        let transaction = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
        if steamvr::tile_setting(db)? == on && (!on || steamvr::registered(&self.steam, &self.exe))
        {
            return Ok(false);
        }
        steamvr::set_tile_setting(db, on)?;
        steamvr::set_tile(&self.steam, &self.exe, dir, on, Local::now())?;
        transaction.commit()?;
        Ok(true)
    }
}

fn update_overlay_process(exe: &Path, dir: &Path, on: bool) -> io::Result<()> {
    if on {
        if process_running("vrserver.exe")? {
            Command::new(exe)
                .arg("--vr-overlay")
                .arg("--data-dir")
                .arg(dir)
                .creation_flags(DETACHED_PROCESS)
                .spawn()?;
        }
    } else {
        crate::vr_overlay::stop()?;
    }
    Ok(())
}

fn meta(db: &Db, key: &str) -> Result<Option<String>> {
    Ok(db
        .conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

fn muted(db: &Db, key: &str) -> Result<bool> {
    Ok(meta(db, key)?.as_deref() == Some("1"))
}

fn store_meta(db: &Db, key: &str, value: &str) -> Result<()> {
    db.conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(super) struct SwitchButton {
    pub id: String,
    pub label: String,
}

pub(super) fn twin_button(db: &Db, id: &str) -> Result<Option<SwitchButton>> {
    let Some((id, relation)) = hints::twin_of(db, id)? else {
        return Ok(None);
    };
    if !queries::avatar_is_listed(db, &id)? {
        return Ok(None);
    }
    let label = if relation == "main" {
        "Switch to main"
    } else {
        "Switch to Recording twin"
    };
    Ok(Some(SwitchButton {
        id,
        label: label.into(),
    }))
}

pub(super) fn world_hint(db: &Db, world: &str, now: i64) -> Result<Option<SwitchButton>> {
    if muted(db, HINT_MUTED)? {
        return Ok(None);
    }
    Ok(
        hints::world_hint(db, world, now)?.map(|(id, name, ms)| SwitchButton {
            id,
            label: format!("Here you usually wear {name} · {}", wear_time(ms, " ")),
        }),
    )
}

pub(super) fn current_hint(db: &Db) -> Result<Option<SwitchButton>> {
    match queries::current_world(db)? {
        Some(world) => world_hint(db, &world, Utc::now().timestamp_millis()),
        None => Ok(None),
    }
}

pub(super) fn show_world_hint(app: &AppWindow, hint: Option<SwitchButton>) {
    let (id, label) = hint.map_or_else(
        || (String::new(), String::new()),
        |hint| (hint.id, hint.label),
    );
    app.set_hint_id(id.into());
    app.set_hint_label(label.into());
}

fn dismissal_key(id: &str) -> String {
    format!("own_mix_dismissed:{id}")
}

pub(super) fn own_mix(db: &Db, id: &str, level: Level) -> Result<Option<OwnMix>> {
    if level < Level::Everything || muted(db, MIX_MUTED)? || muted(db, &dismissal_key(id))? {
        return Ok(None);
    }
    Ok(hints::own_mix_candidates_with_time(db, id, MIX_MIN_MS)?
        .into_iter()
        .find(|mix| !mix.values.is_empty()))
}

pub(super) fn remember_mix_dismissal(db: &Db, id: &str) -> Result<()> {
    store_meta(db, &dismissal_key(id), "1")
}

pub(super) fn save_mix_look(db: &Db, id: &str, name: &str, mix: &OwnMix) -> Result<()> {
    looks::save_look_from_values(db, id, name, &mix.values, Utc::now().timestamp_millis())?;
    Ok(())
}

pub(super) fn comparison_default(db: &Db, id: &str) -> Result<Option<String>> {
    if let Some(parent) = family_of(db, id)?
        .and_then(|row| row.parent_id)
        .filter(|parent| parent != id)
    {
        if queries::avatar_is_listed(db, &parent)? {
            return Ok(Some(parent));
        }
    }
    Ok(twin_button(db, id)?.map(|twin| twin.id))
}

pub(super) fn compare_avatars(db: &Db, left: &str, right: &str) -> Result<Vec<DiffRow>> {
    let diff = diff::diff_avatars(db, left, right)?;
    let row = |group: &str, field: String, left: String, right: String| DiffRow {
        group: group.into(),
        field: field.into(),
        left: if left.is_empty() {
            "—".into()
        } else {
            left.into()
        },
        right: if right.is_empty() {
            "—".into()
        } else {
            right.into()
        },
    };
    let mut rows = Vec::new();
    rows.extend(
        diff.values_changed.into_iter().map(|(name, left, right)| {
            row("Saved values", name, left.to_string(), right.to_string())
        }),
    );
    for (group, changes) in [("Server", diff.server), ("Family", diff.family)] {
        rows.extend(changes.into_iter().map(|(field, left, right)| {
            let mut label = field.replace('_', " ");
            if let Some(first) = label.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            row(group, label, left, right)
        }));
    }
    for (params, left, right) in [
        (diff.params_only_left, "Present", ""),
        (diff.params_only_right, "", "Present"),
    ] {
        rows.extend(
            params
                .into_iter()
                .map(|name| row("Parameter availability", name, left.into(), right.into())),
        );
    }
    Ok(rows)
}

struct CompareChoices {
    entries: Vec<(String, String)>,
    selected: i32,
    rows: Vec<DiffRow>,
}

impl CompareChoices {
    fn read(db: &Db, id: &str) -> Result<Self> {
        let default = comparison_default(db, id)?;
        let mut entries = queries::avatar_names(db)?;
        entries.retain(|(other, _)| other != id);
        entries.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        let selected = entries
            .iter()
            .position(|(id, _)| Some(id) == default.as_ref());
        let rows = match selected {
            Some(index) => compare_avatars(db, id, &entries[index].0)?,
            None => Vec::new(),
        };
        Ok(Self {
            entries,
            rows,
            selected: selected.map_or(-1, |i| i as i32),
        })
    }

    fn show(self, app: &AppWindow) {
        app.set_diff_labels(model(
            self.entries.iter().map(|(_, name)| name.as_str().into()),
        ));
        app.set_diff_ids(model(self.entries.into_iter().map(|(id, _)| id.into())));
        app.set_diff_index(self.selected);
        app.set_diff_rows(model(self.rows));
    }
}

pub(super) fn show_diff_snapshot(db: &Db, app: &AppWindow) -> Result<()> {
    CompareChoices::read(db, &app.get_selected_avatar())?.show(app);
    app.set_diff_open(true);
    Ok(())
}

pub(super) fn show_hint_snapshot(db: &Db, app: &AppWindow) -> Result<()> {
    show_world_hint(app, current_hint(db)?);
    Ok(())
}

impl Catalog {
    pub(super) fn bind_tile_switch(
        self: &Arc<Self>,
        app: &AppWindow,
        target: impl Fn() -> Result<TileRegistration> + Send + Sync + 'static,
    ) {
        let (weak, data) = (app.as_weak(), self.clone());
        let target = Arc::new(target);
        app.on_change_steamvr_tile(move |on| {
            let Some(app) = weak.upgrade() else { return };
            if app.get_steamvr_tile_busy() {
                return;
            }
            let target = target.clone();
            app.set_steamvr_tile_busy(true);
            data.run(
                &app,
                Box::new(move |db, dir| target()?.change(db, dir, on)),
                move |_, app, result| {
                    match result {
                        Ok(()) => show_tile_setting(&app, on),
                        Err(error) => {
                            app.set_steamvr_tile_choice(app.get_steamvr_tile());
                            show_error(&app, &error);
                        }
                    }
                    app.set_steamvr_tile_busy(false);
                },
            );
        });
    }

    pub(super) fn bind_extras(self: &Arc<Self>, app: &AppWindow) {
        self.bind_tile_switch(app, TileRegistration::installed);
        self.bind_photos(app);
        self.bind_comparison(app);
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_switch_extra_avatar(move |id| {
            if let Some(app) = weak.upgrade() {
                let level = ui_level(&app);
                let hint =
                    level >= Level::Standard && id == app.get_hint_id() && !app.get_hint_muted();
                let twin = level == Level::Everything && id == app.get_twin_id();
                if !id.is_empty() && (hint || twin) {
                    data.start_switch_to(&app, id.to_string(), None);
                }
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_copy_ai_bundle(move || {
            let Some(app) = weak.upgrade() else { return };
            let id = app.get_avatar_info().card.id.to_string();
            if ui_level(&app) < Level::Everything || id.is_empty() {
                return;
            }
            data.run(
                &app,
                Box::new(move |db, _| diff::ai_bundle_markdown(db, &id)),
                |_, app, result| {
                    if ui_level(&app) == Level::Everything {
                        match result.and_then(|markdown| {
                            crate::note_platform::copy_for_ai(&app.get_window_title(), &markdown)
                        }) {
                            Ok(()) => {
                                app.invoke_show_toast("Copied AI bundle".into(), ToastKind::Ok)
                            }
                            Err(error) => show_error(&app, &error),
                        }
                    }
                },
            );
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_dismiss_own_mix(move || {
            let Some(app) = weak.upgrade() else { return };
            let id = app.get_avatar_info().card.id.to_string();
            if ui_level(&app) < Level::Everything || id.is_empty() || app.get_look_busy() {
                return;
            }
            app.set_look_busy(true);
            let requested = id.clone();
            data.run(
                &app,
                Box::new(move |db, _| remember_mix_dismissal(db, &requested)),
                move |data, app, result| {
                    app.set_look_busy(false);
                    if ui_level(&app) < Level::Everything {
                        return;
                    }
                    match result {
                        Ok(()) if app.get_selected_avatar() == id.as_str() => {
                            data.show_mix(&app, None)
                        }
                        Ok(()) => (),
                        Err(error) => show_error(&app, &error),
                    }
                },
            );
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_change_extras_setting(move |setting, value| {
            let Some(app) = weak.upgrade() else { return };
            let required = match setting {
                ExtrasSetting::WorldHint => Level::Standard,
                ExtrasSetting::OwnMix | ExtrasSetting::PhotoRoot => Level::Everything,
                _ => Level::Minimal,
            };
            if ui_level(&app) < required || app.get_extras_settings_busy() {
                return;
            }
            app.set_extras_settings_busy(true);
            let value = value.to_string();
            data.run(
                &app,
                Box::new(move |db, _| ExtraSettings::update(db, setting, &value)),
                move |data, app, result| {
                    app.set_extras_settings_busy(false);
                    match result {
                        Ok(settings) => {
                            settings.show(&app);
                            match setting {
                                ExtrasSetting::WorldHint => {
                                    show_world_hint(&app, None);
                                    data.refresh_status(&app);
                                }
                                ExtrasSetting::OwnMix => {
                                    let id = app.get_selected_avatar().to_string();
                                    data.refresh_mix(&app, id);
                                }
                                ExtrasSetting::PhotoRoot => {
                                    data.reset_photos(&app);
                                    data.refresh_photo_list(
                                        &app,
                                        app.get_selected_avatar().to_string(),
                                    );
                                }
                                ExtrasSetting::Hotkey
                                | ExtrasSetting::KeepLogs
                                | ExtrasSetting::AutoSync
                                | ExtrasSetting::Thumbnails => (),
                            }
                        }
                        Err(error) => {
                            app.invoke_refresh_settings();
                            show_error(&app, &error);
                        }
                    }
                },
            );
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_surprise_me(move || {
            let Some(app) = weak.upgrade() else { return };
            if ui_level(&app) < Level::Standard {
                return;
            }
            let folder = app.get_selected_folder();
            let Ok(id) = folder.parse() else { return };
            let selected = app.get_selected_avatar();
            data.run(
                &app,
                Box::new(move |db, _| surprise(db, id)),
                move |data, app, result| {
                    if ui_level(&app) < Level::Standard
                        || app.get_selected_folder() != folder
                        || app.get_selected_avatar() != selected
                        || app.get_folder_busy()
                    {
                        return;
                    }
                    match result {
                        Ok(Some(id)) => data.select_avatar(&app, id),
                        Ok(None) => app.invoke_show_toast(
                            "This folder has no avatars to pick".into(),
                            ToastKind::Info,
                        ),
                        Err(error) => show_error(&app, &error),
                    }
                },
            );
        });
    }

    fn bind_comparison(self: &Arc<Self>, app: &AppWindow) {
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_open_comparison(move || {
            let Some(app) = weak.upgrade() else { return };
            let left = app.get_avatar_info().card.id.to_string();
            if ui_level(&app) < Level::Everything || left.is_empty() {
                return;
            }
            app.set_diff_open(true);
            app.set_diff_busy(true);
            app.set_diff_error("".into());
            app.set_diff_index(-1);
            app.set_diff_labels(model([]));
            app.set_diff_ids(model([]));
            app.set_diff_rows(model([]));
            let request = left.clone();
            data.run(
                &app,
                Box::new(move |db, _| CompareChoices::read(db, &request)),
                move |_, app, result| {
                    if app.get_selected_avatar() != left.as_str() || !app.get_diff_open() {
                        return;
                    }
                    app.set_diff_busy(false);
                    match result {
                        Ok(choices) => choices.show(&app),
                        Err(error) => app.set_diff_error(error.to_string().into()),
                    }
                },
            );
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_choose_comparison(move |index| {
            let Some(app) = weak.upgrade() else { return };
            if ui_level(&app) < Level::Everything || !app.get_diff_open() {
                return;
            }
            let Some(right) = app.get_diff_ids().row_data(index as usize) else {
                return;
            };
            let left = app.get_avatar_info().card.id.to_string();
            if left.is_empty() {
                return;
            }
            app.set_diff_index(index);
            app.set_diff_busy(true);
            app.set_diff_error("".into());
            let request = left.clone();
            data.run(
                &app,
                Box::new(move |db, _| compare_avatars(db, &request, &right)),
                move |_, app, result| {
                    if app.get_selected_avatar() != left.as_str()
                        || app.get_diff_index() != index
                        || !app.get_diff_open()
                    {
                        return;
                    }
                    app.set_diff_busy(false);
                    match result {
                        Ok(rows) => app.set_diff_rows(model(rows)),
                        Err(error) => app.set_diff_error(error.to_string().into()),
                    }
                },
            );
        });
    }

    pub(super) fn clear_extras(&self, app: &AppWindow) {
        app.set_twin_id("".into());
        app.set_twin_label("".into());
        app.set_diff_open(false);
        self.show_mix(app, None);
        self.reset_photos(app);
    }

    pub(super) fn refresh_extras(self: &Arc<Self>, app: &AppWindow, id: String) {
        if ui_level(app) < Level::Everything {
            return;
        }
        let requested = id.clone();
        let selected = id.clone();
        self.run(
            app,
            Box::new(move |db, _| twin_button(db, &requested)),
            move |_, app, result| {
                if ui_level(&app) == Level::Everything
                    && app.get_selected_avatar() == selected.as_str()
                {
                    match result {
                        Ok(twin) => show_twin(&app, twin),
                        Err(error) => report_error(&error),
                    }
                }
            },
        );
        self.refresh_mix(app, id.clone());
        self.refresh_photo_list(app, id);
    }

    pub(super) fn refresh_mix(self: &Arc<Self>, app: &AppWindow, id: String) {
        let level = ui_level(app);
        if level < Level::Everything || id.is_empty() || app.get_mix_muted() {
            self.show_mix(app, None);
            return;
        }
        let requested = id.clone();
        self.run(
            app,
            Box::new(move |db, _| own_mix(db, &requested, level)),
            move |data, app, result| {
                if ui_level(&app) == Level::Everything
                    && app.get_selected_avatar() == id.as_str()
                    && !app.get_mix_muted()
                {
                    match result {
                        Ok(mix) => data.show_mix(&app, mix),
                        Err(error) => report_error(&error),
                    }
                }
            },
        );
    }

    fn show_mix(&self, app: &AppWindow, mix: Option<OwnMix>) {
        let label = mix.as_ref().map_or_else(String::new, |mix| {
            format!(
                "You often wear this mix ({}). Save as a look?",
                wear_time(mix.worn_ms, " ")
            )
        });
        *self.own_mix.lock().unwrap() = mix;
        app.set_mix_prompt(label.into());
    }

    pub(super) fn show_initial_extras(&self, db: &Db, app: &AppWindow, id: &str) -> Result<()> {
        let level = ui_level(app);
        if level == Level::Everything {
            show_twin(app, twin_button(db, id)?);
            self.show_mix(app, own_mix(db, id, level)?);
        }
        Ok(())
    }
}

fn show_twin(app: &AppWindow, twin: Option<SwitchButton>) {
    let (id, label) = twin.map_or_else(
        || (String::new(), String::new()),
        |twin| (twin.id, twin.label),
    );
    app.set_twin_id(id.into());
    app.set_twin_label(label.into());
}

fn surprise(db: &Db, folder: i64) -> Result<Option<String>> {
    let now = Utc::now();
    let mut candidates = BTreeSet::new();
    // Ignored and marked-for-cleanup avatars are never a surprise pick.
    let hidden = hub_core::avatar_flags::hidden_ids(db)?;
    for item in folders::folder_contents(db, folder, now.timestamp_millis())? {
        let id = match item {
            ItemRef::Avatar(id) => Some(id),
            ItemRef::Look(id) => db
                .conn
                .query_row("SELECT avatar_id FROM look WHERE id = ?1", [id], |row| {
                    row.get(0)
                })
                .optional()?,
        };
        if let Some(id) = id.filter(|id| !hidden.contains(id)) {
            if queries::avatar_is_listed(db, &id)? {
                candidates.insert(id);
            }
        }
    }
    Ok(stats::surprise_pick(
        db,
        &candidates.into_iter().collect::<Vec<_>>(),
        now.timestamp_millis(),
        now.timestamp_nanos_opt().unwrap_or_default() as u64,
    ))
}

pub(super) fn show_error(app: &AppWindow, error: &Error) {
    app.invoke_show_toast(error.to_string().into(), ToastKind::Warn);
}
