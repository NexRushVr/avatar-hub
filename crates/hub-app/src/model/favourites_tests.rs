use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use hub_core::db::Db;
use hub_core::favourites::{set_slot, slot, FavTarget};
use hub_core::folders::{add_item, create_folder, ItemRef};
use hub_core::levels::Level;
use hub_core::looks::save_look_from_values;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{self, EventLoopProxy, Platform, WindowAdapter};
use slint::{EventLoopError, Model, PlatformError};

use super::favourites_ui::{save_selection, Editor};
use super::{apply_level, show_avatar, AvatarSelection};
use crate::{snapshot, AppWindow};

const AVATAR: &str = "avtr_worn";

fn fixture() -> (Db, i64) {
    let db = Db::open_in_memory().unwrap();
    let look = seed(&db);
    (db, look)
}

fn seed(db: &Db) -> i64 {
    db.conn
        .execute_batch(
            "INSERT INTO avatar (id, name, owned) VALUES
             ('avtr_worn', 'Worn', 1), ('avtr_z', 'Zulu', 1),
             ('avtr_a', 'Alpha', 1), ('avtr_unowned', 'Unowned', 0)",
        )
        .unwrap();
    save_look_from_values(db, AVATAR, "Everyday", &[("Glasses".into(), 1.0)], 0).unwrap()
}

fn select(db: &Db, app: &AppWindow) {
    show_avatar(
        app,
        AVATAR,
        AvatarSelection::read(db, Path::new(env!("CARGO_MANIFEST_DIR")), AVATAR).unwrap(),
    );
}

#[test]
fn favourites_line_counts_slots() {
    let _window = snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let (db, look) = fixture();
    select(&db, &app);
    assert_eq!(app.get_favourites_line(), "Favourites: none");

    for (number, target) in [
        (1, FavTarget::Look(look)),
        (3, FavTarget::Avatar("avtr_a".into())),
        (8, FavTarget::Avatar("avtr_z".into())),
    ] {
        set_slot(&db, AVATAR, number, Some(&target)).unwrap();
    }
    select(&db, &app);
    assert_eq!(app.get_favourites_line(), "Favourites: 3 of 8 set");
}

#[test]
fn editor_save_writes_slot() {
    let _window = snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let (db, look) = fixture();
    select(&db, &app);
    Editor::read(&db, AVATAR).unwrap().show(&app);
    assert_eq!(app.get_favourite_selections().row_count(), 8);
    assert_eq!(
        app.get_favourite_labels().iter().collect::<Vec<_>>(),
        ["Empty", "Look: Everyday", "Avatar: Alpha", "Avatar: Zulu"]
    );
    let choice = app.get_favourite_choices().row_data(1).unwrap();
    save_selection(&db, AVATAR, 2, choice).unwrap().show(&app);
    assert_eq!(slot(&db, AVATAR, 2).unwrap(), Some(FavTarget::Look(look)));
    assert_eq!(app.get_favourite_selections().row_data(1), Some(1));
    assert_eq!(app.get_favourites_line(), "Favourites: 1 of 8 set");
}

#[test]
fn favourites_hidden_at_minimal() {
    let _window = snapshot::install().unwrap();
    let app = AppWindow::new().unwrap();
    let (db, _) = fixture();
    apply_level(&app, Level::Standard);
    select(&db, &app);
    Editor::read(&db, AVATAR).unwrap().show(&app);
    assert!(app.get_favourites_open());
    assert!(!app.get_favourites_line().is_empty());

    apply_level(&app, Level::Minimal);
    assert!(app.get_favourites_line().is_empty());
    assert!(!app.get_favourites_open());
}

type Event = Box<dyn FnOnce() + Send>;
type EventQueue = (mpsc::Sender<Event>, mpsc::Receiver<Event>);

struct RefreshPlatform {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    proxy: Option<RefreshProxy>,
}

#[derive(Clone)]
struct RefreshProxy(mpsc::Sender<Event>);

impl EventLoopProxy for RefreshProxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: Event) -> Result<(), EventLoopError> {
        self.0
            .send(event)
            .map_err(|_| EventLoopError::EventLoopTerminated)
    }
}

impl Platform for RefreshPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        self.proxy.clone().map(|proxy| Box::new(proxy) as _)
    }
}

pub(super) struct RefreshEvents<'a> {
    clock: Rc<Cell<Duration>>,
    events: &'a mpsc::Receiver<Event>,
}

impl RefreshEvents<'_> {
    fn tick(&self) {
        self.clock.set(self.clock.get() + Duration::from_secs(5));
        platform::update_timers_and_animations();
    }

    pub(super) fn wait_for(&self, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready() {
            let event = self
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("app update timed out");
            event();
            platform::update_timers_and_animations();
        }
    }
}

pub(super) fn with_refresh_app(test: impl FnOnce(&AppWindow, &Db, i64, &RefreshEvents<'_>)) {
    with_test_app(false, test);
}

pub(super) fn with_snapshot_app(test: impl FnOnce(&AppWindow, &Db, i64, &RefreshEvents<'_>)) {
    with_test_app(true, test);
}

fn with_test_app(snapshot: bool, test: impl FnOnce(&AppWindow, &Db, i64, &RefreshEvents<'_>)) {
    // Slint installs a process-wide event proxy once. Serialize the tests that pump it.
    static EVENTS: Mutex<Option<EventQueue>> = Mutex::new(None);
    let mut queue = EVENTS.lock().unwrap_or_else(|error| error.into_inner());
    let install_proxy = queue.is_none();
    let (sender, events) = queue.get_or_insert_with(mpsc::channel);
    let clock = Rc::new(Cell::default());
    platform::set_platform(Box::new(RefreshPlatform {
        clock: clock.clone(),
        window: MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer),
        proxy: install_proxy.then(|| RefreshProxy(sender.clone())),
    }))
    .unwrap();

    let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let path = dir.path().join("hub.db");
    let db = Db::open(&path).unwrap();
    seed(&db);
    let folder = create_folder(&db, None, "Filming").unwrap();
    add_item(&db, folder, &ItemRef::Avatar(AVATAR.into())).unwrap();
    let app = AppWindow::new().unwrap();
    let _timer = super::connect(
        &app,
        dir.path().to_owned(),
        Some("Filming"),
        Some(AVATAR),
        snapshot,
        super::InitialNotes::None,
        Some(Level::Standard),
    )
    .unwrap();
    assert_eq!(app.get_favourites_line(), "Favourites: none");
    let writer = Db::open(&path).unwrap();
    test(&app, &writer, folder, &RefreshEvents { clock, events });
}

#[test]
fn log_copy_setting_tracks_external_changes_in_both_windows() {
    use slint::ComponentHandle;
    with_refresh_app(|app, db, _, events| {
        for vr in [false, true] {
            app.global::<crate::VrMode>().set_on(vr);
            hub_core::archive::set_enabled(db, true).unwrap();
            app.invoke_refresh_settings();
            assert!(app.get_keep_logs());
            hub_core::archive::set_enabled(db, false).unwrap();
            events.tick();
            assert!(!app.get_keep_logs());
        }
    });
}

#[test]
fn external_write_refreshes_detail() {
    with_refresh_app(|app, writer, folder, events| {
        let look = save_look_from_values(
            writer,
            AVATAR,
            "External look",
            &[("Glasses".into(), 1.0)],
            1,
        )
        .unwrap();
        set_slot(writer, AVATAR, 1, Some(&FavTarget::Look(look))).unwrap();
        events.tick();
        events.wait_for(|| app.get_favourites_count() == 1);
        assert_eq!(app.get_favourites_line(), "Favourites: 1 of 8 set");
        assert!(app
            .get_look_catalog()
            .iter()
            .any(|tile| tile.name == "External look"));
        assert_eq!(app.get_selected_folder(), folder.to_string());
        assert_eq!(app.get_selected_avatar(), AVATAR);
    });
}

#[test]
fn external_write_waits_for_open_editor() {
    with_refresh_app(|app, writer, _, events| {
        app.invoke_open_favourites();
        events.wait_for(|| app.get_favourites_open());
        set_slot(writer, AVATAR, 1, Some(&FavTarget::Avatar("avtr_a".into()))).unwrap();
        events.tick();
        assert!(!app.get_folder_busy());
        assert_eq!(app.get_favourites_line(), "Favourites: none");

        app.set_favourites_open(false);
        events.tick();
        events.wait_for(|| app.get_favourites_count() == 1);
        assert_eq!(app.get_favourites_line(), "Favourites: 1 of 8 set");
    });
}
