#[path = "fake_api.rs"]
mod fake_api;

use std::time::Duration;

use self::fake_api::{FakeApi, Reply};
use super::{ApiClient, ApiError};

#[test]
fn disallowed_never_hits_network() {
    let server = FakeApi::new(|_, _| Reply::new(200, "{}"));
    let mut client = ApiClient::new(&server.base, None);
    for (method, path) in [
        ("PUT", "avatars/avtr_x"),
        ("GET", "avatars?user=usr_other"),
        ("GET", "https://files.vrchat.cloud/images/file_x/1/256"),
    ] {
        assert!(matches!(
            client.request(method, path, None, None),
            Err(ApiError::NotAllowed(_))
        ));
    }
    assert!(server.requests().is_empty());
}

#[test]
fn user_agent_exact() {
    let server = FakeApi::new(|_, _| Reply::new(200, "{}"));
    let mut client = ApiClient::new(&server.base, None);
    client.request("GET", "auth/user", None, None).unwrap();
    let requests = server.requests();
    assert_eq!(requests[0].line, "GET /api/1/auth/user HTTP/1.1");
    assert_eq!(requests[0].header("User-Agent"), Some(crate::USER_AGENT));
}

#[test]
fn rate_one_per_second() {
    let server = FakeApi::new(|_, _| Reply::new(200, "{}"));
    let mut client = ApiClient::new(&server.base, None);
    client.request("GET", "auth/user", None, None).unwrap();
    client.request("GET", "auth/user", None, None).unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].at - requests[0].at >= Duration::from_secs(1));
}

#[test]
fn retry_after_once() {
    let server = FakeApi::new(|_, _| Reply::new(429, "{}").header("Retry-After", "2"));
    let mut client = ApiClient::new(&server.base, None);
    assert!(matches!(
        client.request("GET", "auth/user", None, None),
        Err(ApiError::RateLimited)
    ));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].at - requests[0].at >= Duration::from_secs(2));
    assert_eq!(requests[0].line, requests[1].line);
}

#[test]
fn set_cookie_captured() {
    let server = FakeApi::new(|index, _| match index {
        0 => Reply::new(200, "{}")
            .header("Set-Cookie", "auth=fake-session; Path=/; HttpOnly")
            .header("Set-Cookie", "twoFactorAuth=fake-2fa; Secure; Path=/")
            .header("Set-Cookie", "unrelated=ignore; Path=/"),
        _ => Reply::new(200, "{}").header("Set-Cookie", "auth=rotated; Path=/"),
    });
    let mut client = ApiClient::new(&server.base, None);
    client.request("GET", "auth/user", None, None).unwrap();
    assert_eq!(
        client.cookies(),
        Some("auth=fake-session; twoFactorAuth=fake-2fa")
    );
    client.request("GET", "auth/user", None, None).unwrap();
    assert_eq!(
        server.requests()[1].header("Cookie"),
        Some("auth=fake-session; twoFactorAuth=fake-2fa")
    );
    assert_eq!(
        client.cookies(),
        Some("auth=rotated; twoFactorAuth=fake-2fa")
    );
}
