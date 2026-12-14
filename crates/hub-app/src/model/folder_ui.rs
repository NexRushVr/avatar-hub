use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use hub_core::avatar_flags::{self, AvatarFlag};
use hub_core::db::Db;
use hub_core::folders::{self, Cond, Folder, ItemRef, Rule};
use hub_core::gem::{page_sizes, text_on};
use hub_core::levels::{self, Level};
use hub_core::names::next_suggestion;
use hub_core::queries::{self, AvatarCard, AvatarView};
use hub_core::{Error, Result};
use rusqlite::{Transaction, TransactionBehavior};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{AppWindow, EditorMode, FolderAction, FolderTile, PaletteColour, RuleRow, ToastKind};

use super::{apply_level, quantity, rgb, show_avatar, ui_level, AvatarSelection, Catalog};

const BUILT_INS: [(AvatarView, &str, &str); 3] = [
    (AvatarView::Recent, "Recent", "#ff7ab6"),
    (AvatarView::All, "All", "#55458d"),
    (AvatarView::Unsorted, "Unsorted", "#35364d"),
];
const PALETTE: [&str; 15] = [
    "#ff7ab6", "#ff9ec7", "#f4eefa", "#c9b8ff", "#7a6cff", "#34344a", "#5b5b70", "#4fc3f7",
    "#6fd6ff", "#47d1b5", "#7be38a", "#ffc857", "#fff3d6", "#ff8fa3", "#b3263e",
];
const ICONS: [&str; 24] = [
    "★", "♥", "✦", "☾", "☀", "♪", "✿", "❄", "⚡", "◆", "●", "▲", "✚", "☁", "♛", "⚑", "✎", "☕",
    "⌂", "✈", "⚙", "☺", "♞", "✂",
];
const FAMILY_FIELDS: [&str; 5] = ["base", "version", "outfit", "colourway", "project"];
const DELETE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    BuiltIn(AvatarView),
    Stats,
    Folder(i64),
}

impl View {
    fn from_tile(id: &str) -> Option<Self> {
        if id.eq_ignore_ascii_case("Stats") {
            return Some(Self::Stats);
        }
        BUILT_INS
            .iter()
            .find(|(_, name, _)| name.eq_ignore_ascii_case(id))
            .map(|(view, _, _)| Self::BuiltIn(*view))
            .or_else(|| id.parse().ok().map(Self::Folder))
    }

    fn folder(self) -> Option<i64> {
        match self {
            Self::Folder(id) => Some(id),
            Self::BuiltIn(_) | Self::Stats => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Navigation {
    level: Option<i64>,
    view: View,
    page: usize,
}

impl Default for Navigation {
    fn default() -> Self {
        Self {
            level: None,
            view: View::BuiltIn(AvatarView::Recent),
            page: 0,
        }
    }
}

impl Navigation {
    pub(super) fn initial(db: &Db, name: Option<&str>, level: Level) -> Result<Self> {
        let mut nav = Self::default();
        if let Some(name) = name {
            let view = match View::from_tile(name) {
                Some(view @ (View::BuiltIn(_) | View::Stats)) => view,
                _ => {
                    let mut parent = None;
                    for part in name.split('/') {
                        parent = folders::children(db, parent)?
                            .iter()
                            .find(|folder| folder.name.eq_ignore_ascii_case(part))
                            .map(|folder| folder.id);
                        if parent.is_none() {
                            return Err(other(format!("Folder path not found: {name}")));
                        }
                    }
                    View::Folder(parent.ok_or_else(|| other("Folder path is empty"))?)
                }
            };
            let tree = read_tree(db)?;
            nav.open(view, &tree)?;
            nav.reveal_in_level(&tree, view.folder(), level);
        }
        Ok(nav)
    }

    fn open(&mut self, view: View, tree: &[Folder]) -> Result<()> {
        let level = match view {
            View::BuiltIn(_) | View::Stats => None,
            View::Folder(id) if has_children(tree, id) => Some(id),
            View::Folder(id) => folder(tree, id)?.parent_id,
        };
        if self.level != level {
            self.page = 0;
        }
        self.level = level;
        self.view = view;
        Ok(())
    }

    fn reveal_in_level(&mut self, tree: &[Folder], id: Option<i64>, level: Level) {
        let Some(id) = id else { return };
        let built_ins = if self.level.is_none() {
            BUILT_INS.len() + usize::from(level >= Level::Standard)
        } else {
            0
        };
        let siblings: Vec<_> = tree
            .iter()
            .filter(|folder| folder.parent_id == self.level)
            .collect();
        if let Some(index) = siblings.iter().position(|folder| folder.id == id) {
            let mut end = 0;
            let pages = page_sizes(siblings.len() + built_ins, 10);
            self.page = pages
                .iter()
                .position(|size| {
                    end += size;
                    index + built_ins < end
                })
                .unwrap_or_default();
        }
    }
}

#[derive(Default)]
pub(super) struct FolderState {
    nav: Navigation,
    tree: Vec<Folder>,
    delete: Option<(i64, bool, Instant)>,
}

pub(super) struct ViewData {
    nav: Navigation,
    tree: Vec<Folder>,
    tiles: Vec<FolderTile>,
    cards: Vec<(AvatarCard, bool)>,
    pages: usize,
    name: String,
    path: String,
    chosen: i32,
}

pub(super) fn folder_page(total: usize, requested: usize) -> (Vec<usize>, usize, Range<usize>) {
    let sizes = page_sizes(total, 10);
    let page = requested.min(sizes.len().saturating_sub(1));
    let start = sizes.iter().take(page).sum();
    let end = start + sizes.get(page).copied().unwrap_or(0);
    (sizes, page, start..end)
}

fn read_tree(db: &Db) -> Result<Vec<Folder>> {
    fn visit(db: &Db, parent: Option<i64>, tree: &mut Vec<Folder>) -> Result<()> {
        for folder in folders::children(db, parent)? {
            let id = folder.id;
            tree.push(folder);
            visit(db, Some(id), tree)?;
        }
        Ok(())
    }
    let mut tree = Vec::new();
    visit(db, None, &mut tree)?;
    Ok(tree)
}

fn folder(tree: &[Folder], id: i64) -> Result<&Folder> {
    tree.iter()
        .find(|folder| folder.id == id)
        .ok_or_else(|| other("Folder is unavailable"))
}

fn folder_path(tree: &[Folder], mut id: Option<i64>) -> String {
    let mut names = Vec::new();
    while let Some(entry) = id.and_then(|id| folder(tree, id).ok()) {
        names.push(entry.name.as_str());
        id = entry.parent_id;
    }
    names.reverse();
    names.join(" › ")
}

fn has_children(tree: &[Folder], id: i64) -> bool {
    tree.iter().any(|folder| folder.parent_id == Some(id))
}

type Membership = HashMap<String, bool>;

fn avatar_membership(db: &Db, id: i64, now: i64) -> Result<Membership> {
    Ok(folders::folder_items(db, id, now)?
        .into_iter()
        .filter_map(|entry| match entry.item {
            ItemRef::Avatar(id) => Some((id, entry.from_rule)),
            ItemRef::Look(_) => None,
        })
        .collect())
}

pub(super) fn read_view(
    db: &Db,
    dir: &Path,
    mut nav: Navigation,
    level: Level,
) -> Result<ViewData> {
    let tree = read_tree(db)?;
    if nav.level.is_some_and(|id| folder(&tree, id).is_err())
        || (nav.view == View::Stats && level < Level::Standard)
    {
        nav = Navigation::default();
    }
    if nav
        .view
        .folder()
        .is_some_and(|id| folder(&tree, id).is_err())
    {
        nav.view = nav
            .level
            .map_or(View::BuiltIn(AvatarView::Recent), View::Folder);
    }
    let now = Utc::now().timestamp_millis();
    let mut ids = Vec::new();
    let counts = if nav.level.is_none() {
        ids.extend(BUILT_INS.map(|(view, _, _)| View::BuiltIn(view)));
        if level >= Level::Standard {
            ids.push(View::Stats);
        }
        let (recent, all, unsorted) = queries::view_counts(db)?;
        [recent, all, unsorted]
    } else {
        [0; 3]
    };
    ids.extend(
        tree.iter()
            .filter(|folder| folder.parent_id == nav.level)
            .map(|folder| View::Folder(folder.id)),
    );
    let (sizes, page, range) = folder_page(ids.len(), nav.page);
    nav.page = page;
    let path = folder_path(&tree, nav.level);
    let (name, view, membership) = match nav.view {
        View::Stats => ("Stats".into(), AvatarView::Recent, None),
        View::BuiltIn(view) => (builtin(view).0.to_owned(), view, None),
        View::Folder(id) => (
            folder(&tree, id)?.name.clone(),
            AvatarView::All,
            Some(avatar_membership(db, id, now)?),
        ),
    };
    let cards = if nav.view == View::Stats {
        Vec::new()
    } else {
        queries::avatars(db, view, dir)?
    }
    .into_iter()
    .filter_map(|card| {
        let from_rule = membership
            .as_ref()
            .map_or(Some(false), |items| items.get(&card.id).copied())?;
        Some((card, from_rule))
    })
    .collect();
    let page_ids = &ids[range];
    let chosen = page_ids
        .iter()
        .position(|view| *view == nav.view)
        .map_or(-1, |index| index as i32);
    let tiles = page_ids
        .iter()
        .map(|view| match *view {
            View::Stats => {
                let mut stats = tile("Stats", "Stats", "▥", "#413459", 0, false);
                stats.count = "".into();
                Ok(stats)
            }
            View::BuiltIn(view) => {
                let (label, fill, index) = builtin(view);
                Ok(tile(label, label, "", fill, counts[index], false))
            }
            View::Folder(id) => {
                let entry = folder(&tree, id)?;
                let count = if nav.view == *view {
                    membership.as_ref().map_or(0, Membership::len)
                } else {
                    avatar_membership(db, id, now)?.len()
                };
                let fill = entry.colour.as_deref().and_then(hex_colour);
                Ok(tile(
                    &id.to_string(),
                    &entry.name,
                    entry.icon.as_deref().unwrap_or_default(),
                    fill.as_deref().unwrap_or("#55458d"),
                    count,
                    true,
                ))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ViewData {
        nav,
        tree,
        tiles,
        cards,
        pages: sizes.len(),
        name,
        path,
        chosen,
    })
}

fn builtin(view: AvatarView) -> (&'static str, &'static str, usize) {
    let index = BUILT_INS
        .iter()
        .position(|entry| entry.0 == view)
        .expect("built-in folder");
    (BUILT_INS[index].1, BUILT_INS[index].2, index)
}

fn tile(id: &str, name: &str, icon: &str, fill: &str, count: usize, editable: bool) -> FolderTile {
    FolderTile {
        id: id.into(),
        name: name.into(),
        icon: icon.into(),
        count: quantity("avatar", count).into(),
        fill: rgb(fill),
        ink: rgb(text_on(fill)),
        editable,
    }
}

pub(super) fn drop_avatar(db: &Db, id: i64, avatar: &str) -> Result<String> {
    if !queries::avatar_is_listed(db, avatar)? {
        return Err(other("Avatar is unavailable"));
    }
    let tree = read_tree(db)?;
    let name = &folder(&tree, id)?.name;
    folders::add_item(db, id, &ItemRef::Avatar(avatar.to_owned()))?;
    Ok(format!("Added to {name}"))
}

pub(super) fn hex_colour(value: &str) -> Option<String> {
    let value = value.trim();
    let hex = value.strip_prefix('#').unwrap_or(value);
    (hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| format!("#{}", hex.to_ascii_lowercase()))
}

pub(super) fn colour(value: &str) -> Result<Option<String>> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    hex_colour(value)
        .map(Some)
        .ok_or_else(|| other("Enter a six-digit hex colour"))
}

fn other(message: impl Into<String>) -> Error {
    Error::Other(message.into())
}

pub(super) fn model<T: Clone + 'static>(values: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(values.into_iter().collect::<Vec<_>>()))
}

#[derive(Default)]
struct Change {
    toast: Option<String>,
    rename: Option<(i64, String)>,
    show_catalog: bool,
}

impl Change {
    fn toast(message: String) -> Self {
        Self {
            toast: Some(message),
            ..Self::default()
        }
    }
}

impl Catalog {
    pub(super) fn bind_folders(self: &Arc<Self>, app: &AppWindow) {
        app.set_colour_presets(model(PALETTE.map(|hex| PaletteColour {
            hex: hex.into(),
            fill: rgb(hex),
        })));
        app.set_folder_icons(model(ICONS.map(SharedString::from)));

        let (weak, data) = (app.as_weak(), self.clone());
        app.on_change_ui_level(move |index| {
            if let (Some(app), Some(level)) = (weak.upgrade(), Level::from_index(index)) {
                data.change_level(&app, level);
            }
        });
        let weak = app.as_weak();
        let data = self.clone();
        app.on_drill(move |index| {
            if let Some(app) = weak.upgrade() {
                if let Some(view) = app
                    .get_folders()
                    .row_data(index as usize)
                    .and_then(|tile| View::from_tile(&tile.id))
                {
                    data.navigate(&app, false, move |db, nav, _| {
                        nav.open(view, &read_tree(db)?)?;
                        Ok(Change {
                            show_catalog: true,
                            ..Change::default()
                        })
                    });
                }
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_back(move || {
            if let Some(app) = weak.upgrade() {
                data.navigate(&app, false, |db, nav, ui_level| {
                    if let Some(id) = nav.level {
                        let tree = read_tree(db)?;
                        let level = folder(&tree, id)?.parent_id;
                        *nav = Navigation {
                            level,
                            view: level.map_or(View::BuiltIn(AvatarView::Recent), View::Folder),
                            page: 0,
                        };
                        nav.reveal_in_level(&tree, Some(id), ui_level);
                    }
                    Ok(Change {
                        show_catalog: true,
                        ..Change::default()
                    })
                });
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_folder_page(move |page| {
            if let Some(app) = weak.upgrade() {
                data.navigate(&app, false, move |_, nav, _| {
                    nav.page = page.max(0) as usize;
                    Ok(Change::default())
                });
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_drop(move |folder_id, avatar_id| {
            if let (Some(app), Ok(id)) = (weak.upgrade(), folder_id.parse()) {
                let avatar = avatar_id.to_string();
                data.navigate(&app, false, move |db, _, _| {
                    Ok(Change::toast(drop_avatar(db, id, &avatar)?))
                });
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_folder_context(move |id| {
            if let (Some(app), Ok(id)) = (weak.upgrade(), id.parse()) {
                if !app.get_folder_busy() {
                    let mut state = data.folders.lock().unwrap();
                    state.delete = None;
                    if let Ok(entry) = folder(&state.tree, id) {
                        app.set_editor_error("".into());
                        app.set_delete_label("Delete".into());
                        app.set_editor_target(id.to_string().into());
                        app.set_editor_name(entry.name.as_str().into());
                        app.set_editor_mode(EditorMode::FolderMenu);
                    }
                }
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_avatar_context(move |id| {
            let Some(app) = weak.upgrade() else { return };
            if app.get_folder_busy() || id.is_empty() {
                return;
            }
            let card = data
                .cards
                .lock()
                .unwrap()
                .iter()
                .find(|(card, _)| card.id == id.as_str())
                .map(|(card, _)| {
                    (
                        SharedString::from(card.name.as_str()),
                        SharedString::from(card.colour.as_deref().unwrap_or_default()),
                    )
                });
            let can_remove = card.is_some();
            let Some((name, colour)) = card.or_else(|| {
                let selected = app.get_avatar_info().card;
                (selected.id == id).then(|| (selected.name, app.get_selected_avatar_colour()))
            }) else {
                return;
            };
            app.set_editor_error("".into());
            app.set_editor_target(id.clone());
            app.set_editor_name(name);
            app.set_editor_value(colour);
            app.set_editor_can_remove(can_remove);
            app.set_editor_flag("?".into());
            app.set_editor_mode(EditorMode::AvatarMenu);
            let target = id.to_string();
            data.run(
                &app,
                Box::new(move |db, _| avatar_flags::flag_of(db, &target)),
                move |_, app, result| {
                    if app.get_editor_target() != id
                        || app.get_editor_mode() != EditorMode::AvatarMenu
                    {
                        return;
                    }
                    match result {
                        Ok(flag) => app.set_editor_flag(flag.map_or("", AvatarFlag::as_str).into()),
                        Err(error) => super::report_error(&error),
                    }
                },
            );
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_folder_action(move |action, value| {
            if let Some(app) = weak.upgrade() {
                if !app.get_folder_busy() {
                    if let Err(error) = data.folder_action(&app, action, value.to_string()) {
                        show_error(&app, error);
                    }
                }
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_expire_delete(move || {
            data.folders.lock().unwrap().delete = None;
            if let Some(app) = weak.upgrade() {
                app.set_delete_label("Delete".into());
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_preview_rule(move || {
            if let Some(app) = weak.upgrade() {
                data.preview_rule(&app);
            }
        });
        let weak = app.as_weak();
        app.on_edit_rule_row(move |index, row| {
            if let Some(app) = weak.upgrade() {
                let rows = app.get_rule_rows();
                rows.set_row_data(index as usize, row);
            }
        });
        let weak = app.as_weak();
        app.on_add_rule_row(move || {
            if let Some(app) = weak.upgrade() {
                let mut rows = app.get_rule_rows().iter().collect::<Vec<_>>();
                rows.push(RuleRow::default());
                app.set_rule_rows(model(rows));
            }
        });
        let weak = app.as_weak();
        app.on_remove_rule_row(move |index| {
            if let Some(app) = weak.upgrade() {
                app.set_rule_rows(model(
                    app.get_rule_rows()
                        .iter()
                        .enumerate()
                        .filter_map(|(i, row)| (i != index as usize).then_some(row)),
                ));
            }
        });
    }

    pub(super) fn show_view(&self, app: &AppWindow, view: ViewData) {
        app.set_folders(model(view.tiles));
        app.set_folder_name(view.name.into());
        app.set_folder_path(view.path.into());
        app.set_active_folder(view.chosen);
        app.set_stats_folder_active(view.nav.view == View::Stats);
        app.set_selected_folder(
            view.nav
                .view
                .folder()
                .map_or_else(SharedString::default, |id| id.to_string().into()),
        );
        app.set_page_count(view.pages as i32);
        app.set_current_page(view.nav.page as i32);
        let mut state = self.folders.lock().unwrap();
        state.nav = view.nav;
        state.tree = view.tree;
        drop(state);
        *self.cards.lock().unwrap() = view.cards;
        self.update_grid(app);
    }

    fn change_level(self: &Arc<Self>, app: &AppWindow, level: Level) {
        let previous = ui_level(app);
        if app.get_folder_busy() || previous == level {
            app.set_level_choice(previous.index());
            return;
        }
        app.set_folder_busy(true);
        let nav = self.folders.lock().unwrap().nav;
        self.run(
            app,
            Box::new(move |db, dir| {
                let view = read_view(db, dir, nav, level)?;
                levels::set_level(db, level)?;
                Ok(view)
            }),
            move |data, app, result| {
                app.set_folder_busy(false);
                match result {
                    Ok(view) => {
                        apply_level(&app, level);
                        data.show_view(&app, view);
                        if previous < Level::Standard && level >= Level::Standard {
                            data.refresh_status(&app);
                            data.refresh_unplaced(&app);
                        }
                        if level == Level::Everything {
                            let avatar = app.get_avatar_info().card.id;
                            if !avatar.is_empty() {
                                data.refresh_extras(&app, avatar.to_string());
                            }
                        } else if previous == Level::Everything {
                            data.clear_extras(&app);
                        }
                    }
                    Err(error) => {
                        app.set_level_choice(previous.index());
                        show_error(&app, error);
                    }
                }
            },
        );
    }

    pub(super) fn refresh_live(self: &Arc<Self>, app: &AppWindow) {
        if app.get_refresh_blocked() {
            return;
        }
        let state = self.folders.lock().unwrap();
        if !state.tree.iter().any(|folder| folder.rule.is_some()) {
            return;
        }
        let nav = state.nav;
        drop(state);
        let level = ui_level(app);
        self.run(
            app,
            Box::new(move |db, dir| read_view(db, dir, nav, level)),
            move |data, app, result| {
                if !app.get_refresh_blocked()
                    && ui_level(&app) == level
                    && data.folders.lock().unwrap().nav == nav
                {
                    match result {
                        Ok(view) => {
                            let index = app.get_active_avatar_index();
                            data.show_view(&app, view);
                            app.invoke_keep_grid_scroll(index);
                        }
                        Err(error) => super::report_error(&error),
                    }
                }
            },
        );
    }

    pub(super) fn open_all(self: &Arc<Self>, app: &AppWindow) {
        let level = ui_level(app);
        app.set_folder_busy(true);
        self.run(
            app,
            Box::new(move |db, dir| {
                let nav = Navigation {
                    view: View::BuiltIn(AvatarView::All),
                    ..Navigation::default()
                };
                read_view(db, dir, nav, level)
            }),
            |data, app, result| {
                app.set_folder_busy(false);
                match result {
                    Ok(view) => data.show_view(&app, view),
                    Err(error) => show_error(&app, error),
                }
            },
        );
    }

    pub(super) fn reload_view(self: &Arc<Self>, app: &AppWindow) {
        if app.get_refresh_blocked() {
            self.view_stale.store(true, Ordering::Relaxed);
            return;
        }
        self.view_stale.store(false, Ordering::Relaxed);
        app.set_folder_busy(true);
        let nav = self.folders.lock().unwrap().nav;
        let level = ui_level(app);
        let selected = app.get_selected_avatar();
        let avatar = selected.clone();
        self.run(
            app,
            Box::new(move |db, dir| {
                let view = read_view(db, dir, nav, level)?;
                let detail = if avatar.is_empty() {
                    None
                } else {
                    AvatarSelection::read(db, dir, &avatar)?
                };
                Ok((view, detail))
            }),
            move |data, app, result| {
                app.set_folder_busy(false);
                if app.get_refresh_blocked() {
                    data.view_stale.store(true, Ordering::Relaxed);
                    return;
                }
                match result {
                    Ok((view, detail)) => {
                        let index = app.get_active_avatar_index();
                        data.show_view(&app, view);
                        if !selected.is_empty() && app.get_selected_avatar() == selected {
                            show_avatar(&app, &selected, detail);
                        }
                        app.invoke_keep_grid_scroll(index);
                    }
                    Err(error) => {
                        data.view_stale.store(true, Ordering::Relaxed);
                        super::report_error(&error);
                    }
                }
            },
        );
    }

    fn navigate(
        self: &Arc<Self>,
        app: &AppWindow,
        close_editor: bool,
        change: impl FnOnce(&Db, &mut Navigation, Level) -> Result<Change> + Send + 'static,
    ) {
        if app.get_folder_busy() {
            return;
        }
        app.set_editor_error("".into());
        app.set_folder_busy(true);
        let level = ui_level(app);
        let mut nav = self.folders.lock().unwrap().nav;
        self.run(
            app,
            Box::new(move |db, dir| {
                let change = change(db, &mut nav, level)?;
                Ok((read_view(db, dir, nav, level)?, change))
            }),
            move |data, app, result| {
                app.set_folder_busy(false);
                match result {
                    Ok((view, change)) => {
                        let was_stats = app.get_stats_folder_active();
                        let selected = view.nav.view;
                        data.show_view(&app, view);
                        if change.show_catalog {
                            if selected == View::Stats {
                                data.open_stats(&app);
                            } else if was_stats {
                                app.set_catalog_pane(crate::CatalogPane::Avatars);
                            }
                        }
                        if close_editor {
                            app.set_editor_mode(EditorMode::Closed);
                            app.set_renaming(false);
                            let avatar = app.get_selected_avatar();
                            if !avatar.is_empty() {
                                data.select_avatar(&app, avatar.to_string());
                            }
                        }
                        if let Some((id, name)) = change.rename {
                            app.set_editor_target(id.to_string().into());
                            app.set_editor_name(name.into());
                            app.set_renaming(true);
                        }
                        if let Some(message) = change.toast {
                            app.invoke_show_toast(message.into(), ToastKind::Ok);
                        }
                    }
                    Err(error) => show_error(&app, error),
                }
            },
        );
    }

    fn folder_action(
        self: &Arc<Self>,
        app: &AppWindow,
        action: FolderAction,
        value: String,
    ) -> Result<()> {
        let target = app.get_editor_target().to_string();
        let id = || {
            target
                .parse::<i64>()
                .map_err(|_| other("Choose a folder first"))
        };
        let state = self.folders.lock().unwrap();
        app.set_editor_error("".into());
        match action {
            FolderAction::Create => {
                drop(state);
                self.navigate(app, true, |db, nav, level| {
                    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
                    let siblings = folders::children(db, nav.level)?;
                    let name =
                        next_suggestion("Folder", siblings.into_iter().map(|folder| folder.name));
                    let id = folders::create_folder(db, nav.level, &name)?;
                    tx.commit()?;
                    nav.view = View::Folder(id);
                    nav.reveal_in_level(&read_tree(db)?, Some(id), level);
                    Ok(Change {
                        rename: Some((id, name)),
                        ..Change::default()
                    })
                });
            }
            FolderAction::Rename => {
                app.set_editor_mode(EditorMode::Closed);
                app.set_renaming(true);
            }
            FolderAction::Colour | FolderAction::Icon | FolderAction::Rule => {
                let entry = folder(&state.tree, id()?)?;
                let mode = match action {
                    FolderAction::Colour => {
                        app.set_editor_value(entry.colour.as_deref().unwrap_or_default().into());
                        EditorMode::FolderColour
                    }
                    FolderAction::Icon => EditorMode::Icon,
                    _ => {
                        let rows = entry
                            .rule
                            .iter()
                            .flat_map(|rule| rule.all.iter().map(rule_row));
                        app.set_rule_rows(model(rows));
                        EditorMode::Rule
                    }
                };
                app.set_editor_mode(mode);
            }
            FolderAction::AvatarColour => app.set_editor_mode(EditorMode::AvatarColour),
            FolderAction::Flag => {
                if ui_level(app) < Level::Standard {
                    return Ok(());
                }
                let flag = AvatarFlag::parse(&value);
                if flag.is_none() && !value.is_empty() {
                    return Err(other("Unknown avatar mark"));
                }
                let name = app.get_editor_name().to_string();
                drop(state);
                self.navigate(app, true, move |db, _, _| {
                    avatar_flags::set_flag(db, &target, flag)?;
                    Ok(Change::toast(match flag {
                        Some(AvatarFlag::Ignored) => format!("Ignoring {name}"),
                        Some(AvatarFlag::Cleanup) => format!("{name} marked for cleanup"),
                        None => format!("{name} is back in the normal lists"),
                    }))
                });
                if app.get_catalog_pane() == crate::CatalogPane::Unplaced {
                    self.refresh_unplaced(app);
                }
            }
            FolderAction::Move | FolderAction::Add => {
                let moving = action == FolderAction::Move;
                let mut labels = Vec::new();
                let mut ids = Vec::new();
                if moving {
                    labels.push("Top level".into());
                    ids.push("".into());
                }
                for entry in &state.tree {
                    labels.push(folder_path(&state.tree, Some(entry.id)).into());
                    ids.push(entry.id.to_string().into());
                }
                app.set_destination_labels(model(labels));
                app.set_destination_ids(model(ids));
                app.set_editor_mode(if moving {
                    EditorMode::Move
                } else {
                    EditorMode::Add
                });
            }
            FolderAction::Delete => {
                drop(state);
                self.delete_folder(app, id()?)?;
            }
            FolderAction::Remove => {
                let id = state
                    .nav
                    .view
                    .folder()
                    .ok_or_else(|| other("Choose a user folder first"))?;
                let name = folder(&state.tree, id)?.name.clone();
                drop(state);
                self.navigate(app, true, move |db, _, _| {
                    let item = ItemRef::Avatar(target.clone());
                    folders::remove_item(db, id, &item)?;
                    let remains = folders::folder_contents(db, id, Utc::now().timestamp_millis())?
                        .contains(&item);
                    let message = if remains {
                        format!("Still in a subfolder of {name}")
                    } else {
                        format!("Removed from {name}")
                    };
                    Ok(Change::toast(message))
                });
            }
            FolderAction::SaveName => {
                let id = id()?;
                let value = value.trim().to_owned();
                drop(state);
                if value.is_empty() {
                    app.set_renaming(false);
                    return Ok(());
                }
                self.navigate(app, true, move |db, nav, level| {
                    folders::update_folder(db, id, Some(&value), None, None, None)?;
                    nav.reveal_in_level(&read_tree(db)?, Some(id), level);
                    Ok(Change::default())
                });
            }
            FolderAction::SaveColour => {
                let fill = colour(&value)?;
                let mode = app.get_editor_mode();
                drop(state);
                self.navigate(app, true, move |db, _, _| {
                    if mode == EditorMode::AvatarColour {
                        queries::set_avatar_colour(db, &target, fill.as_deref())?;
                    } else {
                        let id = target.parse().map_err(|_| other("Choose a folder first"))?;
                        folders::update_folder(db, id, None, Some(fill.as_deref()), None, None)?;
                    }
                    Ok(Change::default())
                });
            }
            FolderAction::SaveIcon => {
                let id = id()?;
                if !value.is_empty() && !ICONS.contains(&value.as_str()) {
                    return Err(other("Choose a folder icon"));
                }
                drop(state);
                self.navigate(app, true, move |db, _, _| {
                    let icon = (!value.is_empty()).then_some(value.as_str());
                    folders::update_folder(db, id, None, None, Some(icon), None)?;
                    Ok(Change::default())
                });
            }
            FolderAction::SaveRule => {
                let id = id()?;
                let rule = make_rule(app.get_rule_rows().iter())?;
                drop(state);
                self.navigate(app, true, move |db, _, _| {
                    folders::update_folder(db, id, None, None, None, Some(rule.as_ref()))?;
                    Ok(Change::default())
                });
            }
            FolderAction::SaveDestination => {
                let destination = (!value.is_empty())
                    .then(|| value.parse::<i64>())
                    .transpose()
                    .map_err(|_| other("Choose a destination folder"))?;
                if app.get_editor_mode() == EditorMode::Add {
                    let destination =
                        destination.ok_or_else(|| other("Choose a destination folder"))?;
                    drop(state);
                    self.navigate(app, true, move |db, _, _| {
                        Ok(Change::toast(drop_avatar(db, destination, &target)?))
                    });
                } else {
                    let id = id()?;
                    let sort = folder(&state.tree, id)?.sort;
                    drop(state);
                    self.navigate(app, true, move |db, _, _| {
                        folders::move_folder(db, id, destination, sort)?;
                        Ok(Change::default())
                    });
                }
            }
        }
        Ok(())
    }

    fn delete_folder(self: &Arc<Self>, app: &AppWindow, id: i64) -> Result<()> {
        let mut state = self.folders.lock().unwrap();
        let entry = folder(&state.tree, id)?;
        let with_children = has_children(&state.tree, id);
        let now = Instant::now();
        if state.delete.is_some_and(|(target, contents, at)| {
            target == id && contents == with_children && now.duration_since(at) < DELETE_TIMEOUT
        }) {
            let message = format!("Deleted {}", entry.name);
            let parent = entry.parent_id;
            state.delete = None;
            drop(state);
            app.set_delete_label("Delete".into());
            self.navigate(app, true, move |db, nav, _| {
                folders::delete_folder(db, id, with_children)?;
                if nav.level == Some(id) {
                    nav.level = parent;
                    nav.page = 0;
                }
                Ok(Change::toast(message))
            });
        } else {
            state.delete = Some((id, with_children, now));
            app.set_delete_label(
                if with_children {
                    "Delete with contents?"
                } else {
                    "Delete folder?"
                }
                .into(),
            );
            app.invoke_start_delete_timer();
        }
        Ok(())
    }

    fn preview_rule(self: &Arc<Self>, app: &AppWindow) {
        let serial = app.get_rule_revision();
        match make_rule(app.get_rule_rows().iter()) {
            Ok(Some(rule)) => self.run(
                app,
                Box::new(move |db, _| {
                    folders::rule_preview_count(db, &rule, Utc::now().timestamp_millis())
                }),
                move |_, app, result| {
                    if app.get_editor_mode() == EditorMode::Rule
                        && app.get_rule_revision() == serial
                    {
                        let text = match result {
                            Ok(1) => "1 avatar matches the rule".to_owned(),
                            Ok(count) => format!("{count} avatars match the rule"),
                            Err(error) => error.to_string(),
                        };
                        app.set_rule_count(text.into());
                    }
                },
            ),
            Ok(None) => app.set_rule_count("No rule".into()),
            Err(error) => app.set_rule_count(error.to_string().into()),
        }
    }
}

fn show_error(app: &AppWindow, error: Error) {
    let message: SharedString = error.to_string().into();
    app.set_editor_error(message.clone());
    app.invoke_show_toast(message, ToastKind::Error);
}

fn rule_row(cond: &Cond) -> RuleRow {
    let (kind, value) = match cond {
        Cond::NameContains { text } => (0, text.into()),
        Cond::NameStartsWith { text } => (1, text.into()),
        Cond::Family { field, equals } => (
            FAMILY_FIELDS
                .iter()
                .position(|key| key == field)
                .map_or(-1, |index| index as i32 + 2),
            equals.into(),
        ),
        Cond::WornWithinDays { days } => (7, days.to_string().into()),
        Cond::NeverWorn => (8, "".into()),
        Cond::HasLookNamed { text } => (9, text.into()),
    };
    RuleRow { kind, value }
}

pub(super) fn make_rule(rows: impl IntoIterator<Item = RuleRow>) -> Result<Option<Rule>> {
    let all = rows
        .into_iter()
        .map(|row| {
            let value = row.value.trim();
            if value.is_empty() && row.kind != 8 {
                return Err(other("Enter a value for each condition"));
            }
            Ok(match row.kind {
                0 => Cond::NameContains { text: value.into() },
                1 => Cond::NameStartsWith { text: value.into() },
                2..=6 => Cond::Family {
                    field: FAMILY_FIELDS[row.kind as usize - 2].into(),
                    equals: value.into(),
                },
                7 => Cond::WornWithinDays {
                    days: value
                        .parse()
                        .map_err(|_| other("Enter a whole number of days"))?,
                },
                8 => Cond::NeverWorn,
                9 => Cond::HasLookNamed { text: value.into() },
                _ => return Err(other("Choose a condition kind")),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok((!all.is_empty()).then_some(Rule { all }))
}
