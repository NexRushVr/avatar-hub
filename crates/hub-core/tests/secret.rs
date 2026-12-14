#![cfg(windows)]

use std::fs;

use hub_core::secret::{protect, unprotect, TokenStore};
use tempfile::tempdir_in;

#[test]
fn dpapi_roundtrip() {
    let plain = b"auth=fake-session; twoFactorAuth=fake-2fa";
    let encrypted = protect(plain).unwrap();
    assert_eq!(unprotect(&encrypted).unwrap(), plain);
}

#[test]
fn token_store_file_is_not_plaintext() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let store = TokenStore::new(dir.path());
    let cookies = "auth=fake-session; twoFactorAuth=fake-2fa";
    assert_eq!(store.load().unwrap(), None);
    store.save(cookies).unwrap();
    let bytes = fs::read(dir.path().join("token.bin")).unwrap();
    assert!(!bytes
        .windows(cookies.len())
        .any(|part| part == cookies.as_bytes()));
    assert_eq!(store.load().unwrap().as_deref(), Some(cookies));
    fs::write(dir.path().join("keep"), b"untouched").unwrap();
    store.clear().unwrap();
    store.clear().unwrap();
    assert_eq!(store.load().unwrap(), None);
    assert_eq!(fs::read(dir.path().join("keep")).unwrap(), b"untouched");
}
