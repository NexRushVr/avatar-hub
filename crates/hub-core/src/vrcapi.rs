use std::collections::HashSet;
use std::io::Read;
use std::net::Ipv4Addr;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::secret::{wipe, TokenStore};

pub const API_BASE: &str = "https://api.vrchat.cloud/api/1";
const FILE_ORIGIN: &str = "https://files.vrchat.cloud";
const REQUEST_INTERVAL: Duration = Duration::from_secs(1);
const COOKIE_NAMES: [&str; 2] = ["auth", "twoFactorAuth"];
const PAGE_SIZE: usize = 50;
const MAX_OWN_AVATAR_PAGES: usize = 200;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IMAGE_REDIRECTS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("VRChat request is not allowed: {0}")]
    NotAllowed(String),
    #[error("VRChat session expired. Sign in again.")]
    SignedOut,
    #[error("VRChat is still rate limiting requests. Try again later.")]
    RateLimited,
    #[error("VRChat HTTP {0}: {1}")]
    Http(u16, String),
    #[error("VRChat connection: {0}")]
    Io(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TwoFactorKind {
    Totp,
    EmailOtp,
    Otp,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoginStep {
    SignedIn {
        display_name: String,
        user_id: String,
    },
    NeedsTwoFactor(Vec<TwoFactorKind>),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiAvatar {
    pub id: String,
    pub name: String,
    pub release_status: String,
    #[serde(rename = "thumbnailImageUrl")]
    pub thumbnail_url: Option<String>,
    pub image_url: Option<String>,
    pub version: Option<i64>,
    #[serde(alias = "updated_at")]
    pub updated_at: Option<String>,
    #[serde(
        alias = "performanceRating",
        default,
        deserialize_with = "performance_text"
    )]
    pub performance: Option<String>,
}

pub struct OwnAvatarList {
    pub avatars: Vec<ApiAvatar>,
    pub incomplete: bool,
}

struct OwnAvatarPass {
    avatars: Vec<ApiAvatar>,
    saw_duplicate: bool,
    incomplete: bool,
}

/// VRChat sends `performance` as one rating per platform; older shapes were plain text.
fn performance_text<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(text) => Some(text),
        Value::Object(map) => {
            let rating = |key: &str, label: &str| {
                map.get(key)
                    .and_then(Value::as_str)
                    .map(|value| format!("{label} {value}"))
            };
            let parts: Vec<_> = [
                rating("standalonewindows", "PC"),
                rating("android", "Quest"),
            ]
            .into_iter()
            .flatten()
            .collect();
            (!parts.is_empty()).then(|| parts.join(" · "))
        }
        _ => None,
    })
}

pub fn allowed(method: &str, path_and_query: &str) -> bool {
    if !safe_target(path_and_query) {
        return false;
    }
    let (path, query) = path_and_query
        .split_once('?')
        .map_or((path_and_query, None), |(path, query)| (path, Some(query)));
    if method == "GET"
        && (query.is_none() && path.strip_prefix(API_BASE).is_some_and(api_file_path)
            || path.strip_prefix(FILE_ORIGIN).is_some_and(file_host_path))
    {
        return true;
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    if path == "avatars" {
        return method == "GET" && query.is_some_and(own_avatar_query);
    }
    if query.is_some() {
        return false;
    }
    match (method, path) {
        ("GET", "auth/user")
        | (
            "POST",
            "auth/twofactorauth/totp/verify"
            | "auth/twofactorauth/emailotp/verify"
            | "auth/twofactorauth/otp/verify",
        ) => true,
        ("GET", path) => path.strip_prefix("avatars/").is_some_and(valid_avatar_id),
        ("PUT", path) => path
            .strip_prefix("avatars/")
            .and_then(|path| path.strip_suffix("/select"))
            .is_some_and(valid_avatar_id),
        _ => false,
    }
}

fn own_avatar_query(query: &str) -> bool {
    let mut own = false;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return false;
        };
        match name {
            "user" if value == "me" && !own => own = true,
            "releaseStatus" if matches!(value, "all" | "public" | "private" | "hidden") => (),
            "n" | "offset" if value.parse::<u32>().is_ok() => (),
            "sort" if value == "updated" => (),
            "order" if matches!(value, "ascending" | "descending") => (),
            _ => return false,
        }
    }
    own
}

pub(crate) fn valid_avatar_id(id: &str) -> bool {
    id.strip_prefix("avtr_").is_some_and(safe_segment)
}

fn safe_segment(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn safe_target(target: &str) -> bool {
    target
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'#'))
}

/// `/file/file_<id>/<version>/file` (full image) or `/image/file_<id>/<version>/<width>`
/// (the resized image VRChat gives as `thumbnailImageUrl`).
fn api_file_path(path: &str) -> bool {
    let mut parts = path.trim_start_matches('/').split('/');
    let number = |part: Option<&str>| part.is_some_and(|part| part.parse::<u32>().is_ok());
    let kind = parts.next();
    path.starts_with('/')
        && matches!(kind, Some("file" | "image"))
        && parts
            .next()
            .and_then(|part| part.strip_prefix("file_"))
            .is_some_and(safe_segment)
        && number(parts.next())
        && match kind {
            Some("file") => parts.next() == Some("file"),
            _ => number(parts.next()),
        }
        && parts.next().is_none()
}

fn file_host_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|path| {
        path.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
    })
}

fn is_loopback_base(base: &str) -> bool {
    let Some((address, prefix)) = base.strip_prefix("http://").map(|url| {
        url.split_once('/')
            .map_or((url, ""), |(address, prefix)| (address, prefix))
    }) else {
        return false;
    };
    let Some((host, port)) = address.split_once(':') else {
        return false;
    };
    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
        && port.parse::<u16>().is_ok_and(|port| port != 0)
        && (prefix.is_empty() || file_host_path(&format!("/{prefix}")))
}

pub struct ApiClient {
    base: String,
    cookies: Option<String>,
    last_request: Option<Instant>,
    agent: ureq::Agent,
    store: Option<TokenStore>,
    cancelled: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    image_urls: HashSet<String>,
}

impl ApiClient {
    pub fn new(base: &str, cookies: Option<String>) -> Self {
        Self {
            base: base.trim_end_matches('/').into(),
            cookies: cookies.filter(|header| {
                header
                    .split(';')
                    .all(|pair| parse_cookie(pair.trim()).is_some())
            }),
            last_request: None,
            store: None,
            cancelled: None,
            image_urls: HashSet::new(),
            agent: ureq::AgentBuilder::new()
                .user_agent(crate::USER_AGENT)
                .redirects(0)
                .try_proxy_from_env(false)
                .max_idle_connections(0)
                .timeout(Duration::from_secs(30))
                .build(),
        }
    }

    pub fn cookies(&self) -> Option<&str> {
        self.cookies.as_deref()
    }

    pub fn cancel_when(&mut self, cancelled: impl Fn() -> bool + Send + Sync + 'static) {
        self.cancelled = Some(Box::new(cancelled));
    }

    pub(crate) fn check_active(&self) -> crate::Result<()> {
        if self.cancelled.as_ref().is_some_and(|cancelled| cancelled()) {
            return Err(crate::Error::Other("Signed out".into()));
        }
        Ok(())
    }

    pub fn login(&mut self, user: &str, password: &mut String) -> Result<LoginStep, ApiError> {
        let mut credentials = Vec::with_capacity(3 * (user.len() + password.len()) + 1);
        append_urlencoded(&mut credentials, user);
        credentials.push(b':');
        append_urlencoded(&mut credentials, password);
        wipe_string(password);
        let mut basic = basic_header(&credentials);
        wipe(&mut credentials);

        self.cookies = None;
        self.image_urls.clear();
        let response = self.request("GET", "auth/user", None, Some(&basic));
        wipe_string(&mut basic);
        let (status, user) = response?;
        login_step(status, &user)
    }

    pub fn verify_two_factor(
        &mut self,
        kind: TwoFactorKind,
        code: &str,
    ) -> Result<LoginStep, ApiError> {
        if self.cookies().is_none() {
            return Err(ApiError::SignedOut);
        }
        let path = match kind {
            TwoFactorKind::Totp => "auth/twofactorauth/totp/verify",
            TwoFactorKind::EmailOtp => "auth/twofactorauth/emailotp/verify",
            TwoFactorKind::Otp => "auth/twofactorauth/otp/verify",
        };
        let body = serde_json::json!({ "code": code });
        let (status, response) =
            self.request("POST", path, Some(&body), None)
                .map_err(|error| match error {
                    ApiError::Http(status @ (400 | 403 | 422), _) => ApiError::Http(
                        status,
                        "two-factor code rejected. Enter a new code and try again.".into(),
                    ),
                    error => error,
                })?;
        if response.get("verified").and_then(Value::as_bool) == Some(false) {
            return Err(ApiError::Http(
                status,
                "two-factor code rejected. Enter a new code and try again.".into(),
            ));
        }
        self.current_user()
    }

    pub fn current_user(&mut self) -> Result<LoginStep, ApiError> {
        if self.cookies().is_none() {
            return Err(ApiError::SignedOut);
        }
        let (status, user) = self.request("GET", "auth/user", None, None)?;
        login_step(status, &user)
    }

    pub fn own_avatars(&mut self) -> Result<OwnAvatarList, ApiError> {
        let OwnAvatarPass {
            mut avatars,
            saw_duplicate,
            mut incomplete,
        } = self.own_avatar_pass("descending")?;
        if saw_duplicate {
            match self.own_avatar_pass("ascending") {
                Ok(pass) => {
                    let mut ids: HashSet<_> =
                        avatars.iter().map(|avatar| avatar.id.clone()).collect();
                    avatars.extend(
                        pass.avatars
                            .into_iter()
                            .filter(|avatar| ids.insert(avatar.id.clone())),
                    );
                    incomplete |= pass.incomplete;
                }
                Err(ApiError::SignedOut) => return Err(ApiError::SignedOut),
                Err(_) => incomplete = true,
            }
        }
        self.image_urls = avatars
            .iter()
            .flat_map(|avatar| [avatar.thumbnail_url.as_ref(), avatar.image_url.as_ref()])
            .flatten()
            .cloned()
            .collect();
        Ok(OwnAvatarList {
            avatars,
            incomplete,
        })
    }

    fn own_avatar_pass(&mut self, order: &str) -> Result<OwnAvatarPass, ApiError> {
        let mut avatars = Vec::new();
        let mut ids = HashSet::new();
        let mut repeated_pages = 0;
        let mut saw_duplicate = false;
        let mut incomplete = true;
        // This is the account's own list. Keep user=me on every page.
        for offset in (0usize..).step_by(PAGE_SIZE).take(MAX_OWN_AVATAR_PAGES) {
            if self.cookies().is_none() {
                return Err(ApiError::SignedOut);
            }
            let path = format!(
                "avatars?user=me&releaseStatus=all&n={PAGE_SIZE}&offset={offset}&sort=updated&order={order}"
            );
            let (status, json) = self.request("GET", &path, None, None)?;
            let page: Vec<ApiAvatar> = serde_json::from_value(json).map_err(|error| {
                ApiError::Http(status, format!("invalid own-avatar list: {error}"))
            })?;
            if page.len() > PAGE_SIZE || page.iter().any(|avatar| !valid_avatar_id(&avatar.id)) {
                return Err(ApiError::Http(status, "invalid own-avatar page".into()));
            }
            let page_len = page.len();
            let previous = avatars.len();
            avatars.extend(
                page.into_iter()
                    .filter(|avatar| ids.insert(avatar.id.clone())),
            );
            let added = avatars.len() - previous;
            saw_duplicate |= added < page_len;
            if page_len < PAGE_SIZE {
                incomplete = false;
                break;
            }
            if added == 0 {
                repeated_pages += 1;
                if repeated_pages == 2 {
                    break;
                }
            } else {
                repeated_pages = 0;
            }
        }
        Ok(OwnAvatarPass {
            avatars,
            saw_duplicate,
            incomplete,
        })
    }

    /// Admit a thumbnail URL from an owned database row for the current sync.
    pub(crate) fn allow_stored_thumbnail(&mut self, url: &str) {
        if self.allowed_image_target(url) {
            self.image_urls.insert(url.to_owned());
        }
    }

    pub fn image(&mut self, url: &str) -> Result<Vec<u8>, ApiError> {
        if !url.contains("://") {
            return Err(ApiError::NotAllowed("image URL".into()));
        }
        let response = self.request_response("GET", url, None, None)?;
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ApiError::Io("could not read the image".into()))?;
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err(ApiError::Io("image exceeds the size limit".into()));
        }
        Ok(bytes)
    }

    pub fn select_avatar(&mut self, id: &str) -> Result<(), ApiError> {
        if !valid_avatar_id(id) {
            return Err(ApiError::NotAllowed("avatar ID".into()));
        }
        if self.cookies().is_none() {
            return Err(ApiError::SignedOut);
        }
        self.request_response("PUT", &format!("avatars/{id}/select"), None, None)?;
        Ok(())
    }

    fn request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        basic: Option<&str>,
    ) -> Result<(u16, Value), ApiError> {
        let response = self.request_response(method, path, body, basic)?;
        let status = response.status();
        let bytes = crate::read_json_bytes(response.into_reader())
            .map_err(|_| ApiError::Io("could not read the response".into()))?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .map_err(|_| ApiError::Http(status, "invalid JSON response".into()))?
        };
        Ok((status, value))
    }

    fn request_response(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        basic: Option<&str>,
    ) -> Result<ureq::Response, ApiError> {
        let mut url = self
            .request_url(method, path)
            .ok_or_else(|| ApiError::NotAllowed("endpoint or base URL".into()))?;
        let image = path.contains("://");
        if image && self.cookies().is_none() {
            return Err(ApiError::SignedOut);
        }
        let body = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| ApiError::Io("could not encode the request".into()))?;

        let mut retried = false;
        let mut redirects = 0;
        loop {
            if let Some(last) = self.last_request {
                thread::sleep(REQUEST_INTERVAL.saturating_sub(last.elapsed()));
            }
            // Check after pacing, including on every retry, redirect and page.
            self.check_active().map_err(|_| ApiError::SignedOut)?;
            let mut request = self.agent.request(method, &url);
            // Live file-host URLs are served without the API session credentials.
            let use_session = self.base != API_BASE || url.starts_with(API_BASE);
            if use_session {
                if let Some(cookies) = &self.cookies {
                    request = request.set("Cookie", cookies);
                }
                if let Some(basic) = basic {
                    request = request.set("Authorization", basic);
                }
            }
            let response = match &body {
                Some(bytes) => request
                    .set("Content-Type", "application/json")
                    .send_bytes(bytes),
                None => request.call(),
            };
            self.last_request = Some(Instant::now());
            self.check_active().map_err(|_| ApiError::SignedOut)?;
            let response = match response {
                Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                Err(_) => return Err(ApiError::Io("request failed".into())),
            };
            tracing::debug!(method, status = response.status(), "VRChat response");
            match response.status() {
                401 if use_session => {
                    self.cookies = None;
                    self.image_urls.clear();
                    if let Some(store) = &self.store {
                        store.clear().map_err(|error| {
                            ApiError::Io(format!(
                            "session expired. Sign in again. Could not remove token.bin: {error}"
                        ))
                        })?;
                    }
                    return Err(ApiError::SignedOut);
                }
                429 if !retried => {
                    retried = true;
                    let delay = retry_delay(response.header("Retry-After"));
                    drop(response);
                    let start = Instant::now();
                    while start.elapsed() < delay {
                        self.check_active().map_err(|_| ApiError::SignedOut)?;
                        thread::sleep(
                            delay
                                .saturating_sub(start.elapsed())
                                .min(Duration::from_millis(200)),
                        );
                    }
                }
                429 => return Err(ApiError::RateLimited),
                status @ (301 | 302 | 303 | 307 | 308) if image => {
                    if redirects == MAX_IMAGE_REDIRECTS {
                        return Err(ApiError::Http(status, "too many image redirects".into()));
                    }
                    let location = response.header("Location").ok_or_else(|| {
                        ApiError::Http(status, "image redirect has no Location header".into())
                    })?;
                    url = self
                        .image_redirect_url(&url, location)
                        .ok_or_else(|| ApiError::NotAllowed("image redirect destination".into()))?;
                    redirects += 1;
                    retried = false;
                }
                status => {
                    if !image {
                        self.capture_cookies(&response);
                    }
                    return if (200..300).contains(&status) {
                        Ok(response)
                    } else {
                        // Error bodies can echo credentials, codes and cookies.
                        Err(ApiError::Http(status, "request rejected".into()))
                    };
                }
            }
        }
    }

    fn request_url(&self, method: &str, path: &str) -> Option<String> {
        let live = self.base == API_BASE;
        if !live && !is_loopback_base(&self.base) {
            return None;
        }
        if path.contains("://") {
            // Accept only URLs from the own list or owned database rows.
            // A fake base can fetch only same-origin loopback images.
            let image = method == "GET"
                && self.image_urls.contains(path)
                && self.allowed_image_target(path);
            return image.then(|| path.to_owned());
        }
        allowed(method, path).then(|| format!("{}/{}", self.base, path.trim_start_matches('/')))
    }

    fn allowed_image_target(&self, url: &str) -> bool {
        if self.base == API_BASE {
            url.starts_with("https://") && allowed("GET", url)
        } else {
            same_loopback_image(&self.base, url)
        }
    }

    fn image_redirect_url(&self, from: &str, location: &str) -> Option<String> {
        let (scheme, rest) = from.split_once("://")?;
        let (host, _) = rest.split_once('/')?;
        let target = if location.starts_with("//") {
            format!("{scheme}:{location}")
        } else if location.starts_with('/') {
            format!("{scheme}://{host}{location}")
        } else {
            location.to_owned()
        };
        self.allowed_image_target(&target).then_some(target)
    }

    fn capture_cookies(&mut self, response: &ureq::Response) {
        let mut cookies = COOKIE_NAMES.map(|name| {
            self.cookies()
                .into_iter()
                .flat_map(|header| header.split(';'))
                .filter_map(|pair| parse_cookie(pair.trim()))
                .find_map(|(key, value)| (key == name).then(|| value.to_owned()))
        });
        let mut changed = false;
        for header in response.all("Set-Cookie") {
            let mut parts = header.split(';');
            let Some((name, value)) = parts.next().and_then(parse_cookie) else {
                continue;
            };
            let index = usize::from(name == COOKIE_NAMES[1]);
            let expired = value.is_empty()
                || parts.any(|attribute| {
                    attribute
                        .trim()
                        .split_once('=')
                        .is_some_and(|(key, value)| {
                            key.eq_ignore_ascii_case("max-age")
                                && value.parse::<i64>().is_ok_and(|age| age <= 0)
                        })
                });
            cookies[index] = (!expired).then(|| value.to_owned());
            changed = true;
        }
        if changed {
            let header = COOKIE_NAMES
                .into_iter()
                .zip(cookies)
                .filter_map(|(name, value)| value.map(|value| format!("{name}={value}")))
                .collect::<Vec<_>>()
                .join("; ");
            self.cookies = (!header.is_empty()).then_some(header);
        }
    }
}

fn same_loopback_image(base: &str, url: &str) -> bool {
    let address = base.trim_start_matches("http://").split('/').next();
    let Some((host, path_and_query)) = url
        .strip_prefix("http://")
        .and_then(|url| url.split_once('/'))
    else {
        return false;
    };
    let path = path_and_query.split('?').next().unwrap_or_default();
    address == Some(host) && safe_target(url) && file_host_path(&format!("/{path}"))
}

pub struct Session {
    pub client: ApiClient,
    pub store: TokenStore,
}

impl Session {
    /// Start a session whose token can be persisted once the user has signed in.
    pub fn new(data_dir: &Path, base: &str) -> Self {
        Self::with_cookies(TokenStore::new(data_dir), base, None)
    }

    /// Load the saved session. The next API call checks whether it is still valid.
    pub fn resume(data_dir: &Path, base: &str) -> crate::Result<Option<Session>> {
        let store = TokenStore::new(data_dir);
        let Some(cookies) = store.load()? else {
            return Ok(None);
        };
        let session = Self::with_cookies(store, base, Some(cookies));
        if session.client.cookies().is_none() {
            session.store.clear()?;
            return Ok(None);
        }
        Ok(Some(session))
    }

    pub fn persist(&self) -> crate::Result<()> {
        self.client.check_active()?;
        if let Some(cookies) = self.client.cookies() {
            self.store.save(cookies)?;
        }
        Ok(())
    }

    pub fn sign_out(self) -> crate::Result<()> {
        self.store.clear()
    }

    fn with_cookies(store: TokenStore, base: &str, cookies: Option<String>) -> Self {
        let mut client = ApiClient::new(base, cookies);
        client.store = Some(store.clone());
        Self { client, store }
    }
}

fn login_step(status: u16, user: &Value) -> Result<LoginStep, ApiError> {
    if let Some(methods) = user.get("requiresTwoFactorAuth").and_then(Value::as_array) {
        let kinds: Vec<_> = methods
            .iter()
            .filter_map(|method| match method.as_str()? {
                "totp" => Some(TwoFactorKind::Totp),
                "emailOtp" => Some(TwoFactorKind::EmailOtp),
                "otp" => Some(TwoFactorKind::Otp),
                _ => None,
            })
            .collect();
        if !kinds.is_empty() {
            return Ok(LoginStep::NeedsTwoFactor(kinds));
        }
        return Err(ApiError::Http(
            status,
            "unsupported two-factor method".into(),
        ));
    }
    let display_name = user.get("displayName").and_then(Value::as_str);
    let user_id = user.get("id").and_then(Value::as_str);
    match (display_name, user_id) {
        (Some(display_name), Some(user_id)) => Ok(LoginStep::SignedIn {
            display_name: display_name.into(),
            user_id: user_id.into(),
        }),
        _ => Err(ApiError::Http(
            status,
            "invalid current user response".into(),
        )),
    }
}

fn append_urlencoded(out: &mut Vec<u8>, text: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte);
        } else {
            out.extend([
                b'%',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 0xf)],
            ]);
        }
    }
}

fn basic_header(credentials: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut header = String::with_capacity(6 + credentials.len().div_ceil(3) * 4);
    header.push_str("Basic ");
    for chunk in credentials.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        let groups = [
            first >> 2,
            (first & 3) << 4 | second >> 4,
            (second & 15) << 2 | third >> 6,
            third & 63,
        ];
        for (i, group) in groups.into_iter().enumerate() {
            header.push(if i <= chunk.len() {
                char::from(ALPHABET[usize::from(group)])
            } else {
                '='
            });
        }
    }
    header
}

fn wipe_string(secret: &mut String) {
    // Zero is valid UTF-8. Also clear any bytes left by edits to the String.
    let bytes = unsafe { secret.as_mut_vec() };
    wipe(bytes);
    for byte in bytes.spare_capacity_mut() {
        unsafe { std::ptr::write_volatile(byte, std::mem::MaybeUninit::new(0)) };
    }
    secret.clear();
}

fn parse_cookie(pair: &str) -> Option<(&str, &str)> {
    let (name, value) = pair.split_once('=')?;
    (COOKIE_NAMES.contains(&name)
        && value.bytes().all(
            |byte| matches!(byte, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e),
        ))
    .then_some((name, value))
}

fn retry_delay(header: Option<&str>) -> Duration {
    header
        .and_then(|value| {
            value.parse().ok().map(Duration::from_secs).or_else(|| {
                let date = DateTime::parse_from_rfc2822(value).ok()?;
                Some(
                    (date.with_timezone(&Utc) - Utc::now())
                        .to_std()
                        .unwrap_or_default(),
                )
            })
        })
        .unwrap_or(Duration::from_secs(60))
}

#[cfg(test)]
#[path = "../tests/support/client_requests.rs"]
mod client_requests;
