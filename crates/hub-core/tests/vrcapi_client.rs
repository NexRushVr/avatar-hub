use hub_core::vrcapi::{allowed, API_BASE};

#[test]
fn allowlist_table() {
    for (method, path) in [
        ("GET", "auth/user"),
        ("POST", "auth/twofactorauth/totp/verify"),
        ("POST", "auth/twofactorauth/emailotp/verify"),
        ("POST", "auth/twofactorauth/otp/verify"),
        ("GET", "avatars?user=me"),
        (
            "GET",
            "avatars?user=me&releaseStatus=all&n=50&offset=0&sort=updated&order=descending",
        ),
        ("GET", "avatars/avtr_x"),
        ("PUT", "avatars/avtr_x/select"),
        ("GET", &format!("{API_BASE}/file/file_x/1/file")),
        // VRChat's thumbnailImageUrl shape: resized image, version, width.
        ("GET", &format!("{API_BASE}/image/file_x/3/256")),
        ("GET", "https://files.vrchat.cloud/images/file_x/1/256"),
    ] {
        assert!(allowed(method, path), "{method} {path}");
    }
    for (method, path) in [
        ("PUT", "avatars/avtr_x"),
        ("DELETE", "avatars/avtr_x"),
        ("GET", "users/usr_x"),
        ("GET", "worlds"),
        ("GET", "avatars?user=usr_other"),
        ("POST", "file"),
        ("GET", "avatars"),
        ("GET", "avatars?user=me&user=usr_other"),
        ("GET", "avatars?user=me&%75ser=usr_other"),
        ("GET", "avatars/avtr_x%2f.."),
        ("GET", &format!("{API_BASE}/users/usr_x")),
        ("PUT", &format!("{API_BASE}/image/file_x/3/256")),
        ("GET", &format!("{API_BASE}/image/file_x/3/256/extra")),
        ("GET", &format!("{API_BASE}/image/file_x/3/big")),
        ("GET", &format!("{API_BASE}/image/file_x/v/256")),
        ("GET", &format!("{API_BASE}/image/usr_x/3/256")),
        ("GET", &format!("{API_BASE}/image/file_x/3/256?x=1")),
        (
            "GET",
            "https://api.vrchat.cloud.evil.invalid/file/file_x/1/file",
        ),
        (
            "GET",
            concat!("https://files.vrchat.cloud", "@evil.invalid/image.png"),
        ),
        ("GET", "http://files.vrchat.cloud/image.png"),
    ] {
        assert!(!allowed(method, path), "{method} {path}");
    }
}

#[test]
fn avatar_performance_accepts_per_platform_map_or_text() {
    use hub_core::vrcapi::ApiAvatar;
    let base = serde_json::json!({
        "id": "avtr_00000000-0000-0000-0000-000000000001",
        "name": "A",
        "releaseStatus": "private",
    });
    let with = |performance: serde_json::Value| {
        let mut json = base.clone();
        json["performance"] = performance;
        serde_json::from_value::<ApiAvatar>(json)
            .unwrap()
            .performance
    };
    // VRChat's current shape: one rating per platform.
    assert_eq!(
        with(
            serde_json::json!({"standalonewindows": "Poor", "android": "VeryPoor", "ios": "VeryPoor"})
        ),
        Some("PC Poor · Quest VeryPoor".into())
    );
    assert_eq!(
        with(serde_json::json!({"android": "Good"})),
        Some("Quest Good".into())
    );
    assert_eq!(with(serde_json::json!({})), None);
    assert_eq!(with(serde_json::json!("Medium")), Some("Medium".into()));
    assert_eq!(with(serde_json::Value::Null), None);
    assert_eq!(
        serde_json::from_value::<ApiAvatar>(base)
            .unwrap()
            .performance,
        None
    );
}
