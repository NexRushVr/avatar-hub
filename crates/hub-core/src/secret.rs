use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::{Error, Result};

pub fn protect(plain: &[u8]) -> Result<Vec<u8>> {
    crypt(plain, true)
}

pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>> {
    crypt(blob, false)
}

#[cfg(windows)]
fn crypt(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::{ptr, slice};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    struct Output(CRYPT_INTEGER_BLOB);

    impl Drop for Output {
        fn drop(&mut self) {
            if !self.0.pbData.is_null() {
                // DPAPI allocates the output with LocalAlloc and gives us exclusive ownership.
                unsafe {
                    wipe(slice::from_raw_parts_mut(
                        self.0.pbData,
                        self.0.cbData as usize,
                    ));
                    LocalFree(self.0.pbData.cast());
                }
            }
        }
    }

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len())
            .map_err(|_| Error::Other("DPAPI input is too large".into()))?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = Output(CRYPT_INTEGER_BLOB::default());
    // DPAPI reads the input blob and writes to its own allocation.
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output.0,
            )
        }
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if output.0.cbData == 0 {
        return Ok(Vec::new());
    }
    // The output remains allocated and readable until Output is dropped.
    Ok(unsafe { slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) }.to_vec())
}

#[cfg(not(windows))]
fn crypt(_bytes: &[u8], _encrypt: bool) -> Result<Vec<u8>> {
    Err(Error::Other(
        "the Windows DPAPI token store is unavailable".into(),
    ))
}

pub(crate) fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // Volatile writes keep the compiler from treating erasure as a dead store.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

#[derive(Clone)]
pub struct TokenStore {
    path: PathBuf,
}

impl TokenStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("token.bin"),
        }
    }

    pub fn load(&self) -> Result<Option<String>> {
        let encrypted = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        String::from_utf8(unprotect(&encrypted)?)
            .map(Some)
            .map_err(|_| Error::Other("the saved session is not valid UTF-8".into()))
    }

    pub fn save(&self, cookies: &str) -> Result<()> {
        let encrypted = protect(cookies.as_bytes())?;
        let dir = self
            .path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&encrypted)?;
        file.as_file().sync_all()?;
        file.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }

    pub fn clear(&self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
