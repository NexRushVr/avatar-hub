use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use hub_core::db::Db;
use hub_core::favourites::{self, FavTarget, SLOTS};
use hub_core::levels::Level;
use hub_core::{looks, queries, Error, Result};
use slint::{ComponentHandle, Model};

use super::extras_ui::show_error;
use super::folder_ui::model;
use super::{ui_level, Catalog};
use crate::{AppWindow, FavouriteChoice, ToastKind};

pub(super) fn count_slots(slots: &[Option<FavTarget>; SLOTS as usize]) -> i32 {
    slots.iter().flatten().count() as i32
}

pub(super) struct Editor {
    choices: Vec<(Option<FavTarget>, String)>,
    slots: [Option<FavTarget>; SLOTS as usize],
}

impl Editor {
    pub(super) fn read(db: &Db, avatar: &str) -> Result<Self> {
        let mut choices = vec![(None, "Empty".into())];
        choices.extend(looks::looks_for(db, avatar)?.into_iter().map(|look| {
            (
                Some(FavTarget::Look(look.id)),
                format!("Look: {}", look.name),
            )
        }));
        let owned: HashSet<String> = db
            .conn
            .prepare_cached("SELECT id FROM avatar WHERE owned <> 0 AND id <> ?1")?
            .query_map([avatar], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut avatars = queries::avatar_names(db)?;
        avatars.retain(|(id, _)| owned.contains(id));
        avatars.sort_by_cached_key(|(id, name)| (name.to_lowercase(), id.clone()));
        choices.extend(
            avatars
                .into_iter()
                .map(|(id, name)| (Some(FavTarget::Avatar(id)), format!("Avatar: {name}"))),
        );
        Ok(Self {
            choices,
            slots: favourites::slots(db, avatar)?,
        })
    }

    pub(super) fn show(self, app: &AppWindow) {
        if ui_level(app) < Level::Standard {
            return;
        }
        app.set_favourite_labels(model(
            self.choices.iter().map(|(_, label)| label.as_str().into()),
        ));
        app.set_favourite_choices(model(self.choices.iter().map(|(target, _)| match target {
            Some(FavTarget::Look(id)) => FavouriteChoice {
                look_id: id.to_string().into(),
                ..Default::default()
            },
            Some(FavTarget::Avatar(id)) => FavouriteChoice {
                avatar_id: id.as_str().into(),
                ..Default::default()
            },
            None => FavouriteChoice::default(),
        })));
        app.set_favourite_selections(model(self.slots.iter().map(|slot| {
            self.choices
                .iter()
                .position(|(target, _)| target == slot)
                .unwrap_or_default() as i32
        })));
        app.set_favourites_count(count_slots(&self.slots));
        app.set_favourites_open(true);
    }
}

pub(super) fn save_selection(
    db: &Db,
    avatar: &str,
    slot: i32,
    choice: FavouriteChoice,
) -> Result<Editor> {
    let slot = u8::try_from(slot).map_err(|_| Error::Other("Invalid favourite slot".into()))?;
    let target = if !choice.look_id.is_empty() {
        let id = choice
            .look_id
            .parse()
            .map_err(|_| Error::Other("Invalid favourite look".into()))?;
        Some(FavTarget::Look(id))
    } else if !choice.avatar_id.is_empty() {
        Some(FavTarget::Avatar(choice.avatar_id.to_string()))
    } else {
        None
    };
    favourites::set_slot(db, avatar, slot, target.as_ref())?;
    Editor::read(db, avatar)
}

pub fn show_favourites_snapshot(app: &AppWindow, dir: &Path) -> Result<()> {
    let id = app.get_selected_avatar();
    if ui_level(app) >= Level::Standard && !id.is_empty() {
        let db = Db::open_read_only(&dir.join("hub.db"))?;
        Editor::read(&db, &id)?.show(app);
    }
    Ok(())
}

impl Catalog {
    pub(super) fn bind_favourites(self: &Arc<Self>, app: &AppWindow) {
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_open_favourites(move || {
            if let Some(app) = weak.upgrade() {
                data.open_favourites(&app);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_save_favourite(move |slot, index| {
            if let Some(app) = weak.upgrade() {
                data.save_favourite(&app, slot, index);
            }
        });
    }

    fn open_favourites(self: &Arc<Self>, app: &AppWindow) {
        if app.get_favourites_busy() || app.get_favourites_line().is_empty() {
            return;
        }
        let id = app.get_selected_avatar();
        let requested = id.clone();
        app.set_favourites_busy(true);
        self.run(
            app,
            Box::new(move |db, _| Editor::read(db, &requested)),
            move |_, app, result| {
                app.set_favourites_busy(false);
                if app.get_selected_avatar() == id && ui_level(&app) >= Level::Standard {
                    match result {
                        Ok(editor) => editor.show(&app),
                        Err(error) => show_error(&app, &error),
                    }
                }
            },
        );
    }

    fn save_favourite(self: &Arc<Self>, app: &AppWindow, slot: i32, index: i32) {
        if !app.get_favourites_open()
            || app.get_favourites_busy()
            || ui_level(app) < Level::Standard
        {
            return;
        }
        let Some(choice) = usize::try_from(index)
            .ok()
            .and_then(|index| app.get_favourite_choices().row_data(index))
        else {
            return;
        };
        let id = app.get_selected_avatar();
        let requested = id.clone();
        let cleared = choice.look_id.is_empty() && choice.avatar_id.is_empty();
        app.set_favourites_busy(true);
        self.run(
            app,
            Box::new(move |db, _| save_selection(db, &requested, slot, choice)),
            move |_, app, result| {
                app.set_favourites_busy(false);
                match result {
                    Ok(editor) => {
                        if app.get_selected_avatar() == id {
                            app.set_favourites_count(count_slots(&editor.slots));
                            if app.get_favourites_open() {
                                editor.show(&app);
                            }
                        }
                        let action = if cleared { "cleared" } else { "saved" };
                        app.invoke_show_toast(
                            format!("Favourite {slot} {action}").into(),
                            ToastKind::Ok,
                        );
                    }
                    Err(error) => {
                        if app.get_favourites_open() && app.get_selected_avatar() == id {
                            app.set_favourite_selections(model(
                                app.get_favourite_selections().iter(),
                            ));
                        }
                        show_error(&app, &error);
                    }
                }
            },
        );
    }
}
