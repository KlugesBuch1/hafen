use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use tokio::{task::spawn_blocking, time::sleep};

const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub struct Auth {
    path: PathBuf,
    /// Only other devices need the password, without one they can't log in.
    hash: Mutex<Option<String>>,
    /// A restart logs everyone out.
    sessions: Mutex<HashMap<String, Session>>,
    attempt: tokio::sync::Mutex<()>,
}

struct Session {
    created: Instant,
    /// Belongs to the window on this PC.
    local: bool,
}

impl Session {
    fn is_valid(&self) -> bool {
        self.local || self.created.elapsed() < MAX_AGE
    }
}

impl Auth {
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let hash = match fs::read_to_string(&path) {
            Ok(hash) => Some(hash.trim().to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        if let Some(hash) = &hash {
            PasswordHash::new(hash).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(Self {
            path,
            hash: Mutex::new(hash),
            sessions: Mutex::default(),
            attempt: Default::default(),
        })
    }

    /// Stores a new password and logs out all other devices.
    fn set_password(&self, password: &str) -> Result<(), String> {
        if password.chars().count() < 8 {
            return Err("use at least 8 characters".into());
        }
        let hash = Argon2::default()
            .hash_password(password.as_bytes())
            .map_err(|e| e.to_string())?;
        let hash = hash.to_string();
        fs::write(&self.path, &hash).map_err(|e| format!("{}: {e}", self.path.display()))?;
        *self.hash.lock().unwrap() = Some(hash);
        self.sessions
            .lock()
            .unwrap()
            .retain(|_, session| session.local);
        Ok(())
    }

    pub fn has_password(&self) -> bool {
        self.hash.lock().unwrap().is_some()
    }

    async fn verify(&self, password: String) -> bool {
        // one attempt at a time, and a wrong one costs a second
        let _attempt = self.attempt.lock().await;
        let hash = self.hash.lock().unwrap().clone();
        let check = move || {
            let hash = hash
                .as_deref()
                .and_then(|hash| PasswordHash::new(hash).ok());
            hash.is_some_and(|hash| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &hash)
                    .is_ok()
            })
        };
        let ok = spawn_blocking(check).await.unwrap_or(false);
        if !ok {
            sleep(Duration::from_secs(1)).await;
        }
        ok
    }

    pub fn create_session(&self, local: bool) -> String {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).expect("no random numbers");
        let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, session| session.is_valid());
        sessions.insert(
            token.clone(),
            Session {
                created: Instant::now(),
                local,
            },
        );
        token
    }

    /// None without a valid session, otherwise whether it is the local one.
    fn session(&self, headers: &HeaderMap) -> Option<bool> {
        let sessions = self.sessions.lock().unwrap();
        let session = sessions.get(session_cookie(headers)?)?;
        session.is_valid().then_some(session.local)
    }
}

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    cookies
        .split(';')
        .find_map(|cookie| cookie.trim().strip_prefix("hafen_session="))
}

fn set_cookie(headers: &HeaderMap, token: &str, max_age: u64) -> [(header::HeaderName, String); 1] {
    // set by tailscale serve, plain http is only used on 127.0.0.1
    let https = headers
        .get("x-forwarded-proto")
        .is_some_and(|proto| proto == "https");
    let secure = if https { "; Secure" } else { "" };
    let cookie = format!(
        "hafen_session={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    );
    [(header::SET_COOKIE, cookie)]
}

/// Apps served on other ports of the same machine count as same-site, so the cookie alone is not enough.
fn is_same_origin(headers: &HeaderMap) -> bool {
    let get = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let origin = get(header::ORIGIN).and_then(|origin| origin.split_once("://"));
    origin.is_some_and(|(_, host)| Some(host) == get(header::HOST))
}

#[derive(Deserialize)]
pub struct Login {
    password: String,
}

pub async fn login(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(login): Json<Login>,
) -> Response {
    if !auth.has_password() {
        let error = "set a password in Hafen on the PC first";
        return (StatusCode::FORBIDDEN, error).into_response();
    }
    if !auth.verify(login.password).await {
        return (StatusCode::FORBIDDEN, "wrong password").into_response();
    }
    set_cookie(&headers, &auth.create_session(false), MAX_AGE.as_secs()).into_response()
}

pub async fn set_password(
    State(auth): State<Arc<Auth>>,
    Json(login): Json<Login>,
) -> Result<(), (StatusCode, String)> {
    let set = spawn_blocking(move || auth.set_password(&login.password)).await;
    set.unwrap_or_else(|e| Err(e.to_string()))
        .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))
}

pub async fn logout(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(token) = session_cookie(&headers) {
        auth.sessions.lock().unwrap().remove(token);
    }
    set_cookie(&headers, "", 0)
}

/// Whether a request comes from the window on this PC.
#[derive(Clone, Copy)]
pub struct IsLocal(pub bool);

pub async fn guard(State(auth): State<Arc<Auth>>, mut request: Request, next: Next) -> Response {
    let (method, path) = (request.method(), request.uri().path().to_string());
    if method != Method::GET && method != Method::HEAD && !is_same_origin(request.headers()) {
        return (StatusCode::FORBIDDEN, "request from another origin").into_response();
    }
    if !["/", "/api/login", "/api/show"].contains(&path.as_str()) {
        match auth.session(request.headers()) {
            None => return (StatusCode::UNAUTHORIZED, "not logged in").into_response(),
            Some(false) if path.starts_with("/api/local/") => {
                return (StatusCode::FORBIDDEN, "only possible on the PC itself").into_response();
            }
            Some(local) => {
                request.extensions_mut().insert(IsLocal(local));
            }
        }
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "frame-ancestors 'none'".parse().unwrap(),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| (name.clone(), value.parse().unwrap()))
            .collect()
    }

    #[test]
    fn only_accepts_its_own_origin() {
        let host = (header::HOST, "pc.ts.net");
        for (origin, expected) in [
            ("https://pc.ts.net", true),
            ("https://pc.ts.net:8443", false),
            ("https://evil.example", false),
            ("https://pc.ts.net.evil.example", false),
            ("null", false),
        ] {
            assert_eq!(
                is_same_origin(&headers(&[host.clone(), (header::ORIGIN, origin)])),
                expected,
                "{origin}"
            );
        }
        assert!(!is_same_origin(&headers(&[host])));
    }

    #[test]
    fn sessions_and_password() {
        let path = std::env::temp_dir().join(format!("hafen-password-{}", std::process::id()));
        let auth = Auth::load(path.clone()).unwrap();
        let cookie = |local| {
            headers(&[(
                header::COOKIE,
                &format!("a=1; hafen_session={}", auth.create_session(local)),
            )])
        };
        let (window, phone) = (cookie(true), cookie(false));
        assert_eq!(auth.session(&window), Some(true));
        assert_eq!(auth.session(&phone), Some(false));
        assert_eq!(
            auth.session(&headers(&[(header::COOKIE, "hafen_session=")])),
            None
        );
        assert_eq!(auth.session(&HeaderMap::new()), None);

        assert!(!auth.has_password());
        assert!(auth.set_password("short").is_err());
        auth.set_password("long enough").unwrap();
        assert_eq!(auth.session(&phone), None);
        assert_eq!(auth.session(&window), Some(true));
        assert!(Auth::load(path.clone()).unwrap().has_password());
        fs::remove_file(path).unwrap();
    }
}
