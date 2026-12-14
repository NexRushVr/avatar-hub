#[path = "support/fake_api.rs"]
mod fake_api;

use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fake_api::{FakeApi, Reply, Request};
#[cfg(windows)]
use hub_core::vrcapi::Session;
use hub_core::vrcapi::{ApiClient, ApiError, LoginStep, TwoFactorKind};

const USER: &str = r#"{"displayName":"Fake Owner","id":"usr_owner"}"#;
const TOTP: &str = r#"{"requiresTwoFactorAuth":["totp","otp"]}"#;
const COOKIE: &str = "auth=fake-login-session";

#[test]
fn oversized_valid_response_is_rejected() {
    let fake = FakeApi::new(|_, _| {
        let mut body = USER.as_bytes().to_vec();
        body.resize(16 * 1024 * 1024 + 1, b' ');
        Reply::new(200, body)
    });
    let mut api = ApiClient::new(&fake.base, Some(COOKIE.into()));
    assert!(api.current_user().is_err());
}

fn signed_in() -> LoginStep {
    LoginStep::SignedIn {
        display_name: "Fake Owner".into(),
        user_id: "usr_owner".into(),
    }
}

fn login_reply(body: &str) -> Reply {
    Reply::new(200, body).header("Set-Cookie", format!("{COOKIE}; Path=/; HttpOnly"))
}

fn verify_request(request: &Request, endpoint: &str, code: &str) {
    assert_eq!(
        request.line,
        format!("POST /api/1/auth/twofactorauth/{endpoint}/verify HTTP/1.1")
    );
    assert_eq!(request.header("Cookie"), Some(COOKIE));
    assert!(request.header("Authorization").is_none());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
        serde_json::json!({ "code": code })
    );
}

#[test]
fn login_no_2fa() {
    let server = FakeApi::new(|_, _| login_reply(USER));
    let mut client = ApiClient::new(&server.base, None);
    let step = client.login("fake:user", &mut "a bé%".into()).unwrap();
    assert_eq!(step, signed_in());
    assert_eq!(client.cookies(), Some(COOKIE));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "GET /api/1/auth/user HTTP/1.1");
    assert_eq!(
        requests[0].header("Authorization"),
        Some("Basic ZmFrZSUzQXVzZXI6YSUyMGIlQzMlQTklMjU=")
    );
}

#[test]
fn login_totp_flow() {
    let server = FakeApi::new(|index, request| match index {
        0 => login_reply(TOTP),
        1 => {
            verify_request(request, "totp", "123456");
            Reply::new(200, r#"{"verified":true}"#)
                .header("Set-Cookie", "twoFactorAuth=fake-verified; Path=/")
        }
        2 => {
            assert_eq!(request.line, "GET /api/1/auth/user HTTP/1.1");
            assert_eq!(
                request.header("Cookie"),
                Some("auth=fake-login-session; twoFactorAuth=fake-verified")
            );
            assert!(request.header("Authorization").is_none());
            Reply::new(200, USER)
        }
        _ => panic!("unexpected request"),
    });
    let mut client = ApiClient::new(&server.base, None);
    assert_eq!(
        client.login("owner", &mut "password".into()).unwrap(),
        LoginStep::NeedsTwoFactor(vec![TwoFactorKind::Totp, TwoFactorKind::Otp])
    );
    assert_eq!(
        client
            .verify_two_factor(TwoFactorKind::Totp, "123456")
            .unwrap(),
        signed_in()
    );
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn email_otp_flow() {
    let server = FakeApi::new(|index, request| match index {
        0 => login_reply(r#"{"requiresTwoFactorAuth":["emailOtp"]}"#),
        1 => {
            verify_request(request, "emailotp", "012345");
            Reply::new(200, r#"{"verified":true}"#)
        }
        2 => Reply::new(200, USER),
        _ => panic!("unexpected request"),
    });
    let mut client = ApiClient::new(&server.base, None);
    assert_eq!(
        client.login("owner", &mut "password".into()).unwrap(),
        LoginStep::NeedsTwoFactor(vec![TwoFactorKind::EmailOtp])
    );
    assert_eq!(
        client
            .verify_two_factor(TwoFactorKind::EmailOtp, "012345")
            .unwrap(),
        signed_in()
    );
    assert_eq!(server.requests().len(), 3);
}

#[test]
fn wrong_code_then_right() {
    let server = FakeApi::new(|index, request| match index {
        0 => login_reply(TOTP),
        1 => {
            verify_request(request, "otp", "000000");
            Reply::new(400, r#"{"error":{"message":"Invalid code"}}"#)
        }
        2 => {
            verify_request(request, "otp", "123456");
            Reply::new(200, r#"{"verified":true}"#)
        }
        3 => Reply::new(200, USER),
        _ => panic!("unexpected request"),
    });
    let mut client = ApiClient::new(&server.base, None);
    client.login("owner", &mut "password".into()).unwrap();
    let error = client
        .verify_two_factor(TwoFactorKind::Otp, "000000")
        .unwrap_err();
    assert!(matches!(error, ApiError::Http(400, _)));
    assert!(error.to_string().contains("code"));
    assert_eq!(server.requests().len(), 2);
    assert_eq!(
        client
            .verify_two_factor(TwoFactorKind::Otp, "123456")
            .unwrap(),
        signed_in()
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[2].at - requests[1].at >= Duration::from_secs(1));
}

#[cfg(windows)]
#[test]
fn expired_session_signs_out() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let server = FakeApi::new(|index, request| {
        if index == 0 {
            return login_reply(USER);
        }
        assert_eq!(request.header("Cookie"), Some(COOKIE));
        Reply::new(401, r#"{"error":{"message":"Expired"}}"#)
    });
    let mut session = Session::new(dir.path(), &server.base);
    session
        .client
        .login("owner", &mut "password".into())
        .unwrap();
    session.persist().unwrap();
    std::fs::write(dir.path().join("keep"), b"unchanged").unwrap();
    let mut session = Session::resume(dir.path(), &server.base).unwrap().unwrap();
    let error = session.client.current_user().unwrap_err();
    assert!(matches!(error, ApiError::SignedOut));
    assert!(error.to_string().to_lowercase().contains("sign in again"));
    assert_eq!(session.client.cookies(), None);
    assert!(!dir.path().join("token.bin").exists());
    assert_eq!(
        std::fs::read(dir.path().join("keep")).unwrap(),
        b"unchanged"
    );
    assert!(matches!(
        session.client.current_user(),
        Err(ApiError::SignedOut)
    ));
    assert_eq!(server.requests().len(), 2);
    assert!(Session::resume(dir.path(), &server.base).unwrap().is_none());
}

#[test]
fn password_zeroized() {
    let server = FakeApi::new(|index, _| {
        if index == 0 {
            login_reply(USER)
        } else {
            Reply::new(401, "{}")
        }
    });
    let mut client = ApiClient::new(&server.base, None);
    let mut password = String::from("password-one");
    let (allocation, len) = (password.as_ptr(), password.len());
    assert!(client.login("owner", &mut password).is_ok());
    assert!(password.is_empty());
    assert_eq!(password.as_ptr(), allocation);
    // These bytes were initialized by the original string and remain in the same allocation.
    assert!(
        unsafe { std::slice::from_raw_parts(password.as_ptr(), len) }
            .iter()
            .all(|&byte| byte == 0)
    );

    let mut password = String::from("password-two");
    assert!(client.login("owner", &mut password).is_err());
    assert!(password.is_empty());
}

#[test]
fn no_secrets_in_logs() {
    const PASSWORD: &str = "unique-secret-password!";
    const CODE: &str = "533149";
    const AUTH: &str = "Basic b3duZXI6dW5pcXVlLXNlY3JldC1wYXNzd29yZCUyMQ==";
    let server = FakeApi::new(|index, _| match index {
        0 => login_reply(TOTP),
        _ => Reply::new(
            400,
            format!(r#"{{"error":"{PASSWORD} {CODE} {COOKIE} {AUTH}"}}"#),
        ),
    });
    let log = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&log);
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || LogWriter(Arc::clone(&captured)))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let mut client = ApiClient::new(&server.base, None);
        client.login("owner", &mut PASSWORD.into()).unwrap();
        let error = client
            .verify_two_factor(TwoFactorKind::Totp, CODE)
            .unwrap_err();
        tracing::debug!(%error, "2FA failed");
    });
    let log = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(log.contains("2FA failed"));
    for secret in [PASSWORD, CODE, "fake-login-session", AUTH] {
        assert!(!log.contains(secret));
    }
    assert_eq!(server.requests()[0].header("Authorization"), Some(AUTH));
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
