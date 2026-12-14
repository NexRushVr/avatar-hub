use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use hub_core::db::Db;
use hub_core::gem::{initials, text_on};
use hub_core::looks;
use hub_core::names::normalize_name;
use hub_core::queries::{self, AvatarView};
use hub_core::Result;
use slint::winit_030::winit::dpi::PhysicalPosition;
use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::winit_030::winit::keyboard::{Key, NamedKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, PlatformError, Timer};

use super::folder_ui::{hex_colour, model};
use super::look_ui::{switch_avatar, MissingParams};
use super::{avatar_tile, quantity, rgb};
use crate::worker::Worker;
use crate::{QuickRow, QuickWindow};

pub(super) struct QuickCatalog(Vec<Entry>);

struct Entry {
    row: QuickRow,
    name: String,
    parent: String,
}

impl QuickCatalog {
    pub(super) fn read(db: &Db, dir: &Path) -> Result<Self> {
        let recent = queries::avatars(db, AvatarView::Recent, dir)?;
        let recent_ids: HashSet<_> = recent.iter().map(|card| card.id.as_str()).collect();
        let all = queries::avatars(db, AvatarView::All, dir)?;
        let cards = recent.iter().map(|card| (card, true)).chain(
            all.iter()
                .filter(|card| !recent_ids.contains(card.id.as_str()))
                .map(|card| (card, false)),
        );
        let mut avatars = Vec::new();
        let mut looks = Vec::new();
        for (card, recent) in cards {
            let tile = avatar_tile(card, false);
            avatars.push(Entry {
                row: QuickRow {
                    avatar_id: tile.id.clone(),
                    look_id: "".into(),
                    name: tile.name,
                    subtitle: "".into(),
                    initials: tile.initials,
                    tint: tile.tint,
                    ink: tile.ink,
                    recent,
                },
                name: card.name.to_lowercase(),
                parent: String::new(),
            });
            for look in looks::looks_for(db, &card.id)? {
                let fill = look
                    .colour
                    .as_deref()
                    .and_then(hex_colour)
                    .unwrap_or_else(|| "#554263".into());
                looks.push(Entry {
                    row: QuickRow {
                        avatar_id: tile.id.clone(),
                        look_id: look.id.to_string().into(),
                        name: look.name.as_str().into(),
                        subtitle: format!("look of {}", card.name).into(),
                        initials: initials(&look.name).into(),
                        tint: rgb(&fill),
                        ink: rgb(text_on(&fill)),
                        recent: false,
                    },
                    name: normalize_name(&look.name).to_lowercase(),
                    parent: card.name.to_lowercase(),
                });
            }
        }
        avatars.extend(looks);
        Ok(Self(avatars))
    }

    pub(super) fn search(&self, query: &str) -> Vec<QuickRow> {
        let query = normalize_name(query).to_lowercase();
        if query.is_empty() {
            return self.0.iter().map(|entry| entry.row.clone()).collect();
        }
        let mut ranked: Vec<_> = self
            .0
            .iter()
            .filter_map(|entry| {
                let name = score(&entry.name, &query).map(|score| (score, false));
                let parent = score(&entry.parent, &query).map(|score| (score, true));
                let matched = name.into_iter().chain(parent).min()?;
                Some(((!entry.row.recent, matched), &entry.row))
            })
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        ranked.into_iter().map(|(_, row)| row.clone()).collect()
    }
}

/// Lower scores win: exact, prefix, substring, then ordered subsequence with fewer gaps.
fn score(name: &str, query: &str) -> Option<(u8, usize, usize)> {
    if name == query {
        return Some((0, 0, 0));
    }
    if let Some(start) = name.find(query) {
        return Some((if start == 0 { 1 } else { 2 }, start, name.len()));
    }
    let mut name = name.chars().enumerate();
    let mut wanted = query.chars();
    let first = wanted.next()?;
    let (start, _) = name.find(|&(_, ch)| ch == first)?;
    let mut gaps = 0;
    let mut previous = start;
    for ch in wanted {
        let (index, _) = name.find(|&(_, next)| next == ch)?;
        gaps += index - previous - 1;
        previous = index;
    }
    Some((3, gaps, start))
}

pub fn connect(window: &QuickWindow, dir: PathBuf, snapshot: bool) -> Result<Option<Rc<Worker>>> {
    let path = dir.join("hub.db");
    let catalog = QuickCatalog::read(&Db::open(&path)?, &dir)?;
    window.set_rows(model(catalog.search("")));
    let weak = window.as_weak();
    window.on_search(move |query| {
        if let Some(window) = weak.upgrade() {
            window.set_rows(model(catalog.search(query.as_str())));
        }
    });
    if snapshot {
        return Ok(None);
    }

    let worker = Rc::new(Worker::spawn(path, dir));
    let switch_worker = worker.clone();
    let weak = window.as_weak();
    window.on_switch_to(move |avatar, look| {
        let Some(window) = weak.upgrade().filter(|window| !window.get_busy()) else {
            return;
        };
        let avatar = avatar.to_string();
        let look = look.parse().ok();
        let (progress, complete) = (weak.clone(), weak.clone());
        if switch_worker.try_switch(
            Box::new({
                let avatar = avatar.clone();
                move |db, dir| {
                    switch_avatar(db, dir, &avatar, look, None, move |count| {
                        let _ = progress.upgrade_in_event_loop(move |window| {
                            window.set_status(
                                format!("Setting {}…", quantity("option", count)).into(),
                            );
                        });
                    })
                }
            }),
            move |result| {
                let _ = complete.upgrade_in_event_loop(move |window| {
                    window.set_busy(false);
                    let message = match result {
                        Ok(outcome) => MissingParams::from_result(&avatar, look, &outcome)
                            .map_or_else(
                                || outcome.message().0.to_owned(),
                                |missing| missing.message(),
                            ),
                        Err(error) => error.to_string(),
                    };
                    window.set_status(message.into());
                });
            },
        ) {
            window.set_busy(true);
            window.set_status("Switching…".into());
        }
    });
    Ok(Some(worker))
}

pub fn run_window(window: &QuickWindow) -> std::result::Result<(), PlatformError> {
    let mut was_focused = false;
    let weak = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        let Some(window) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        match event {
            WindowEvent::Focused(true) => was_focused = true,
            WindowEvent::Focused(false) if was_focused => close(&window),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match event.logical_key {
                    Key::Named(NamedKey::ArrowUp) => window.invoke_move_selection(-1),
                    Key::Named(NamedKey::ArrowDown) => window.invoke_move_selection(1),
                    Key::Named(NamedKey::Escape) => close(&window),
                    _ => return EventResult::Propagate,
                }
                return EventResult::PreventDefault;
            }
            _ => (),
        }
        EventResult::Propagate
    });
    window.show()?;
    let weak = window.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(window) = weak.upgrade() {
            window.window().with_winit_window(|native| {
                if let Some(monitor) = native
                    .current_monitor()
                    .or_else(|| native.primary_monitor())
                {
                    let (origin, screen, size) =
                        (monitor.position(), monitor.size(), native.outer_size());
                    native.set_outer_position(PhysicalPosition::new(
                        origin.x + (screen.width as i32 - size.width as i32) / 2,
                        origin.y + (screen.height as i32 - size.height as i32) / 2,
                    ));
                }
                native.focus_window();
            });
        }
    });
    slint::run_event_loop()
}

fn close(window: &QuickWindow) {
    let weak = window.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(window) = weak.upgrade() {
            let _ = window.hide();
        }
    });
}
