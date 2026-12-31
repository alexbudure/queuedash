//! HTTP surface and interoperable v1 cookies. TLS termination is owned by the host.
use crate::{Dashboard, Error, Result, UI_VERSION, rpc};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD as URL},
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use subtle::ConstantTimeEq;

/// Per-request CSP nonce. Add as an extension from your CSP middleware.
#[derive(Clone)]
pub struct Nonce(pub String);

#[derive(Clone)]
enum Mode {
    Public,
    Basic([u8; 32]),
    Session {
        credentials: [u8; 32],
        key: [u8; 32],
        ttl: u64,
        secure: Option<bool>,
    },
}
#[derive(Clone)]
pub struct Auth(Mode);
fn digest(user: &str, password: &str) -> Result<[u8; 32]> {
    if user.is_empty() || password.is_empty() || user.contains(':') {
        return Err(Error::bad("A valid username and password are required"));
    }
    Ok(Sha256::digest(format!("{user}:{password}")).into())
}
impl Auth {
    /// Only for trusted deployments with a separate access control layer.
    pub fn public() -> Self {
        Self(Mode::Public)
    }
    pub fn basic(username: &str, password: &str) -> Result<Self> {
        Ok(Self(Mode::Basic(digest(username, password)?)))
    }
    /// Use a shared secret across instances. None generates a secret for this router.
    pub fn session(username: &str, password: &str, secret: Option<&str>) -> Result<Self> {
        let credentials = digest(username, password)?;
        let random = rand::random::<[u8; 32]>();
        let secret = secret
            .filter(|s| !s.is_empty())
            .map(str::as_bytes)
            .unwrap_or(&random);
        let key = Sha256::new()
            .chain_update(b"queuedash-session-v1\0")
            .chain_update(secret)
            .chain_update([0])
            .chain_update(username)
            .chain_update([0])
            .chain_update(password)
            .finalize()
            .into();
        Ok(Self(Mode::Session {
            credentials,
            key,
            ttl: 43200,
            secure: None,
        }))
    }
    pub fn secure(mut self, value: bool) -> Self {
        if let Mode::Session { secure, .. } = &mut self.0 {
            *secure = Some(value)
        }
        self
    }
    pub fn ttl_seconds(mut self, value: u64) -> Self {
        if let Mode::Session { ttl, .. } = &mut self.0 {
            *ttl = value.clamp(60, 2592000)
        }
        self
    }
}
fn basic(h: &HeaderMap, expected: &[u8; 32]) -> bool {
    let mut parts = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split_ascii_whitespace();
    let (Some(scheme), Some(token), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return false;
    }
    let Ok(decoded) = STANDARD
        .decode(token)
        .or_else(|_| STANDARD_NO_PAD.decode(token))
    else {
        return false;
    };
    bool::from(Sha256::digest(decoded).as_slice().ct_eq(expected))
}
fn mac(key: &[u8; 32], payload: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts a 32-byte key");
    mac.update(payload.as_bytes());
    mac
}
fn cookie(h: &HeaderMap) -> Option<&str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(';'))
        .find_map(|pair| {
            let (name, v) = pair.split_once('=')?;
            (name.trim() == "queuedash_session").then(|| v.trim())
        })
}
fn valid(token: Option<&str>, key: &[u8; 32], now: i64) -> bool {
    let Some((body, sig)) = token.and_then(|t| t.split_once('.')) else {
        return false;
    };
    let Ok(sig) = URL.decode(sig) else {
        return false;
    };
    if mac(key, body).verify_slice(&sig).is_err() {
        return false;
    }
    let Some(data) = URL
        .decode(body)
        .ok()
        .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
    else {
        return false;
    };
    data["version"] == "v1" && data["expiresAt"].as_i64().is_some_and(|t| t > now)
}
fn token(key: &[u8; 32], ttl: u64, now: i64) -> String {
    let data = json!({"expiresAt":now+1000*ttl as i64,"nonce":URL.encode(rand::random::<[u8;16]>()),"version":"v1"});
    let body = URL.encode(data.to_string());
    format!(
        "{body}.{}",
        URL.encode(mac(key, &body).finalize().into_bytes())
    )
}
fn reply(status: StatusCode, text: &'static str) -> Response {
    let mut r = if text.is_empty() {
        status.into_response()
    } else {
        (status, text).into_response()
    };
    r.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    r
}
fn expired_or_new(base: &str, token: &str, ttl: u64, secure: bool) -> Response {
    let path = if base.is_empty() { "/" } else { base };
    let suffix = if secure { "; Secure" } else { "" };
    let cookie = format!(
        "queuedash_session={token}; Path={path}; HttpOnly; SameSite=Strict; Max-Age={ttl}{suffix}"
    );
    let mut r = reply(StatusCode::NO_CONTENT, "");
    r.headers_mut().insert(
        header::SET_COOKIE,
        cookie.parse().expect("validated cookie fields"),
    );
    r
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#039;")
}
fn shell(d: &Dashboard, nonce: Option<&Nonce>) -> Response {
    let mut state = json!({"apiUrl":format!("{}/trpc",d.base),"basename":d.base});
    if matches!(d.auth.0, Mode::Session { .. }) {
        state["auth"] = json!({"baseUrl":format!("{}/auth",d.base)});
    }
    if !d.ui.is_null() {
        state["ui"] = d.ui.clone();
    }
    let initial = state
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let assets = escape(&d.assets);
    let nonce = nonce
        .filter(|n| !n.0.is_empty())
        .map(|n| format!(" nonce=\"{}\"", escape(&n.0)))
        .unwrap_or_default();
    let brand = |k: &str, default: &str| {
        escape(
            d.ui["branding"][k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default),
        )
    };
    let title = brand("name", "Queuedash");
    let icon = brand("faviconUrl", include_str!("favicon.txt").trim());
    Html(format!(r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="UTF-8"><meta name="viewport" content="width=device-width, initial-scale=1.0">
<style{nonce}>html,body{{margin:0;min-height:100%}}#root{{min-height:100vh}}</style>
<link rel="icon" href="{icon}"><title>{title}</title></head>
<body><div id="root"></div>
<script{nonce}>window.__INITIAL_STATE__ = {initial};</script>
<link data-queuedash-styles rel="stylesheet" href="{assets}/@queuedash/ui@{UI_VERSION}/dist/styles.css"{nonce}>
<script type="module" src="{assets}/@queuedash/client@{UI_VERSION}/dist/main.mjs"{nonce}></script>
</body></html>"#)).into_response()
}
pub(crate) async fn serve(State(d): State<Arc<Dashboard>>, request: Request) -> Response {
    let head = request.method() == Method::HEAD;
    let mut response = handle(d, request).await;
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}
async fn handle(d: Arc<Dashboard>, request: Request) -> Response {
    let h = request.headers();
    let deny = || reply(StatusCode::UNAUTHORIZED, "Authentication required");
    let missing = || reply(StatusCode::NOT_FOUND, "Not found");
    if let Mode::Basic(expected) = &d.auth.0
        && !basic(h, expected)
    {
        let mut r = deny();
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            "Basic realm=\"Queuedash\", charset=\"UTF-8\""
                .parse()
                .unwrap(),
        );
        return r;
    }
    let path = request.uri().path().strip_prefix(&d.base).unwrap_or("");
    let method = request.method();
    let read = matches!(*method, Method::GET | Method::HEAD);
    let now = Utc::now().timestamp_millis();
    if path == "/auth" || path.starts_with("/auth/") {
        let Mode::Session {
            credentials,
            key,
            ttl,
            secure,
        } = &d.auth.0
        else {
            return missing();
        };
        return match path {
            "/auth/session" if read => {
                if valid(cookie(h), key, now) {
                    reply(StatusCode::NO_CONTENT, "")
                } else {
                    deny()
                }
            }
            "/auth/login" if method == Method::POST => {
                if !basic(h, credentials) {
                    return deny();
                }
                let secure = secure.unwrap_or(request.uri().scheme_str() == Some("https"));
                expired_or_new(&d.base, &token(key, *ttl, now), *ttl, secure)
            }
            "/auth/logout" if method == Method::POST => expired_or_new(&d.base, "", 0, false),
            _ => missing(),
        };
    }
    if path == "/trpc" || path.starts_with("/trpc/") {
        if let Mode::Session { key, .. } = &d.auth.0
            && !valid(cookie(h), key, now)
        {
            return deny();
        }
        if method == Method::POST
            && !h
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| {
                    s.split(';')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .eq_ignore_ascii_case("application/json")
                })
        {
            return reply(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            );
        }
        let procedures = path
            .trim_start_matches('/')
            .strip_prefix("trpc")
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_owned();
        let mut r = rpc::serve(d, procedures, request).await;
        r.headers_mut()
            .insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
        return r;
    }
    if read {
        shell(&d, request.extensions().get::<Nonce>())
    } else {
        missing()
    }
}
