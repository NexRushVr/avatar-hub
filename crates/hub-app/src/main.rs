#![windows_subsystem = "windows"]

mod model;
mod note_platform;
mod snapshot;
mod vr_overlay;
mod worker;

use std::error::Error;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDate;
use clap::Parser;
use hub_core::db::Db;
use hub_core::levels::{self, Level};
use hub_core::paths::{data_dir_instance_name, default_data_dir, quick_window_title};
use slint::{ComponentHandle, PhysicalSize, Timer, TimerMode};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, SetEvent, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IsIconic, SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
};

use model::{ExtraSnapshot, InitialNotes};

slint::include_modules!();

#[derive(Parser)]
#[command(version, about = "Browse your VRChat avatar wear history")]
struct Args {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, conflicts_with_all = ["stop_vr_overlay", "quick", "snapshot", "note"])]
    vr_overlay: bool,
    #[arg(long, conflicts_with_all = ["quick", "snapshot", "note"])]
    stop_vr_overlay: bool,
    #[arg(long, conflicts_with_all = ["select_folder", "select_avatar", "family", "stats", "timeline", "photos", "diff", "world_hint", "note", "to_fix", "sign_in", "settings"])]
    quick: bool,
    #[arg(long, value_name = "PNG")]
    snapshot: Option<PathBuf>,
    #[arg(long, value_name = "minimal|standard|everything", value_parser = parse_level, requires = "snapshot")]
    level: Option<Level>,
    #[arg(long, value_name = "WIDTHxHEIGHT", value_parser = parse_size, requires = "snapshot")]
    size: Option<PhysicalSize>,
    #[arg(long, value_name = "FOLDER_PATH", requires = "snapshot")]
    select_folder: Option<String>,
    #[arg(long, requires = "snapshot")]
    select_avatar: Option<String>,
    #[arg(long, requires_all = ["snapshot", "select_avatar"])]
    family: bool,
    #[arg(long, requires_all = ["snapshot", "select_avatar"])]
    favourites: bool,
    #[arg(long, value_name = "YYYY-MM-DD", requires = "snapshot", conflicts_with_all = ["select_folder", "family", "timeline"])]
    stats: Option<NaiveDate>,
    #[arg(long, value_name = "YYYY-MM-DD", requires = "snapshot", conflicts_with_all = ["select_folder", "family"])]
    timeline: Option<NaiveDate>,
    #[arg(long, value_name = "PNG", num_args = 2, requires_all = ["snapshot", "select_avatar"], conflicts_with_all = ["diff", "world_hint"])]
    photos: Vec<PathBuf>,
    #[arg(long, requires_all = ["snapshot", "select_avatar"], conflicts_with = "world_hint")]
    diff: bool,
    #[arg(long, requires = "snapshot")]
    world_hint: bool,
    #[arg(long)]
    note: bool,
    #[arg(long, requires = "snapshot", conflicts_with = "note")]
    to_fix: bool,
    #[arg(long, requires = "snapshot", conflicts_with_all = ["note", "to_fix"])]
    sign_in: bool,
    /// Open Settings in the snapshot.
    #[arg(long, requires = "snapshot")]
    settings: bool,
    /// Open the name editor for the selected user folder in the snapshot.
    #[arg(long, requires_all = ["snapshot", "select_folder"], conflicts_with = "save_look")]
    rename_folder: bool,
    /// Open the save-look editor for the selected avatar in the snapshot.
    #[arg(long, requires_all = ["snapshot", "select_avatar"])]
    save_look: bool,
    /// Pixel density of the snapshot (2 renders the same layout with twice the pixels).
    #[arg(long, value_name = "FACTOR", requires = "snapshot", value_parser = parse_scale)]
    scale: Option<f32>,
    /// Draw Looks as they appear while VRChat is running (for demo screenshots).
    #[arg(long, requires = "snapshot")]
    demo_live: bool,
    /// Snapshot the avatar lists pane: unplaced|ignored|cleanup[:most|:least].
    #[arg(long, value_name = "LIST", requires = "snapshot", conflicts_with_all = ["family", "stats", "timeline"])]
    list: Option<String>,
}

fn parse_level(raw: &str) -> Result<Level, String> {
    Level::parse(raw).ok_or_else(|| "expected minimal, standard or everything".into())
}

fn parse_size(raw: &str) -> Result<PhysicalSize, String> {
    let invalid = || "expected WIDTHxHEIGHT with each dimension between 1 and 8192".to_owned();
    let (width, height) = raw.split_once('x').ok_or_else(invalid)?;
    let dimension = |value: &str| {
        value
            .parse::<u32>()
            .ok()
            .filter(|value| (1..=8192).contains(value))
            .ok_or_else(invalid)
    };
    Ok(PhysicalSize::new(dimension(width)?, dimension(height)?))
}

fn parse_scale(raw: &str) -> Result<f32, String> {
    raw.parse::<f32>()
        .ok()
        .filter(|value| (1.0..=4.0).contains(value))
        .ok_or_else(|| "expected a number from 1 to 4".into())
}

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("Error: {error:?}");
            1
        }
    };
    // `run` has dropped the window, timers and locks. Leaving through ExitProcess would stop the
    // background threads mid-allocation and then run the graphics DLLs' exit code, which can
    // spin forever on the heap those threads left locked. End the process directly instead.
    let _ = io::Write::flush(&mut io::stdout());
    unsafe { TerminateProcess(GetCurrentProcess(), code) };
    std::process::exit(code as i32)
}

fn run() -> Result<(), Box<dyn Error>> {
    let args = Args::parse();
    if args.demo_live {
        model::force_looks_live_for_snapshot();
    }
    if args.stop_vr_overlay {
        vr_overlay::stop()?;
        return Ok(());
    }
    let data_dir = std::path::absolute(args.data_dir.unwrap_or_else(default_data_dir))?;
    if args.vr_overlay {
        return vr_overlay::run(&data_dir);
    }
    if args.quick {
        return run_quick(data_dir, args.snapshot, args.size);
    }
    if args.note
        && args.snapshot.is_none()
        && Db::open_read_only(&data_dir.join("hub.db"))
            .and_then(|db| levels::level(&db))
            .ok()
            == Some(Level::Minimal)
    {
        return Ok(());
    }
    let title = data_dir_instance_name(&data_dir, "avatar-hub");
    let note_request = args
        .snapshot
        .is_none()
        .then(|| create_note_event(&data_dir))
        .transpose()?;
    let _instance = if args.snapshot.is_some() {
        None
    } else {
        let Some(instance) = single_instance(&data_dir)? else {
            if let Some(event) = note_request.filter(|_| args.note) {
                signal_note_request(&event, &title)?;
            }
            return Ok(());
        };
        Some(instance)
    };
    let offscreen = args
        .snapshot
        .as_ref()
        .map(|_| snapshot::install())
        .transpose()?;
    let size = args.size.unwrap_or_else(|| PhysicalSize::new(1400, 820));
    let scale = args.scale.unwrap_or(1.0);
    if let Some(window) = &offscreen {
        window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
    }
    // --size stays the logical layout; the PNG gets `scale` times the pixels.
    let size = PhysicalSize::new(
        (size.width as f32 * scale).round() as u32,
        (size.height as f32 * scale).round() as u32,
    );
    let app = AppWindow::new()?;
    app.set_window_title(title.into());
    if args.family {
        app.set_catalog_pane(CatalogPane::Family);
    }
    let initial_notes = if args.to_fix {
        InitialNotes::List
    } else if args.note && args.snapshot.is_some() {
        if args.select_avatar.is_some() {
            InitialNotes::Selection
        } else {
            InitialNotes::Current
        }
    } else {
        InitialNotes::None
    };
    let stats_date = args.stats.or(args.timeline);
    let _status_timer = model::connect(
        &app,
        data_dir.clone(),
        stats_date
            .map(|_| "Stats")
            .or(args.select_folder.as_deref()),
        args.select_avatar.as_deref(),
        args.snapshot.is_some(),
        initial_notes,
        args.level,
    )?;
    if args.demo_live {
        // The status worker may not finish before the snapshot; set the live state directly.
        app.set_looks_dimmed(false);
        app.set_looks_overlay("".into());
    }
    if let Some(date) = stats_date {
        model::show_stats_snapshot(&app, &data_dir, date, args.timeline.is_some())?;
    }
    let extra = if !args.photos.is_empty() {
        Some(ExtraSnapshot::Photos(&args.photos))
    } else if args.diff {
        Some(ExtraSnapshot::Diff)
    } else if args.world_hint {
        Some(ExtraSnapshot::WorldHint)
    } else {
        None
    };
    if let Some(extra) = extra {
        model::show_extra_snapshot(&app, &data_dir, extra)?;
    }
    if let Some(list) = &args.list {
        model::show_list_snapshot(&app, &data_dir, list)?;
    }
    if args.sign_in {
        app.global::<Account>().set_open(true);
    }
    if args.favourites {
        model::show_favourites_snapshot(&app, &data_dir)?;
    }
    if args.rename_folder {
        let folder = app.get_selected_folder();
        if folder.is_empty() {
            return Err("select a user folder with --select-folder".into());
        }
        app.invoke_folder_context(folder);
        app.invoke_folder_action(FolderAction::Rename, "".into());
    }
    if args.save_look {
        if app.get_selected_avatar().is_empty() {
            return Err("select an available avatar with --select-avatar".into());
        }
        app.invoke_open_look_save(false);
    }

    if let (Some(out), Some(window)) = (args.snapshot, offscreen) {
        if args.settings {
            window.set_size(size);
            app.invoke_show_settings();
        }
        snapshot::write_png(&window, size, &out)?;
    } else {
        if args.note {
            let weak = app.as_weak();
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(app) = weak.upgrade() {
                    app.global::<Notes>().invoke_mark_current();
                }
            });
        }
        let _note_timer =
            listen_for_note_requests(&app, note_request.expect("real window has a note event"));
        app.run()?;
    }
    Ok(())
}

fn run_quick(
    data_dir: PathBuf,
    output: Option<PathBuf>,
    size: Option<PhysicalSize>,
) -> Result<(), Box<dyn Error>> {
    let title = quick_window_title(&data_dir);
    if let Some(output) = output {
        let offscreen = snapshot::install()?;
        let window = QuickWindow::new()?;
        model::quick_ui::connect(&window, data_dir, true)?;
        return snapshot::write_png(
            &offscreen,
            size.unwrap_or(PhysicalSize::new(560, 420)),
            &output,
        );
    }

    let Some(_instance) = named_instance(&format!("{}-quick", instance_name(&data_dir)))? else {
        focus_window(&title);
        return Ok(());
    };
    let window = QuickWindow::new()?;
    window.set_window_title(title.into());
    let worker = model::quick_ui::connect(&window, data_dir, false)?;
    let shown = model::quick_ui::run_window(&window);
    if window.get_busy() {
        // The user can dismiss the window mid-switch. Keep the worker and lock alive until
        // the switch finishes rather than interrupting confirmation or look application.
        let (done, wait) = std::sync::mpsc::channel();
        worker
            .expect("live quick window has a worker")
            .run(Box::new(|_, _| Ok(())), move |_| {
                let _ = done.send(());
            });
        let _ = wait.recv();
    }
    shown?;
    Ok(())
}

fn create_note_event(data: &Path) -> io::Result<OwnedHandle> {
    let name: Vec<u16> = data_dir_instance_name(data, r"Local\avatar-hub-app-note")
        .encode_utf16()
        .chain([0])
        .collect();
    // Auto-reset lets each request be consumed once by the existing window.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(event))
    }
}

fn signal_note_request(event: &OwnedHandle, title: &str) -> io::Result<()> {
    unsafe {
        if SetEvent(event.as_raw_handle()) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    focus_window(title);
    Ok(())
}

fn focus_window(title: &str) {
    let window = note_platform::app_window(title);
    unsafe {
        if !window.is_null() {
            if IsIconic(window) != 0 {
                ShowWindowAsync(window, SW_RESTORE);
            }
            SetForegroundWindow(window);
        }
    }
}

fn listen_for_note_requests(app: &AppWindow, event: OwnedHandle) -> Timer {
    let timer = Timer::default();
    let weak = app.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        let signaled = unsafe { WaitForSingleObject(event.as_raw_handle(), 0) } == WAIT_OBJECT_0;
        if let Some(app) = weak.upgrade().filter(|_| signaled) {
            app.global::<Notes>().invoke_mark_current();
        }
    });
    timer
}

fn instance_name(data: &Path) -> String {
    data_dir_instance_name(data, r"Local\avatar-hub-app")
}

fn single_instance(data: &Path) -> io::Result<Option<OwnedHandle>> {
    named_instance(&instance_name(data))
}

fn named_instance(name: &str) -> io::Result<Option<OwnedHandle>> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // The NUL-terminated name lives through the call. Keep the handle for the window's lifetime.
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        let error = GetLastError();
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        Ok((error != ERROR_ALREADY_EXISTS).then_some(handle))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use tempfile::tempdir_in;

    use crate::worker::Worker;

    #[test]
    fn instance_name_differs_per_data_dir() {
        let default = super::default_data_dir();
        let first = default.with_file_name("avatar-hub-instance-test-a");
        let second = default.with_file_name("avatar-hub-instance-test-b");
        let name = super::instance_name(&first);
        assert_eq!(super::instance_name(&default), r"Local\avatar-hub-app");
        assert!(name.starts_with(r"Local\avatar-hub-app-"));
        assert_eq!(name, super::instance_name(&first.join(".")));
        assert_ne!(name, super::instance_name(&second));
        let _first_lock = super::single_instance(&first).unwrap().unwrap();
        assert!(super::single_instance(&first).unwrap().is_none());
        let quick = format!("{name}-quick");
        let _quick_lock = super::named_instance(&quick).unwrap().unwrap();
        assert!(super::named_instance(&quick).unwrap().is_none());
        assert!(super::single_instance(&second).unwrap().is_some());
    }

    #[test]
    fn worker_runs_off_thread() {
        let dir = tempdir_in(std::env::temp_dir()).unwrap();
        let worker = Worker::spawn(dir.path().join("hub.db"), dir.path().to_owned());
        let expected_dir = dir.path().to_owned();
        let caller = thread::current().id();
        let (send, receive) = mpsc::channel();
        worker.run(
            Box::new(move |db, data_dir| {
                assert_ne!(thread::current().id(), caller);
                assert_eq!(data_dir, expected_dir);
                db.schema_version()
            }),
            move |result| send.send(result).unwrap(),
        );
        assert_eq!(
            receive
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap(),
            4
        );
        drop(worker);
    }
}
