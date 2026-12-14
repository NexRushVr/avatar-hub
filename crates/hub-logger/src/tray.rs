use std::cell::OnceCell;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::mpsc::{self, Sender};
use std::thread;

use chrono::{DateTime, Local, NaiveDate};
pub use hub_core::paths::vrchat_running;
use hub_core::paths::{data_dir_instance_name, quick_window_title};
use hub_core::{Error, Result};
use tracing::{error, info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, FindWindowW, IsIconic, SetForegroundWindow, ShowWindowAsync, MSG,
    SW_RESTORE, SW_SHOWNORMAL, WM_HOTKEY,
};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::platform::windows::EventLoopBuilderExtWindows;
use winit::window::WindowId;

use crate::hotkey::{self, Registration};
use crate::runner::{self, Message};

#[derive(Clone, PartialEq, Eq)]
pub enum Mode {
    Waiting,
    Logging,
    Error(String),
}

impl Mode {
    fn label(&self) -> &str {
        match self {
            Self::Waiting => "Turn on OSC in VRChat and wear an avatar",
            Self::Logging => "Logging VRChat",
            Self::Error(error) => error,
        }
    }

    fn icon(&self) -> Result<Icon> {
        let color = match self {
            Self::Waiting => [142, 148, 156, 255],
            Self::Logging => [54, 184, 95, 255],
            Self::Error(_) => [224, 67, 67, 255],
        };
        Icon::from_rgba(status_icon(color), ICON_SIZE as u32, ICON_SIZE as u32).map_err(other)
    }
}

const ICON_SIZE: i32 = 32;
/// The app's gem icon at 32x32, raw RGBA (written by assets/icon/make_icon.py).
const GEM: &[u8; 4096] = include_bytes!("../../../assets/icon/avatar-hub-32.rgba");

/// The gem with a status light in the bottom-right corner, ringed in dark so it reads on any taskbar.
fn status_icon(color: [u8; 4]) -> Vec<u8> {
    const RING: i32 = 14; // outer radius 7 px, in half-pixel units
    const DOT: i32 = 11;
    const CENTRE: i32 = 2 * 25;
    let mut pixels = GEM.to_vec();
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let dx = 2 * x + 1 - CENTRE;
            let dy = 2 * y + 1 - CENTRE;
            let distance = dx * dx + dy * dy;
            let pixel = if distance <= DOT * DOT {
                color
            } else if distance <= RING * RING {
                [27, 26, 36, 255]
            } else {
                continue;
            };
            let at = ((y * ICON_SIZE + x) * 4) as usize;
            pixels[at..at + 4].copy_from_slice(&pixel);
        }
    }
    pixels
}

#[derive(Clone, PartialEq, Eq)]
pub struct State {
    pub mode: Mode,
    pub last_event: Option<i64>,
}

impl State {
    fn tooltip(&self) -> String {
        let time = self.last_event.map_or_else(|| "--:--".into(), crate::hhmm);
        let label: String = self.mode.label().chars().take(55).collect();
        format!("avatar-hub logger · {label} · last event {time}")
    }
}

pub enum TrayEvent {
    Status(State),
    HotkeySetting(String),
    HotkeyPressed,
    OpenReport(PathBuf),
    Menu(MenuEvent),
    IconClick,
}

pub fn run(data: PathBuf, root: PathBuf) -> Result<()> {
    let Some(_instance) = single_instance(&data)? else {
        return crate::output(format_args!("avatar-hub logger is already running\n"));
    };
    let log = DailyLog::new(data.join("logs"))?;
    let (writer, _guard) = tracing_appender::non_blocking(log);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .try_init()
        .map_err(other)?;
    info!("Logger started");

    let hotkey_proxy = Rc::new(OnceCell::<EventLoopProxy<TrayEvent>>::new());
    let hook_proxy = hotkey_proxy.clone();
    let event_loop = EventLoop::<TrayEvent>::with_user_event()
        .with_msg_hook(move |message| {
            // Winit lends the native MSG for the duration of this callback.
            let message = unsafe { &*message.cast::<MSG>() };
            if message.message != WM_HOTKEY || message.wParam != hotkey::ID as usize {
                return false;
            }
            if let Some(proxy) = hook_proxy.get() {
                let _ = proxy.send_event(TrayEvent::HotkeyPressed);
            }
            true
        })
        .build()
        .map_err(other)?;
    let proxy = event_loop.create_proxy();
    let _ = hotkey_proxy.set(proxy.clone());
    let menus = proxy.clone();
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menus.send_event(TrayEvent::Menu(event));
    }));
    let clicks = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
        ) {
            let _ = clicks.send_event(TrayEvent::IconClick);
        }
    }));
    let (sender, receiver) = mpsc::channel();
    let worker_sender = sender.clone();
    let worker_data = data.clone();
    let worker = thread::Builder::new()
        .name("hub-logger-poll".into())
        .spawn(move || {
            let result = runner::run(&worker_data, &root, worker_sender, receiver, |event| {
                let _ = proxy.send_event(event);
            });
            if let Err(error) = &result {
                error!(%error, "Poll worker stopped");
                let _ = proxy.send_event(TrayEvent::Status(State {
                    mode: Mode::Error(error.to_string()),
                    last_event: None,
                }));
            }
            result
        })?;

    let mut app = App {
        tray: None,
        data,
        sender,
        error: None,
    };
    let event_result = event_loop.run_app(&mut app).map_err(other);
    let _ = app.sender.send(Message::Quit);
    let worker_result = worker
        .join()
        .map_err(|_| Error::Other("Poll worker panicked".into()))?;
    event_result?;
    if let Some(error) = app.error {
        return Err(error);
    }
    worker_result?;
    info!("Logger stopped");
    Ok(())
}

struct App {
    tray: Option<Tray>,
    data: PathBuf,
    sender: Sender<Message>,
    error: Option<Error>,
}

impl ApplicationHandler<TrayEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.tray.is_none() {
            match Tray::new() {
                Ok(tray) => self.tray = Some(tray),
                Err(error) => {
                    self.error = Some(error);
                    event_loop.exit();
                }
            }
        }
    }

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, _event: WindowEvent) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TrayEvent) {
        let Some(tray) = &mut self.tray else { return };
        let result = match event {
            TrayEvent::Status(state) => tray.update(state),
            TrayEvent::HotkeySetting(value) => tray.set_hotkey(&value),
            TrayEvent::HotkeyPressed => tray.open_quick(&self.data),
            TrayEvent::OpenReport(path) => open(&path),
            TrayEvent::IconClick => tray.open_app(&self.data, false),
            TrayEvent::Menu(event) if event.id == *tray.open_app.id() => {
                tray.open_app(&self.data, false)
            }
            TrayEvent::Menu(event) if event.id == *tray.note.id() => {
                tray.open_app(&self.data, true)
            }
            TrayEvent::Menu(event) if event.id == *tray.open_data.id() => open(&self.data),
            TrayEvent::Menu(event) if event.id == *tray.report.id() => {
                self.sender.send(Message::Report).map_err(other)
            }
            TrayEvent::Menu(event) if event.id == *tray.quit.id() => {
                event_loop.exit();
                Ok(())
            }
            TrayEvent::Menu(_) => Ok(()),
        };
        if let Err(error) = result {
            warn!(%error, "Tray action failed");
            let _ = tray.update(State {
                mode: Mode::Error(error.to_string()),
                last_event: tray.state.last_event,
            });
        }
    }
}

struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    hotkey_item: MenuItem,
    hotkey: Registration,
    hotkey_warning: bool,
    quick_child: Option<Child>,
    app_exe: PathBuf,
    open_app: MenuItem,
    note: MenuItem,
    open_data: MenuItem,
    report: MenuItem,
    quit: MenuItem,
    state: State,
}

impl Tray {
    fn new() -> Result<Self> {
        let state = State {
            mode: Mode::Waiting,
            last_event: None,
        };
        let status = MenuItem::new(state.mode.label(), false, None);
        let hotkey_item = MenuItem::new("Quick switcher", false, None);
        let app_exe = std::env::current_exe()?.with_file_name("hub-app.exe");
        let open_app = MenuItem::new("Open avatar-hub", app_exe.is_file(), None);
        let note = MenuItem::new("Note on current avatar", app_exe.is_file(), None);
        let open_data = MenuItem::new("Open data folder", true, None);
        let report = MenuItem::new("Show today's report", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &status,
            &hotkey_item,
            &open_app,
            &note,
            &open_data,
            &report,
            &quit,
        ])
        .map_err(other)?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(state.tooltip())
            .with_icon(state.mode.icon()?)
            .build()
            .map_err(other)?;
        Ok(Self {
            state,
            icon,
            status,
            hotkey_item,
            hotkey: Registration::default(),
            hotkey_warning: false,
            quick_child: None,
            app_exe,
            open_app,
            note,
            open_data,
            report,
            quit,
        })
    }

    fn open_app(&self, data: &Path, note: bool) -> Result<()> {
        if !self.app_exe.is_file() {
            return Ok(());
        }
        let title = data_dir_instance_name(data, "avatar-hub");
        if focus_window(&title) && !note {
            return Ok(());
        }
        let mut command = Command::new(&self.app_exe);
        command.arg("--data-dir").arg(data);
        if note {
            command.arg("--note");
        }
        let child = command.spawn()?;
        // Let the GUI launched by our tray click activate itself.
        unsafe { AllowSetForegroundWindow(child.id()) };
        Ok(())
    }

    fn open_quick(&mut self, data: &Path) -> Result<()> {
        focus_or_launch(
            || focus_window(&quick_window_title(data)),
            || {
                // Reuse a launch that is still creating its window.
                if let Some(child) = &mut self.quick_child {
                    if child.try_wait()?.is_none() {
                        unsafe { AllowSetForegroundWindow(child.id()) };
                        return Ok(());
                    }
                }
                let child = Command::new(&self.app_exe)
                    .arg("--quick")
                    .arg("--data-dir")
                    .arg(data)
                    .spawn()?;
                unsafe { AllowSetForegroundWindow(child.id()) };
                self.quick_child = Some(child);
                Ok(())
            },
        )
    }

    fn set_hotkey(&mut self, value: &str) -> Result<()> {
        if let Some(warning) = self.hotkey.apply(value) {
            self.hotkey_warning = warning.is_some();
            if let Some(warning) = warning {
                warn!(%warning);
                self.hotkey_item.set_text(warning);
            } else {
                self.hotkey_item
                    .set_text(format!("Quick switcher · {value}"));
            }
            self.update_tooltip(&self.state)?;
        }
        Ok(())
    }

    fn update_tooltip(&self, state: &State) -> Result<()> {
        let mut tooltip = state.tooltip();
        if self.hotkey_warning {
            tooltip.push_str(" · Hotkey unavailable");
        }
        self.icon.set_tooltip(Some(tooltip)).map_err(other)
    }

    fn update(&mut self, state: State) -> Result<()> {
        if state.mode != self.state.mode {
            self.icon
                .set_icon(Some(state.mode.icon()?))
                .map_err(other)?;
            self.status.set_text(state.mode.label());
        }
        self.update_tooltip(&state)?;
        self.state = state;
        Ok(())
    }
}

fn focus_or_launch(
    focus: impl FnOnce() -> bool,
    launch: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if focus() {
        Ok(())
    } else {
        launch()
    }
}

fn focus_window(title: &str) -> bool {
    let title = wide(OsStr::new(title));
    // A tray click or the hotkey gives the logger the foreground grant.
    unsafe {
        let window = FindWindowW(std::ptr::null(), title.as_ptr());
        if window.is_null() {
            return false;
        }
        if IsIconic(window) != 0 {
            ShowWindowAsync(window, SW_RESTORE);
        }
        SetForegroundWindow(window);
        true
    }
}

fn other(error: impl std::fmt::Display) -> Error {
    Error::Other(error.to_string())
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// One logger per data folder: the default folder uses `Local\avatar-hub-logger`; any other
/// `--data-dir` (tests, dry runs) gets its own name, so it never blocks or is blocked by the real one.
fn instance_name(data: &std::path::Path) -> String {
    data_dir_instance_name(data, r"Local\avatar-hub-logger")
}

fn single_instance(data: &std::path::Path) -> io::Result<Option<OwnedHandle>> {
    let name = wide(OsStr::new(&instance_name(data)));
    // The handle keeps the named object alive. No thread needs to own or wait on it.
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        let last_error = GetLastError();
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(last_error as i32));
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        Ok((last_error != ERROR_ALREADY_EXISTS).then_some(handle))
    }
}

fn open(path: &Path) -> Result<()> {
    let absolute = std::path::absolute(path)?;
    let path = wide(absolute.as_os_str());
    let verb = wide(OsStr::new("open"));
    // Both strings remain NUL-terminated and alive for the call. No command line is built.
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result > 32 {
        Ok(())
    } else {
        Err(Error::Other(format!(
            "Windows could not open the path (ShellExecuteW {result})"
        )))
    }
}

struct DailyLog {
    dir: PathBuf,
    day: NaiveDate,
    file: Option<File>,
}

impl DailyLog {
    fn new(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let today = Local::now().date_naive();
        let day = match fs::metadata(dir.join("logger.log")) {
            Ok(meta) => DateTime::<Local>::from(meta.modified()?).date_naive(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => today,
            Err(error) => return Err(error),
        };
        let mut log = Self {
            dir,
            day,
            file: None,
        };
        log.refresh(today)?;
        Ok(log)
    }

    fn refresh(&mut self, today: NaiveDate) -> io::Result<&mut File> {
        let active = self.dir.join("logger.log");
        if today != self.day {
            self.file = None;
            let stem = format!("logger.log.{}", self.day);
            let mut target = self.dir.join(&stem);
            for sequence in 1.. {
                if !target.try_exists()? {
                    break;
                }
                target = self.dir.join(format!("{stem}.{sequence}"));
            }
            fs::rename(&active, target)?;
            self.day = today;
        }
        if self.file.is_none() {
            self.file = Some(OpenOptions::new().create(true).append(true).open(active)?);
            self.prune()?;
        }
        self.file
            .as_mut()
            .ok_or_else(|| io::Error::other("logger.log is closed"))
    }

    fn prune(&self) -> io::Result<()> {
        let mut rotated = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_file()
                && name
                    .to_str()
                    .and_then(|name| name.strip_prefix("logger.log."))
                    .and_then(|suffix| suffix.split('.').next())
                    .is_some_and(|date| crate::parse_day(date).is_ok())
            {
                rotated.push(entry.path());
            }
        }
        rotated.sort_unstable();
        let excess = rotated.len().saturating_sub(13);
        for path in rotated.into_iter().take(excess) {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

impl Write for DailyLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.refresh(Local::now().date_naive())?.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), Write::flush)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::{focus_or_launch, status_icon, GEM};

    #[test]
    fn tray_icon_is_the_gem_with_a_status_light() {
        let green = [54, 184, 95, 255];
        let pixels = status_icon(green);
        let at = |x: usize, y: usize| &pixels[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
        assert_eq!(at(24, 24), green);
        assert_eq!(at(16, 16), &GEM[(16 * 32 + 16) * 4..(16 * 32 + 16) * 4 + 4]);
        assert_eq!(at(0, 0), &GEM[..4]);
    }

    #[test]
    fn second_press_focuses() {
        let open = Cell::new(false);
        let launched = Cell::new(0);
        let focused = Cell::new(0);
        for _ in 0..2 {
            focus_or_launch(
                || {
                    if open.get() {
                        focused.set(focused.get() + 1);
                    }
                    open.get()
                },
                || {
                    launched.set(launched.get() + 1);
                    open.set(true);
                    Ok(())
                },
            )
            .unwrap();
        }
        assert_eq!(launched.get(), 1);
        assert_eq!(focused.get(), 1);
    }
}
