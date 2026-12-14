use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use hub_core::db::Db;
use hub_core::gem::{gem_layout, hit_test, initials, svg_path, text_on, Tile};
use hub_core::hints::OwnMix;
use hub_core::levels::{self, Level};
use hub_core::names::normalize_name;
use hub_core::photos::Photo;
use hub_core::queries::{self, AvatarCard, AvatarDetail};
use hub_core::{Error, Result};
use slint::{
    Color, ComponentHandle, DataTransfer, Image, Model, ModelRc, SharedString, Timer, TimerMode,
    VecModel,
};

use crate::worker::{Job, Worker};
use crate::{
    AppWindow, AvatarInfo, AvatarTile, CatalogPane, GemShape, GridSort, LookEditorMode, Notes,
    UiLevel, VrMode,
};

mod account_ui;
use account_ui::AccountState;
mod extras_ui;
mod family_ui;
mod favourites_ui;
pub use favourites_ui::show_favourites_snapshot;
mod folder_ui;
use folder_ui::{FolderState, Navigation};
mod look_ui;
pub use look_ui::force_looks_live_for_snapshot;
use look_ui::{read_look_availability, AvatarSelection, MissingParams};
mod notes_ui;
pub use notes_ui::InitialNotes;
mod photo_ui;
pub mod quick_ui;
mod stats_ui;
pub use stats_ui::show_stats_snapshot;

#[cfg(test)]
#[path = "model/folder_tests.rs"]
mod folder_tests;

#[cfg(test)]
#[path = "model/look_tests.rs"]
mod look_tests;

#[cfg(test)]
#[path = "model/family_tests.rs"]
mod family_tests;

#[cfg(test)]
#[path = "model/stats_tests.rs"]
mod stats_tests;

#[cfg(test)]
#[path = "model/extras_tests.rs"]
mod extras_tests;

#[cfg(test)]
mod favourites_tests;

#[cfg(test)]
#[path = "model/quick_tests.rs"]
mod quick_tests;

const GEM_GAP: f32 = 7.0;

struct Catalog {
    worker: Worker,
    status_worker: Worker,
    account: AccountState,
    folders: Mutex<FolderState>,
    view_stale: AtomicBool,
    cards: Mutex<Vec<(AvatarCard, bool)>>,
    missing_params: Mutex<Option<MissingParams>>,
    pending_look: Mutex<Option<look_ui::PendingLook>>,
    own_mix: Mutex<Option<OwnMix>>,
    photos: Mutex<Arc<Vec<Photo>>>,
}

impl Catalog {
    fn new(path: PathBuf, dir: PathBuf) -> Self {
        Self {
            worker: Worker::spawn(path.clone(), dir.clone()),
            status_worker: Worker::spawn(path.clone(), dir.clone()),
            account: AccountState::new(path, dir),
            folders: Mutex::default(),
            view_stale: AtomicBool::default(),
            cards: Mutex::default(),
            missing_params: Mutex::default(),
            pending_look: Mutex::default(),
            own_mix: Mutex::default(),
            photos: Mutex::default(),
        }
    }
}

pub fn connect(
    app: &AppWindow,
    dir: PathBuf,
    folder: Option<&str>,
    avatar: Option<&str>,
    snapshot: bool,
    initial_notes: InitialNotes,
    level_override: Option<Level>,
) -> Result<Timer> {
    let path = dir.join("hub.db");
    let db = Db::open(&path)
        .map_err(|error| Error::Other(format!("could not open {}: {error}", path.display())))?;
    let watch = if snapshot {
        None
    } else {
        let watcher = Db::open_read_only(&path)?;
        // Skip a busy tick instead of blocking the event loop.
        watcher.conn.busy_timeout(Duration::ZERO)?;
        let version = data_version(&watcher)?;
        Some((watcher, version))
    };
    let level = match level_override {
        Some(level) => level,
        None => levels::level(&db)?,
    };
    apply_level(app, level);
    let initial = Navigation::initial(&db, folder, level)?;
    let initial_view = folder_ui::read_view(&db, &dir, initial, level)?;
    let catalog = Arc::new(Catalog::new(path, dir.clone()));

    app.set_app_version(env!("CARGO_PKG_VERSION").into());
    read_status(&db)?.show(app);
    catalog.show_view(app, initial_view);
    catalog.bind_folders(app);
    catalog.bind_looks(app, snapshot);
    catalog.bind_favourites(app);
    catalog.bind_family(app);
    catalog.bind_account(app);
    catalog.bind_stats(app);
    catalog.bind_extras(app);
    extras_ui::ExtraSettings::read(&db)?.show(app);

    let weak = app.as_weak();
    let data = catalog.clone();
    app.on_update_grid(move || {
        if let Some(app) = weak.upgrade() {
            data.update_grid(&app);
        }
    });

    let weak = app.as_weak();
    let data = catalog.clone();
    app.on_select_avatar(move |id| {
        if let Some(app) = weak.upgrade() {
            data.select_avatar(&app, id.to_string());
        }
    });

    app.on_gem_shapes(|count, width, height| {
        let shapes = gem_layout(count as usize, width, height, GEM_GAP)
            .iter()
            .map(|tile| {
                let (label_x, label_y, label_width) = gem_label(tile, height);
                GemShape {
                    path: svg_path(&tile.points).into(),
                    label_x,
                    label_y,
                    label_width,
                }
            })
            .collect::<Vec<_>>();
        ModelRc::new(VecModel::from(shapes))
    });
    app.on_gem_hit(|count, width, height, x, y| {
        hit_test(&gem_layout(count as usize, width, height, GEM_GAP), x, y)
            .map_or(-1, |index| index as i32)
    });
    app.on_thumbnail(|path, _revision| {
        Image::load_from_path(Path::new(path.as_str())).unwrap_or_default()
    });
    app.on_drag_data(|id| {
        let mut data = DataTransfer::default();
        // Keep avatar IDs in this window's in-process drag payload.
        data.set_user_data(Rc::new(id));
        data
    });
    app.on_drag_avatar_id(|data| {
        data.user_data()
            .and_then(|value| value.downcast::<SharedString>().ok())
            .map_or_else(SharedString::default, |id| (*id).clone())
    });
    if let Some(id) = avatar {
        show_avatar(app, id, AvatarSelection::read(&db, &dir, id)?);
        catalog.show_initial_extras(&db, app, id)?;
        if app.get_catalog_pane() == CatalogPane::Family && !app.get_selection_missing() {
            family_ui::FamilyView::read(&db, id)?.show(app);
        }
    }
    notes_ui::bind_notes(app, &db, &dir, initial_notes)?;

    let timer = Timer::default();
    if let Some((watcher, mut version)) = watch {
        let watcher = Rc::new(watcher);
        let settings = watcher.clone();
        let weak = app.as_weak();
        app.on_refresh_settings(move || {
            if let Some(app) = weak.upgrade() {
                refresh_settings(&app, &settings);
            }
        });
        if !app.global::<VrMode>().get_on() {
            catalog.resume_account(app);
        }
        catalog.refresh_status(app);
        catalog.refresh_unplaced(app);
        let weak = app.as_weak();
        let mut refreshes = 0;
        timer.start(TimerMode::Repeated, Duration::from_secs(5), move || {
            if let Some(app) = weak.upgrade() {
                catalog.refresh_status(&app);
                match data_version(&watcher) {
                    Ok(current) if current != version => {
                        version = current;
                        catalog.view_stale.store(true, Ordering::Relaxed);
                    }
                    Ok(_) => {}
                    Err(error) => report_error(&error),
                }
                refresh_settings(&app, &watcher);
                if catalog.view_stale.load(Ordering::Relaxed) {
                    catalog.reload_view(&app);
                }
                refreshes += 1;
                if refreshes == 3 {
                    refreshes = 0;
                    catalog.refresh_live(&app);
                }
            }
        });
    }
    Ok(timer)
}

fn refresh_settings(app: &AppWindow, db: &Db) {
    if !app.get_extras_settings_busy() {
        match hub_core::archive::enabled(db) {
            Ok(on) => app.set_keep_logs(on),
            Err(error) => report_error(&error),
        }
    }
    if !app.get_steamvr_tile_busy() {
        match extras_ui::tile_enabled(db) {
            Ok(on) if app.get_steamvr_tile() != on => extras_ui::show_tile_setting(app, on),
            Ok(_) => (),
            Err(error) => report_error(&error),
        }
    }
}

pub(crate) fn data_version(db: &Db) -> Result<i64> {
    Ok(db
        .conn
        .pragma_query_value(None, "data_version", |row| row.get(0))?)
}

pub enum ExtraSnapshot<'a> {
    Photos(&'a [PathBuf]),
    Diff,
    WorldHint,
}

/// Snapshot only: the Unplaced / Ignored / Cleanup pane, filled synchronously.
/// `list` is "unplaced", "ignored" or "cleanup", optionally followed by ":most" or ":least".
pub fn show_list_snapshot(app: &AppWindow, dir: &Path, list: &str) -> Result<()> {
    if ui_level(app) < Level::Standard {
        return Ok(());
    }
    let db = Db::open(&dir.join("hub.db"))?;
    let (view, sort) = list.split_once(':').unwrap_or((list, ""));
    app.set_list_view(match view {
        "ignored" => 1,
        "cleanup" => 2,
        _ => 0,
    });
    app.set_list_sort(match sort {
        "most" => 1,
        "least" => 2,
        _ => 0,
    });
    app.set_catalog_pane(crate::CatalogPane::Unplaced);
    family_ui::show_lists(app, hub_core::avatar_flags::avatar_lists(&db)?);
    Ok(())
}

pub fn show_extra_snapshot(app: &AppWindow, dir: &Path, extra: ExtraSnapshot<'_>) -> Result<()> {
    let required = match extra {
        ExtraSnapshot::WorldHint => Level::Standard,
        ExtraSnapshot::Photos(_) | ExtraSnapshot::Diff => Level::Everything,
    };
    if ui_level(app) < required {
        return Ok(());
    }
    let db = Db::open(&dir.join("hub.db"))?;
    match extra {
        ExtraSnapshot::Photos(files) => photo_ui::show_photos_snapshot(&db, app, dir, files),
        ExtraSnapshot::Diff => extras_ui::show_diff_snapshot(&db, app),
        ExtraSnapshot::WorldHint => extras_ui::show_hint_snapshot(&db, app),
    }
}

fn ui_level(app: &AppWindow) -> Level {
    Level::from_index(app.global::<UiLevel>().get_level()).unwrap_or_default()
}

fn apply_level(app: &AppWindow, level: Level) {
    let required = match app.get_catalog_pane() {
        CatalogPane::Avatars => Level::Minimal,
        CatalogPane::Stats | CatalogPane::Unplaced => Level::Standard,
        CatalogPane::Family => Level::Everything,
    };
    if level < required {
        app.set_catalog_pane(CatalogPane::Avatars);
    }
    app.global::<UiLevel>().set_level(level.index());
    app.set_level_choice(level.index());
    if level < Level::Everything {
        app.set_family_edit_open(false);
        app.set_diff_open(false);
        if app.get_look_editor_mode() == LookEditorMode::SaveMix {
            app.set_look_editor_mode(LookEditorMode::Closed);
        }
    }
    if level < Level::Standard {
        app.set_favourites_open(false);
        extras_ui::show_world_hint(app, None);
    }
    app.global::<Notes>().invoke_hide_features();
}

fn gem_label(tile: &Tile, height: f32) -> (f32, f32, f32) {
    let (x, preferred_y) = tile.label_at;
    let half_height = 32.0_f32.min(height / 2.0);
    let bounds = |y| gem_label_bounds(tile, x, y, half_height);
    [0.0, -28.0, 28.0, -56.0, 56.0]
        .into_iter()
        .map(|offset| (preferred_y + offset).clamp(half_height, height - half_height))
        .filter_map(|y| {
            bounds(y).map(|(x, width)| {
                (
                    (x, y, width),
                    width.min(112.0) - (y - preferred_y).abs() / 4.0,
                )
            })
        })
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
        .map_or((x, preferred_y, 70.0), |(label, _)| label)
}

fn gem_label_bounds(tile: &Tile, x: f32, y: f32, half_height: f32) -> Option<(f32, f32)> {
    let mut left: f32 = 0.0;
    let mut right = f32::INFINITY;
    for level in [y - half_height, y, y + half_height] {
        // Intersect the three lines occupied by the icon, label and count with the tile.
        let mut crossings = Vec::new();
        for (&(x0, y0), &(x1, y1)) in tile.points.iter().zip(tile.points.iter().cycle().skip(1)) {
            if (y0 > level) != (y1 > level) {
                crossings.push(x0 + (level - y0) * (x1 - x0) / (y1 - y0));
            }
        }
        crossings.sort_by(f32::total_cmp);
        if let Some(span) = crossings.as_chunks::<2>().0.iter().min_by(|a, b| {
            let distance = |span: &[f32; 2]| (x - x.clamp(span[0], span[1])).abs();
            distance(a).total_cmp(&distance(b))
        }) {
            left = left.max(span[0]);
            right = right.min(span[1]);
        }
    }
    if left < right && right.is_finite() {
        let width = (right - left - 8.0).clamp(0.0, 125.0);
        let center = x.clamp(left + width / 2.0, right - width / 2.0);
        Some((center, width))
    } else {
        None
    }
}

impl Catalog {
    fn refresh_status(&self, app: &AppWindow) {
        let weak = app.as_weak();
        let show_hint = ui_level(app) >= Level::Standard;
        self.status_worker.run(
            Box::new(move |db, _| {
                Ok((
                    read_status(db)?,
                    read_look_availability(db),
                    if show_hint {
                        extras_ui::current_hint(db)
                    } else {
                        Ok(None)
                    },
                ))
            }),
            move |result| {
                let _ = weak.upgrade_in_event_loop(move |app| match result {
                    Ok((status, availability, hint)) => {
                        status.show(&app);
                        availability.show(&app);
                        if show_hint && ui_level(&app) >= Level::Standard {
                            match hint {
                                Ok(hint) => extras_ui::show_world_hint(&app, hint),
                                Err(error) => report_error(&error),
                            }
                        }
                    }
                    Err(error) => report_error(&error),
                });
            },
        );
    }

    fn run<T: Send + 'static>(
        self: &Arc<Self>,
        app: &AppWindow,
        job: Job<T>,
        done: impl FnOnce(&Arc<Self>, AppWindow, Result<T>) + Send + 'static,
    ) {
        let weak = app.as_weak();
        let data = self.clone();
        self.worker.run(job, move |result| {
            let _ = weak.upgrade_in_event_loop(move |app| done(&data, app, result));
        });
    }

    fn update_grid(&self, app: &AppWindow) {
        let needle = normalize_name(&app.get_search()).to_lowercase();
        let cards = self.cards.lock().unwrap();
        let mut cards = cards
            .iter()
            .filter(|(card, _)| needle.is_empty() || card.name.to_lowercase().contains(&needle))
            .collect::<Vec<_>>();
        match app.get_sort_by() {
            GridSort::LastWorn => {
                cards.sort_by_cached_key(|(card, _)| (Reverse(card.last_worn_ms), &card.id));
            }
            GridSort::MostWorn => {
                cards.sort_by_cached_key(|(card, _)| (Reverse(card.combined_ms), &card.id));
            }
            GridSort::Name => {
                cards.sort_by_cached_key(|(card, _)| (card.name.to_lowercase(), &card.id))
            }
        }
        app.set_avatar_count(quantity("avatar", cards.len()).into());
        let tiles = cards
            .into_iter()
            .map(|(card, from_rule)| avatar_tile(card, *from_rule))
            .collect::<Vec<_>>();
        app.set_avatars(ModelRc::new(VecModel::from(tiles)));
        update_active_index(app);
    }

    fn select_avatar(self: &Arc<Self>, app: &AppWindow, id: String) {
        if app.get_selected_avatar() != id.as_str() {
            app.set_avatar_info(AvatarInfo::default());
            app.set_family_line("".into());
            app.set_family_edit_open(false);
            app.set_look_editor_mode(crate::LookEditorMode::Closed);
            app.set_favourites_open(false);
            app.set_look_page(0);
            app.set_switch_message("".into());
            app.set_missing_message("".into());
            *self.missing_params.lock().unwrap() = None;
            self.clear_extras(app);
        }
        app.set_selected_avatar(id.as_str().into());
        update_active_index(app);
        let requested = id.clone();
        self.run(
            app,
            Box::new(move |db, dir| AvatarSelection::read(db, dir, &requested)),
            move |data, app, result| {
                if app.get_selected_avatar() == id.as_str() {
                    match result {
                        Ok(detail) => {
                            let listed = detail.is_some();
                            show_avatar(&app, &id, detail);
                            data.refresh_family(&app);
                            if listed {
                                data.refresh_extras(&app, id);
                            }
                        }
                        Err(error) => report_error(&error),
                    }
                }
            },
        );
    }
}

fn show_avatar(app: &AppWindow, id: &str, selection: Option<AvatarSelection>) {
    app.set_selection_missing(selection.is_none());
    app.set_selected_avatar_colour(
        selection
            .as_ref()
            .and_then(|selection| selection.detail.card.colour.as_deref())
            .unwrap_or_default()
            .into(),
    );
    if let Some(selection) = selection {
        app.set_selected_avatar(id.into());
        app.set_avatar_info(avatar_info(selection.detail));
        app.set_family_line(selection.family_line.into());
        selection.looks.show(app);
        update_active_index(app);
    } else {
        app.set_selected_avatar(SharedString::default());
        app.set_avatar_info(AvatarInfo::default());
        app.set_favourites_open(false);
        app.set_family_line("".into());
        look_ui::LookView::default().show(app);
        app.set_active_avatar_index(-1);
    }
}

struct Status {
    current_id: String,
    wearing: String,
    logger: String,
    alive: bool,
}

impl Status {
    fn show(self, app: &AppWindow) {
        app.set_wearing_id(self.current_id.into());
        app.set_wearing_status(self.wearing.into());
        app.set_logger_alive(self.alive);
        app.set_logger_status(self.logger.into());
    }
}

fn read_status(db: &Db) -> Result<Status> {
    let now = Utc::now().timestamp_millis();
    let wearing = queries::now_wearing(db)?;
    let logger = queries::logger_status(db, now)?;
    let (current_id, wearing) = wearing.map_or_else(
        || (String::new(), "Not in VRChat".into()),
        |current| {
            let elapsed = wear_time(now.saturating_sub(current.since_ms), " ");
            (
                current.avatar_id.unwrap_or_default(),
                format!("Wearing {} · {elapsed}", current.name),
            )
        },
    );
    let beat = logger.last_beat_ms.and_then(local_time);
    let logger_text = match (logger.alive, beat) {
        (true, Some(beat)) => format!("Logger on · last beat {}", beat.format("%H:%M")),
        (false, Some(beat)) => format!("Logger off since {}", beat.format("%H:%M")),
        (true, None) => "Logger on".into(),
        (false, None) => "Waiting for the logger".into(),
    };
    Ok(Status {
        current_id,
        wearing,
        logger: logger_text,
        alive: logger.alive,
    })
}

fn update_active_index(app: &AppWindow) {
    let selected = app.get_selected_avatar();
    let index = app
        .get_avatars()
        .iter()
        .position(|card| card.id == selected);
    app.set_active_avatar_index(index.map_or(-1, |index| index as i32));
}

fn report_error(error: &Error) {
    eprintln!("avatar-hub: {error}");
}

fn rgb(hex: &str) -> Color {
    let value = u32::from_str_radix(&hex[1..], 16).expect("six-digit palette colour");
    Color::from_rgb_u8((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

fn local_time(ms: i64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp_millis(ms).map(|time| time.with_timezone(&Local))
}

fn short_date(ms: i64) -> Option<String> {
    local_time(ms).map(|time| time.format("%b %-d").to_string())
}

fn quantity(unit: &str, count: usize) -> String {
    let suffix = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{suffix}")
}

fn wear_time(ms: i64, space: &str) -> String {
    let minutes = ms.max(0) / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}{space}m"),
        (h, 0) => format!("{h}{space}h"),
        (h, m) => format!("{h}{space}h {m}{space}m"),
    }
}

fn avatar_tile(card: &AvatarCard, from_rule: bool) -> AvatarTile {
    let mut hash = DefaultHasher::new();
    card.id.hash(&mut hash);
    let hue = (hash.finish() % 360) as f32;
    let (tint, shade, ink) = card
        .colour
        .as_deref()
        .and_then(folder_ui::hex_colour)
        .map_or_else(
            || {
                (
                    Color::from_hsva(hue, 0.62, 0.45, 1.0),
                    Color::from_hsva((hue + 35.0) % 360.0, 0.68, 0.25, 1.0),
                    rgb("#ffffff"),
                )
            },
            |hex| (rgb(&hex), rgb(&hex), rgb(text_on(&hex))),
        );
    let worn = wear_time(card.combined_ms, "");
    let last = card.last_worn_ms.and_then(short_date);
    let summary = match last {
        Some(date) => format!("{worn} worn · last {date}"),
        None if card.combined_ms > 0 => format!("{worn} worn · date unknown"),
        None => "Never worn".to_owned(),
    };
    AvatarTile {
        id: card.id.as_str().into(),
        name: card.name.as_str().into(),
        initials: initials(&card.name).into(),
        thumbnail_path: card
            .thumb_path
            .as_ref()
            .map_or_else(SharedString::default, |path| {
                path.to_string_lossy().as_ref().into()
            }),
        thumbnail_revision: 0,
        tint,
        shade,
        ink,
        from_rule,
        summary: summary.into(),
    }
}

fn avatar_info(detail: AvatarDetail) -> AvatarInfo {
    let history = detail
        .names
        .iter()
        .filter(|entry| entry.name != detail.card.name)
        .filter_map(|entry| {
            Some(format!(
                "was {} until {}",
                entry.name,
                short_date(entry.last_ms)?
            ))
        })
        .map(SharedString::from)
        .collect::<Vec<_>>();
    AvatarInfo {
        card: avatar_tile(&detail.card, false),
        history: ModelRc::new(VecModel::from(history)),
        wear: format!(
            "logged {} · VRCX {}",
            wear_time(detail.card.logged_ms, " "),
            wear_time(detail.card.vrcx_ms, " ")
        )
        .into(),
        sessions: quantity("session", detail.sessions_7d as usize).into(),
        top_world: detail
            .top_world
            .unwrap_or_else(|| "No world recorded".into())
            .into(),
    }
}
