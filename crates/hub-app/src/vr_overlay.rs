mod gpu;
mod openvr;

use std::error::Error;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use chrono::Utc;
use hub_core::db::Db;
use hub_core::favourites::{self, Applied};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{
    self, EventLoopProxy, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{ComponentHandle, EventLoopError, LogicalPosition, PhysicalSize, SharedString};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, WAIT_ABANDONED, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenMutexW, ReleaseMutex, SetEvent, WaitForSingleObject,
    MUTEX_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};

use crate::{model, AppWindow, VrKeyboard, VrMode};
use gpu::Gpu;
use openvr::{Dashboard, Event, Runtime};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Task = Box<dyn FnOnce() + Send>;

const WIDTH: u32 = 1400;
const HEIGHT: u32 = 820;
const SCALE: f32 = 1.0;
// The headset test will confirm the laser Y direction for raw textures.
const FLIP_Y: bool = true;
const INSTANCE: &str = r"Local\avatar-hub-overlay";
const STOP_EVENT: &str = r"Local\avatar-hub-overlay-stop";
const IDLE_INTERVAL: Duration = Duration::from_millis(100);
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);

enum Message {
    Invoke(Task),
    Quit,
}

#[derive(Clone)]
struct Proxy(Sender<Message>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> std::result::Result<(), EventLoopError> {
        self.0
            .send(Message::Quit)
            .map_err(|_| EventLoopError::EventLoopTerminated)
    }

    fn invoke_from_event_loop(&self, event: Task) -> std::result::Result<(), EventLoopError> {
        self.0
            .send(Message::Invoke(event))
            .map_err(|_| EventLoopError::EventLoopTerminated)
    }
}

struct OverlayPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
    proxy: Proxy,
}

impl Platform for OverlayPlatform {
    fn create_window_adapter(
        &self,
    ) -> std::result::Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(self.proxy.clone()))
    }
}

struct Ui {
    app: AppWindow,
    _status_timer: slint::Timer,
    window: Rc<MinimalSoftwareWindow>,
    queue: Receiver<Message>,
    keyboard_requests: Receiver<(SharedString, bool)>,
    position: Option<LogicalPosition>,
    rgba: Vec<PremultipliedRgbaColor>,
}

impl Ui {
    fn new(dir: &Path) -> Result<Self> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let (send, queue) = mpsc::channel();
        platform::set_platform(Box::new(OverlayPlatform {
            window: window.clone(),
            start: Instant::now(),
            proxy: Proxy(send),
        }))?;
        let app = AppWindow::new()?;
        app.global::<VrMode>().set_on(true);
        let (request, keyboard_requests) = mpsc::channel();
        app.global::<VrKeyboard>().on_open(move |text, multiline| {
            let _ = request.send((text, multiline));
        });
        let status_timer = model::connect(
            &app,
            dir.to_owned(),
            None,
            None,
            false,
            model::InitialNotes::None,
            None,
        )?;
        app.show()?;
        window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: SCALE,
        });
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        window.request_redraw();
        Ok(Self {
            app,
            _status_timer: status_timer,
            window,
            queue,
            keyboard_requests,
            position: None,
            rgba: vec![PremultipliedRgbaColor::default(); (WIDTH * HEIGHT) as usize],
        })
    }

    fn pump(&self) -> bool {
        for message in self.queue.try_iter() {
            match message {
                Message::Invoke(task) => task(),
                Message::Quit => return false,
            }
        }
        platform::update_timers_and_animations();
        true
    }

    fn draw(&mut self) -> bool {
        self.window.draw_if_needed(|renderer| {
            renderer.render(&mut self.rgba, WIDTH as usize);
        })
    }

    fn pointer(&mut self, event: &Event) {
        let input = match event.kind {
            openvr::MOUSE_MOVE | openvr::MOUSE_DOWN | openvr::MOUSE_UP => {
                let mouse = unsafe { event.data.mouse };
                let position = mouse_position(mouse.x, mouse.y, HEIGHT as f32, SCALE);
                self.position = Some(position);
                if event.kind == openvr::MOUSE_MOVE {
                    WindowEvent::PointerMoved { position }
                } else {
                    let button = match mouse.button {
                        openvr::MOUSE_LEFT => PointerEventButton::Left,
                        openvr::MOUSE_RIGHT => PointerEventButton::Right,
                        openvr::MOUSE_MIDDLE => PointerEventButton::Middle,
                        _ => return,
                    };
                    if event.kind == openvr::MOUSE_DOWN {
                        WindowEvent::PointerPressed { position, button }
                    } else {
                        WindowEvent::PointerReleased { position, button }
                    }
                }
            }
            openvr::SCROLL_DISCRETE | openvr::SCROLL_SMOOTH => {
                let Some(position) = self.position else {
                    return;
                };
                let scroll = unsafe { event.data.scroll };
                // Use Slint wheel pixels. The conversion needs controller tuning.
                let pixels_per_step = 40.0;
                WindowEvent::PointerScrolled {
                    position,
                    delta_x: scroll.x_delta * pixels_per_step,
                    delta_y: scroll.y_delta * pixels_per_step,
                }
            }
            openvr::FOCUS_LEAVE | openvr::OVERLAY_HIDDEN => {
                self.position = None;
                WindowEvent::PointerExited
            }
            _ => return,
        };
        self.window.dispatch_event(input);
    }
}

fn done_events(text: SharedString, multiline: bool) -> Vec<WindowEvent> {
    let press = |text| WindowEvent::KeyPressed { text };
    let release = |text| WindowEvent::KeyReleased { text };
    // Slint ignores empty text key events. Backspace clears the selection in that case.
    let text = if text.is_empty() {
        Key::Backspace.into()
    } else {
        text
    };
    let mut events = vec![
        press(Key::Control.into()),
        press("a".into()),
        release("a".into()),
        release(Key::Control.into()),
        press(text.clone()),
        release(text),
    ];
    if !multiline {
        events.extend([press(Key::Return.into()), release(Key::Return.into())]);
    }
    events
}

fn finish_keyboard(app: &AppWindow, input: Option<(SharedString, bool)>) {
    if let Some((text, multiline)) = input {
        for event in done_events(text, multiline) {
            app.window().dispatch_event(event);
        }
    }
    let keyboard = app.global::<VrKeyboard>();
    keyboard.set_generation(keyboard.get_generation().wrapping_add(1));
    // Apply the focus change before processing any queued controller clicks.
    platform::update_timers_and_animations();
}

fn mouse_position(x: f32, y: f32, height: f32, scale: f32) -> LogicalPosition {
    let y = if FLIP_Y { height - y } else { y };
    LogicalPosition::new(x / scale, y / scale)
}

fn next_notice(last_seen: Option<i64>, started_ms: i64, entry: Option<Applied>) -> Option<String> {
    let entry = entry?;
    (entry.at_ms > started_ms && last_seen.is_none_or(|last| entry.at_ms > last))
        .then(|| format!("Favourite {}: {}", entry.slot, entry.label))
}

struct Notices {
    db: Db,
    version: Option<i64>,
    last_seen: Option<i64>,
    started_ms: i64,
    next_poll: Instant,
}

impl Notices {
    fn new(dir: &Path, started_ms: i64) -> hub_core::Result<Self> {
        let db = Db::open_read_only(&dir.join("hub.db"))?;
        db.conn.busy_timeout(Duration::ZERO)?;
        Ok(Self {
            db,
            version: None,
            last_seen: None,
            started_ms,
            next_poll: Instant::now(),
        })
    }

    fn poll(&mut self, tick: Instant) -> hub_core::Result<Option<String>> {
        if tick < self.next_poll {
            return Ok(None);
        }
        self.next_poll = tick + IDLE_INTERVAL;
        let version = model::data_version(&self.db)?;
        if self.version == Some(version) {
            return Ok(None);
        }
        let entry = favourites::last_applied(&self.db)?;
        let at_ms = entry.as_ref().map(|applied| applied.at_ms);
        let notice = next_notice(self.last_seen, self.started_ms, entry);
        self.version = Some(version);
        if notice.is_some() {
            self.last_seen = at_ms;
        }
        Ok(notice)
    }
}

pub fn run(dir: &Path) -> Result<()> {
    let started_ms = Utc::now().timestamp_millis();
    let Some(_instance) = overlay_instance(INSTANCE)? else {
        return Ok(());
    };
    let stop = stop_event(STOP_EVENT)?;
    let runtime = match Runtime::connect() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("avatar-hub: {error}");
            return Ok(());
        }
    };
    if wait_for_stop(&stop, Duration::ZERO)? {
        return Ok(());
    }
    // Drop the dashboard before releasing the D3D11 texture.
    let gpu;
    let dashboard = runtime.dashboard()?;
    gpu = match Gpu::new(WIDTH, HEIGHT) {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            eprintln!(
                "avatar-hub: D3D11 texture initialization failed ({error}). Using SetOverlayRaw."
            );
            None
        }
    };
    dashboard.set_mouse_scale(WIDTH, HEIGHT)?;
    let mut ui = Ui::new(dir)?;
    let mut notices = Notices::new(dir, started_ms)?;
    run_loop(&dashboard, gpu.as_ref(), &mut ui, &mut notices, &stop)?;
    ui.app.hide()?;
    Ok(())
}

fn run_loop(
    vr: &Dashboard<'_>,
    gpu: Option<&Gpu>,
    ui: &mut Ui,
    notices: &mut Notices,
    stop: &OwnedHandle,
) -> Result<()> {
    let mut event = Event::empty();
    // Submit the initial draw before waiting for visibility. The dashboard may need a texture
    // before it can show the tile's contents for the first time.
    let mut first_frame = true;
    while !wait_for_stop(stop, Duration::ZERO)? {
        let tick = Instant::now();
        if vr.check_quit(&mut event) {
            break;
        }
        while vr.poll_event(&mut event) {
            match event.kind {
                openvr::KEYBOARD_DONE | openvr::KEYBOARD_CLOSED => {
                    if let Some(multiline) = vr.finish_keyboard() {
                        let input = (event.kind == openvr::KEYBOARD_DONE)
                            .then(|| (vr.get_keyboard_text().into(), multiline));
                        finish_keyboard(&ui.app, input);
                    }
                }
                openvr::FOCUS_LEAVE | openvr::OVERLAY_HIDDEN | openvr::MOUSE_UP => {
                    ui.pointer(&event);
                }
                // Keep the field focused while the SteamVR keyboard is open.
                _ if !vr.is_keyboard_open() => ui.pointer(&event),
                _ => (),
            }
        }
        if !ui.pump() {
            break;
        }
        for (text, multiline) in ui.keyboard_requests.try_iter() {
            if let Err(error) = vr.show_keyboard(&text, multiline) {
                eprintln!("avatar-hub: {error}");
                finish_keyboard(&ui.app, None);
            }
        }
        match notices.poll(tick) {
            Ok(Some(text)) => {
                if let Err(error) = vr.notify(&text) {
                    eprintln!("avatar-hub: {error}");
                }
            }
            Ok(None) => (),
            Err(error) => eprintln!("avatar-hub: {error}"),
        }
        let visible = vr.is_visible();
        if (visible || first_frame) && ui.draw() {
            if let Some(gpu) = gpu {
                gpu.upload(&ui.rgba);
                vr.set_texture(gpu.raw_texture())?;
            } else {
                vr.set_raw(&mut ui.rgba, WIDTH, HEIGHT)?;
            }
            first_frame = false;
        }
        let interval = if visible {
            FRAME_INTERVAL
        } else {
            IDLE_INTERVAL
        };
        if wait_for_stop(stop, interval.saturating_sub(tick.elapsed()))? {
            break;
        }
    }
    Ok(())
}

struct OverlayInstance(OwnedHandle);

impl Drop for OverlayInstance {
    fn drop(&mut self) {
        // This runs on the owning thread after the overlay and runtime have dropped.
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

fn overlay_instance(name: &str) -> io::Result<Option<OverlayInstance>> {
    let name = wide(name);
    unsafe {
        let mutex = CreateMutexW(ptr::null(), 1, name.as_ptr());
        let error = GetLastError();
        if mutex.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let mutex = OwnedHandle::from_raw_handle(mutex);
        Ok((error != ERROR_ALREADY_EXISTS).then(|| OverlayInstance(mutex)))
    }
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

fn stop_event(name: &str) -> io::Result<OwnedHandle> {
    let name = wide(name);
    unsafe {
        let event = CreateEventW(ptr::null(), 1, 0, name.as_ptr());
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(event))
    }
}

fn wait_for_stop(event: &OwnedHandle, timeout: Duration) -> io::Result<bool> {
    match unsafe { WaitForSingleObject(event.as_raw_handle(), timeout.as_millis() as u32) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

pub fn stop() -> io::Result<()> {
    stop_overlay(INSTANCE, STOP_EVENT)
}

fn stop_overlay(instance: &str, event: &str) -> io::Result<()> {
    let name = wide(instance);
    let mutex = unsafe {
        let mutex = OpenMutexW(
            SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
            0,
            name.as_ptr(),
        );
        if mutex.is_null() {
            let error = GetLastError();
            return if error == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(error as i32))
            };
        }
        OwnedHandle::from_raw_handle(mutex)
    };
    // Create or open the manual-reset event so a stop during initialization is remembered.
    let stop = stop_event(event)?;
    if unsafe { SetEvent(stop.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    match unsafe { WaitForSingleObject(mutex.as_raw_handle(), 10_000) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => {
            drop(OverlayInstance(mutex));
            Ok(())
        }
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "SteamVR tile did not stop within 10 seconds",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(test)]
mod tests;
