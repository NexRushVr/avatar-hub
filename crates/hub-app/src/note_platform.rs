use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};

use hub_core::{Error, Result};
use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, SW_SHOWNORMAL,
};

pub fn play_wav(path: &Path) -> Result<()> {
    let path: Vec<_> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // The path is NUL terminated and lives through the call.
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            null(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if result <= 32 {
        return Err(Error::Other(format!(
            "Windows could not open the WAV (ShellExecuteW {result})"
        )));
    }
    Ok(())
}

pub fn app_window(title: &str) -> HWND {
    let title: Vec<_> = title.encode_utf16().chain([0]).collect();
    unsafe { FindWindowW(null(), title.as_ptr()) }
}

pub fn copy_for_ai(title: &str, markdown: &str) -> Result<()> {
    const CF_UNICODETEXT: u32 = 13;
    let text: Vec<_> = markdown
        .replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .replace('\0', "�")
        .encode_utf16()
        .chain([0])
        .collect();
    let window = app_window(title);
    let mut pid = 0;
    // Use our window as owner. EmptyClipboard requires a non-null owner for SetClipboardData.
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
        if pid != std::process::id() {
            return Err(Error::Other("The avatar-hub window is unavailable".into()));
        }
        let memory = GlobalAlloc(GMEM_MOVEABLE, text.len() * size_of::<u16>());
        if memory.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let result = (|| {
            let buffer = GlobalLock(memory).cast::<u16>();
            if buffer.is_null() {
                return Err(io::Error::last_os_error());
            }
            buffer.copy_from_nonoverlapping(text.as_ptr(), text.len());
            GlobalUnlock(memory);
            if OpenClipboard(window) == 0 {
                return Err(io::Error::last_os_error());
            }
            let result =
                if EmptyClipboard() != 0 && !SetClipboardData(CF_UNICODETEXT, memory).is_null() {
                    Ok(()) // Windows owns the allocation after SetClipboardData succeeds.
                } else {
                    Err(io::Error::last_os_error())
                };
            CloseClipboard();
            result
        })();
        if result.is_err() {
            GlobalFree(memory);
        }
        Ok(result?)
    }
}
