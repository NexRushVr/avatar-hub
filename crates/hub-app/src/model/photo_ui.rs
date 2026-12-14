use std::path::{Path, PathBuf};
use std::sync::Arc;

use hub_core::db::Db;
use hub_core::levels::Level;
use hub_core::photos::{self, Photo};
use hub_core::{Error, Result};
use slint::ComponentHandle;

use crate::{AppWindow, PhotoCard, ToastKind};

use super::extras_ui::{show_error, ExtraSettings};
use super::folder_ui::model;
use super::{local_time, ui_level, Catalog};

const PAGE_SIZE: usize = 2;
const CLOUD_ONLY: &str = "Photo is only in OneDrive (not on this PC)";

fn photo_cards(photos: &[Photo], dir: &Path, page: usize) -> Vec<PhotoCard> {
    photos
        .iter()
        .enumerate()
        .skip(page * PAGE_SIZE)
        .take(PAGE_SIZE)
        .map(|(index, photo)| {
            let mut card = PhotoCard {
                index: index as i32,
                caption: local_time(photo.taken_ms)
                    .map(|time| time.format("%b %-d · %H:%M:%S").to_string())
                    .unwrap_or_default()
                    .into(),
                ..PhotoCard::default()
            };
            if !photo.local {
                card.cloud_only = true;
                card.notice = CLOUD_ONLY.into();
                return card;
            }
            match photos::make_thumbnail(photo, dir) {
                Ok(path) => card.thumb = path.to_string_lossy().as_ref().into(),
                Err(Error::CloudOnly) => {
                    card.cloud_only = true;
                    card.notice = CLOUD_ONLY.into();
                }
                Err(_) => card.notice = "Thumbnail unavailable".into(),
            }
            card
        })
        .collect()
}

pub(super) fn show_photos_snapshot(
    db: &Db,
    app: &AppWindow,
    dir: &Path,
    files: &[PathBuf],
) -> Result<()> {
    let paths = files
        .iter()
        .map(std::path::absolute)
        .collect::<std::io::Result<Vec<_>>>()?;
    let root = paths
        .first()
        .and_then(|path| path.parent())
        .filter(|root| paths.iter().all(|path| path.parent() == Some(*root)))
        .ok_or_else(|| Error::Other("Snapshot photos must share a folder".into()))?;
    let mut found = photos::photos_for(db, root, &app.get_selected_avatar())?;
    found.retain(|photo| paths.contains(&photo.path));
    if found.len() != paths.len() {
        return Err(Error::Other(
            "The snapshot photos did not match the selected avatar".into(),
        ));
    }
    let cards = photo_cards(&found, dir, 0);
    if cards.iter().any(|card| card.thumb.is_empty()) {
        return Err(Error::Other(
            "The snapshot photos could not be opened locally".into(),
        ));
    }
    app.set_photo_count(found.len() as i32);
    app.set_photos_open(true);
    app.set_photo_cards(model(cards));
    Ok(())
}

impl Catalog {
    pub(super) fn bind_photos(self: &Arc<Self>, app: &AppWindow) {
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_toggle_photos(move || {
            let Some(app) = weak.upgrade() else { return };
            if ui_level(&app) < Level::Everything {
                return;
            }
            let open = !app.get_photos_open();
            app.set_photos_open(open);
            if open {
                app.set_photo_page(0);
                data.refresh_photo_list(&app, app.get_selected_avatar().to_string());
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_move_photo_page(move |next| {
            let Some(app) = weak.upgrade() else { return };
            if ui_level(&app) < Level::Everything {
                return;
            }
            let page = app.get_photo_page() + if next { 1 } else { -1 };
            if page >= 0 && page < app.get_photo_pages() {
                data.load_photo_page(&app, page as usize);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_use_photo(move |index| {
            let Some(app) = weak.upgrade() else { return };
            let selected = app.get_avatar_info().card.id.to_string();
            let photos = data.photos.lock().unwrap().clone();
            let index = index as usize;
            if ui_level(&app) < Level::Everything
                || selected.is_empty()
                || app.get_photos_busy()
                || !app.get_photos_open()
                || !photos.get(index).is_some_and(|photo| photo.local)
            {
                return;
            }
            app.set_photos_busy(true);
            let id = selected.clone();
            data.run(
                &app,
                Box::new(move |db, dir| {
                    let thumb = photos::make_thumbnail(&photos[index], dir)?;
                    photos::set_avatar_picture(db, &id, &thumb)?;
                    Ok(thumb)
                }),
                move |data, app, result| {
                    let current = app.get_selected_avatar() == selected.as_str();
                    if current {
                        app.set_photos_busy(false);
                    }
                    match result {
                        Ok(path) => {
                            if current {
                                let mut info = app.get_avatar_info();
                                info.card.thumbnail_path = path.to_string_lossy().as_ref().into();
                                app.set_avatar_info(info);
                            }
                            for (card, _) in data.cards.lock().unwrap().iter_mut() {
                                if card.id == selected {
                                    card.thumb_path = Some(path.clone());
                                }
                            }
                            data.update_grid(&app);
                            if ui_level(&app) == Level::Everything {
                                app.invoke_show_toast(
                                    "Avatar picture updated".into(),
                                    ToastKind::Ok,
                                );
                            }
                        }
                        Err(Error::CloudOnly) if ui_level(&app) == Level::Everything => {
                            app.invoke_show_toast(CLOUD_ONLY.into(), ToastKind::Info);
                            if current {
                                data.refresh_photo_list(&app, selected);
                            }
                        }
                        Err(error) if ui_level(&app) == Level::Everything => {
                            show_error(&app, &error)
                        }
                        Err(error) => super::report_error(&error),
                    }
                },
            );
        });
    }

    pub(super) fn reset_photos(&self, app: &AppWindow) {
        *self.photos.lock().unwrap() = Arc::default();
        app.set_photos_open(false);
        app.set_photos_busy(false);
        app.set_photo_page(0);
        app.set_photo_pages(0);
        app.set_photo_count(0);
        app.set_photo_error("".into());
        app.set_photo_cards(model([]));
    }

    pub(super) fn refresh_photo_list(self: &Arc<Self>, app: &AppWindow, id: String) {
        if ui_level(app) < Level::Everything || id.is_empty() {
            return;
        }
        if app.get_photos_open() {
            app.set_photos_busy(true);
        }
        app.set_photo_error("".into());
        let requested = id.clone();
        self.run(
            app,
            Box::new(move |db, _| {
                photos::photos_for(db, &ExtraSettings::photo_root(db)?, &requested)
            }),
            move |data, app, result| {
                if ui_level(&app) < Level::Everything || app.get_selected_avatar() != id.as_str() {
                    return;
                }
                app.set_photos_busy(false);
                match result {
                    Ok(photos) => {
                        let pages = photos.len().div_ceil(PAGE_SIZE);
                        app.set_photo_count(photos.len() as i32);
                        app.set_photo_pages(pages as i32);
                        *data.photos.lock().unwrap() = Arc::new(photos);
                        if app.get_photos_open() {
                            data.load_photo_page(
                                &app,
                                (app.get_photo_page() as usize).min(pages.saturating_sub(1)),
                            );
                        }
                    }
                    Err(error) => {
                        app.set_photo_cards(model([]));
                        app.set_photo_error(format!("Could not list photos: {error}").into());
                    }
                }
            },
        );
    }

    fn load_photo_page(self: &Arc<Self>, app: &AppWindow, page: usize) {
        let photos = self.photos.lock().unwrap().clone();
        app.set_photo_page(page as i32);
        app.set_photo_cards(model([]));
        if photos.is_empty() {
            return;
        }
        app.set_photos_busy(true);
        let source = photos.clone();
        self.run(
            app,
            Box::new(move |_, dir| Ok(photo_cards(&source, dir, page))),
            move |data, app, result| {
                if app.get_photo_page() != page as i32
                    || !Arc::ptr_eq(&photos, &data.photos.lock().unwrap())
                {
                    return;
                }
                app.set_photos_busy(false);
                if app.get_photos_open() {
                    match result {
                        Ok(cards) => app.set_photo_cards(model(cards)),
                        Err(error) => show_error(&app, &error),
                    }
                }
            },
        );
    }
}
