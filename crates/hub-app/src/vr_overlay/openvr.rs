use std::cell::Cell;
use std::error::Error;
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr;

use hub_core::steamvr::APP_KEY;
use libloading::Library;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Handle = u64;
type OverlayError = i32;
type Init = unsafe extern "C" fn(*mut i32, i32, *const c_char) -> u32;
type Shutdown = unsafe extern "C" fn();
type GetInterface = unsafe extern "C" fn(*const c_char, *mut i32) -> *mut c_void;

const BACKGROUND: i32 = 3;
const INPUT_MOUSE: i32 = 1;
const SMOOTH_SCROLL: i32 = 1 << 17;
const QUIT: u32 = 700;
const TRANSIENT: i32 = 0;
const NOTIFICATION_STYLE_NONE: i32 = 0;
const NOTIFICATION_TEXT_BYTES: usize = 256;
const TEXTURE_TYPE_DIRECTX: i32 = 0;
const COLOR_SPACE_AUTO: i32 = 0;
const KEYBOARD_NORMAL: i32 = 0;
const KEYBOARD_SINGLE_LINE: i32 = 0;
const KEYBOARD_MULTIPLE_LINES: i32 = 1;
const KEYBOARD_MAX_CHARS: u32 = 1024;
const KEYBOARD_TEXT_BYTES: usize = 4096;
const ICON_SIZE: u32 = 64;
const ICON: &[u8; (ICON_SIZE * ICON_SIZE * 4) as usize] =
    include_bytes!("../../../../assets/icon/avatar-hub-64.rgba");
pub const MOUSE_MOVE: u32 = 300;
pub const MOUSE_DOWN: u32 = 301;
pub const MOUSE_UP: u32 = 302;
pub const FOCUS_LEAVE: u32 = 304;
pub const SCROLL_DISCRETE: u32 = 305;
pub const SCROLL_SMOOTH: u32 = 309;
pub const OVERLAY_HIDDEN: u32 = 501;
pub const KEYBOARD_CLOSED: u32 = 1200;
pub const KEYBOARD_DONE: u32 = 1202;
pub const MOUSE_LEFT: u32 = 1;
pub const MOUSE_RIGHT: u32 = 2;
pub const MOUSE_MIDDLE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mouse {
    pub x: f32,
    pub y: f32,
    pub button: u32,
    pub cursor_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Scroll {
    pub x_delta: f32,
    pub y_delta: f32,
    pub unused: u32,
    pub viewport_scale: f32,
    pub cursor_index: u32,
}

// Win64 uses pack(8). The reserved member has six uint64_t fields, so it
// accounts for the union's 48 bytes and alignment (shared by ProgressUpdate).
#[repr(C)]
pub union EventData {
    reserved: [u64; 6],
    pub mouse: Mouse,
    pub scroll: Scroll,
}

#[repr(C)]
pub struct Event {
    pub kind: u32,
    device: u32,
    age_seconds: f32,
    pub data: EventData,
}

impl Event {
    pub fn empty() -> Self {
        Self {
            kind: 0,
            device: 0,
            age_seconds: 0.0,
            data: EventData { reserved: [0; 6] },
        }
    }
}

// The FnTables have one pointer per virtual method in the vendored header's
// declaration order, without a C++ `this` parameter. OPENVR_FNTABLE_CALLTYPE
// is __stdcall on Windows (the common x64 ABI here).
#[repr(C)]
struct SystemTable {
    unused_0_to_29: [*const c_void; 30],
    poll_event: unsafe extern "system" fn(*mut Event, u32) -> bool,
    unused_31_to_46: [*const c_void; 16],
    acknowledge_quit: unsafe extern "system" fn(),
}

#[repr(C)]
struct OverlayTable {
    unused_0_to_2: [*const c_void; 3],
    destroy: unsafe extern "system" fn(Handle) -> OverlayError,
    unused_4_to_10: [*const c_void; 7],
    set_flag: unsafe extern "system" fn(Handle, i32, bool) -> OverlayError,
    unused_12_to_21: [*const c_void; 10],
    set_width: unsafe extern "system" fn(Handle, f32) -> OverlayError,
    unused_23_to_44: [*const c_void; 22],
    is_visible: unsafe extern "system" fn(Handle) -> bool,
    unused_46_to_47: [*const c_void; 2],
    poll_event: unsafe extern "system" fn(Handle, *mut Event, u32) -> bool,
    unused_49: *const c_void,
    set_input: unsafe extern "system" fn(Handle, i32) -> OverlayError,
    unused_51: *const c_void,
    set_mouse_scale: unsafe extern "system" fn(Handle, *const [f32; 2]) -> OverlayError,
    unused_53_to_59: [*const c_void; 7],
    set_texture: unsafe extern "system" fn(Handle, *const Texture) -> OverlayError,
    clear_texture: unsafe extern "system" fn(Handle) -> OverlayError,
    set_raw: unsafe extern "system" fn(Handle, *mut c_void, u32, u32, u32) -> OverlayError,
    unused_63_to_66: [*const c_void; 4],
    create_dashboard: unsafe extern "system" fn(
        *const c_char,
        *const c_char,
        *mut Handle,
        *mut Handle,
    ) -> OverlayError,
    unused_68_to_74: [*const c_void; 7],
    show_keyboard_for_overlay: unsafe extern "system" fn(
        Handle,
        i32,
        i32,
        u32,
        *const c_char,
        u32,
        *const c_char,
        u64,
    ) -> OverlayError,
    get_keyboard_text: unsafe extern "system" fn(*mut c_char, u32) -> u32,
    hide_keyboard: unsafe extern "system" fn(),
}

#[repr(C)]
struct Texture {
    handle: *mut c_void,
    kind: i32,
    color_space: i32,
}

#[repr(C)]
struct NotificationBitmap {
    data: *mut c_void,
    width: i32,
    height: i32,
    bytes_per_pixel: i32,
}

#[repr(C)]
struct NotificationTable {
    create: unsafe extern "system" fn(
        Handle,
        u64,
        i32,
        *const c_char,
        i32,
        *const NotificationBitmap,
        *mut u32,
    ) -> i32,
}

const OVERLAY_VERSION: &CStr = c"FnTable:IVROverlay_028";
const SYSTEM_VERSION: &CStr = c"FnTable:IVRSystem_026";
const NOTIFICATION_VERSION: &CStr = c"FnTable:IVRNotifications_002";
const EVENT_BYTES: u32 = size_of::<Event>() as u32;

pub struct Runtime {
    _library: Library,
    shutdown: Shutdown,
    get_interface: GetInterface,
}

impl Runtime {
    pub fn connect() -> Result<Self> {
        let paths = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA missing")?)
            .join("openvr/openvrpaths.vrpath");
        let json = fs::read(&paths).map_err(|error| format!("{}: {error}", paths.display()))?;
        let paths: serde_json::Value = serde_json::from_slice(&json)?;
        let Some(runtime) = paths["runtime"].as_array().and_then(|paths| {
            paths
                .iter()
                .filter_map(|entry| entry.as_str())
                .find(|entry| !entry.is_empty())
        }) else {
            return Err("SteamVR runtime path unavailable in openvrpaths.vrpath".into());
        };
        let dll = PathBuf::from(runtime).join("bin/win64/openvr_api.dll");
        if !dll.is_absolute() {
            return Err("SteamVR runtime path must be absolute".into());
        }
        let library = unsafe { Library::new(&dll) }?;
        let (init, shutdown, get_interface): (Init, Shutdown, GetInterface) = unsafe {
            (
                *library.get(b"VR_InitInternal2\0")?,
                *library.get(b"VR_ShutdownInternal\0")?,
                *library.get(b"VR_GetGenericInterface\0")?,
            )
        };
        let mut error = 0;
        // Keep the Background connection for the dashboard calls. Reinitializing as an
        // Overlay client could start SteamVR if its server exited between the two calls.
        unsafe { init(&mut error, BACKGROUND, ptr::null()) };
        if error != 0 {
            return Err(format!("OpenVR Background init failed ({error})").into());
        }
        Ok(Self {
            _library: library,
            shutdown,
            get_interface,
        })
    }

    unsafe fn table<T>(&self, version: &CStr) -> Result<&T> {
        let mut error = 0;
        let table = unsafe { (self.get_interface)(version.as_ptr(), &mut error) };
        if error != 0 || table.is_null() {
            return Err(
                format!("{} rejected by OpenVR ({error})", version.to_string_lossy()).into(),
            );
        }
        Ok(unsafe { &*table.cast() })
    }

    pub fn dashboard(&self) -> Result<Dashboard<'_>> {
        let (system, overlay): (&SystemTable, &OverlayTable) =
            unsafe { (self.table(SYSTEM_VERSION)?, self.table(OVERLAY_VERSION)?) };
        let notifications = unsafe { self.table(NOTIFICATION_VERSION)? };
        let (mut main, mut thumbnail) = (0, 0);
        let key = CString::new(APP_KEY)?;
        check("CreateDashboardOverlay", unsafe {
            (overlay.create_dashboard)(
                key.as_ptr(),
                c"Avatar Hub".as_ptr(),
                &mut main,
                &mut thumbnail,
            )
        })?;
        let dashboard = Dashboard {
            system,
            overlay,
            notifications,
            main,
            thumbnail,
            keyboard_multiline: Cell::new(None),
        };
        check("SetOverlayWidthInMeters", unsafe {
            (overlay.set_width)(main, 2.0)
        })?;
        check("SetOverlayInputMethod", unsafe {
            (overlay.set_input)(main, INPUT_MOUSE)
        })?;
        check("SetOverlayFlag(SmoothScroll)", unsafe {
            (overlay.set_flag)(main, SMOOTH_SCROLL, true)
        })?;
        let mut icon = *ICON;
        let result = unsafe {
            (overlay.set_raw)(thumbnail, icon.as_mut_ptr().cast(), ICON_SIZE, ICON_SIZE, 4)
        };
        check("SetOverlayRaw(thumbnail)", result)?;
        Ok(dashboard)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { (self.shutdown)() };
    }
}

pub struct Dashboard<'a> {
    system: &'a SystemTable,
    overlay: &'a OverlayTable,
    notifications: &'a NotificationTable,
    main: Handle,
    thumbnail: Handle,
    keyboard_multiline: Cell<Option<bool>>,
}

impl Dashboard<'_> {
    pub fn set_mouse_scale(&self, width: u32, height: u32) -> Result<()> {
        check("SetOverlayMouseScale", unsafe {
            (self.overlay.set_mouse_scale)(self.main, &[width as f32, height as f32])
        })
    }

    pub fn check_quit(&self, event: &mut Event) -> bool {
        while unsafe { (self.system.poll_event)(event, EVENT_BYTES) } {
            if event.kind == QUIT {
                unsafe { (self.system.acknowledge_quit)() };
                return true;
            }
        }
        false
    }

    pub fn poll_event(&self, event: &mut Event) -> bool {
        unsafe { (self.overlay.poll_event)(self.main, event, EVENT_BYTES) }
    }

    pub fn is_visible(&self) -> bool {
        unsafe { (self.overlay.is_visible)(self.main) }
    }

    pub fn show_keyboard(&self, text: &str, multiline: bool) -> Result<()> {
        if self.is_keyboard_open() {
            return Ok(());
        }
        let text = CString::new(text.replace('\0', "�"))?;
        let line_mode = if multiline {
            KEYBOARD_MULTIPLE_LINES
        } else {
            KEYBOARD_SINGLE_LINE
        };
        check("ShowKeyboardForOverlay", unsafe {
            (self.overlay.show_keyboard_for_overlay)(
                self.main,
                KEYBOARD_NORMAL,
                line_mode,
                0,
                c"Avatar Hub".as_ptr(),
                KEYBOARD_MAX_CHARS,
                text.as_ptr(),
                0,
            )
        })?;
        self.keyboard_multiline.set(Some(multiline));
        Ok(())
    }

    pub fn is_keyboard_open(&self) -> bool {
        self.keyboard_multiline.get().is_some()
    }

    pub fn finish_keyboard(&self) -> Option<bool> {
        self.keyboard_multiline.take()
    }

    pub fn get_keyboard_text(&self) -> String {
        let mut buffer = [0u8; KEYBOARD_TEXT_BYTES];
        unsafe {
            (self.overlay.get_keyboard_text)(buffer.as_mut_ptr().cast(), buffer.len() as u32)
        };
        keyboard_text(&buffer)
    }

    pub fn set_texture(&self, texture: *mut c_void) -> Result<()> {
        let texture = Texture {
            handle: texture,
            kind: TEXTURE_TYPE_DIRECTX,
            color_space: COLOR_SPACE_AUTO,
        };
        check("SetOverlayTexture", unsafe {
            (self.overlay.set_texture)(self.main, &texture)
        })
    }

    pub fn clear_texture(&self) {
        unsafe { (self.overlay.clear_texture)(self.main) };
    }

    pub fn set_raw(
        &self,
        buffer: &mut [slint::platform::software_renderer::PremultipliedRgbaColor],
        width: u32,
        height: u32,
    ) -> Result<()> {
        assert_eq!(buffer.len(), (width * height) as usize);
        check("SetOverlayRaw", unsafe {
            (self.overlay.set_raw)(self.main, buffer.as_mut_ptr().cast(), width, height, 4)
        })
    }

    pub fn notify(&self, text: &str) -> Result<()> {
        let text = text.replace('\0', "�");
        let text = CString::new(&text[..text.floor_char_boundary(NOTIFICATION_TEXT_BYTES - 1)])?;
        let mut icon = *ICON;
        let bitmap = NotificationBitmap {
            data: icon.as_mut_ptr().cast(),
            width: ICON_SIZE as i32,
            height: ICON_SIZE as i32,
            bytes_per_pixel: 4,
        };
        let mut id = 0;
        let error = unsafe {
            (self.notifications.create)(
                self.main,
                0,
                TRANSIENT,
                text.as_ptr(),
                NOTIFICATION_STYLE_NONE,
                &bitmap,
                &mut id,
            )
        };
        if error != 0 {
            return Err(format!("CreateNotification: OpenVR notification error {error}").into());
        }
        Ok(())
    }
}

impl Drop for Dashboard<'_> {
    fn drop(&mut self) {
        if self.is_keyboard_open() {
            unsafe { (self.overlay.hide_keyboard)() };
        }
        self.clear_texture();
        unsafe {
            (self.overlay.destroy)(self.thumbnail);
            (self.overlay.destroy)(self.main);
        }
    }
}

fn keyboard_text(buffer: &[u8]) -> String {
    let bytes = buffer.split(|&byte| byte == 0).next().unwrap_or_default();
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        // The fixed-size buffer can end partway through a multibyte character.
        Err(error) => String::from_utf8_lossy(&bytes[..error.valid_up_to()]).into_owned(),
    }
}

fn check(operation: &str, error: OverlayError) -> Result<()> {
    if error == 0 {
        Ok(())
    } else {
        Err(format!("{operation}: OpenVR overlay error {error}").into())
    }
}

#[cfg(test)]
mod tests;
