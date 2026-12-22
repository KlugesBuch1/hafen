use std::{
    collections::HashMap,
    fs,
    path::Path,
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
    hash: String,
    /// Session token and when it was created. A restart logs everyone out.
    sessions: Mutex<HashMap<String, Instant>>,
    attempt: tokio::sync::Mutex<()>,
}

/// Asks for a new password and stores its hash.
pub fn set_password(path: &Path) -> Result<(), String> {
    let ask = |prompt| rpassword::prompt_password(prompt).map_err(|e| e.to_string());
    let password = ask("New password: ")?;
    if password.chars().count() < 8 {
        return Err("use at least 8 characters".into());
    }
    if password != ask("Repeat it: ")? {
        return Err("the passwords don't match".into());
    }
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| e.to_string())?;
    fs::write(path, hash.to_string()).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("saved to {}, restart hafen to use it", path.display());
    Ok(())
}

impl Auth {
    pub fn load(path: &Path) -> Result<Self, String> {
        let hash = fs::read_to_string(path).map_err(|e| {
            format!(
                "{}: {e}\nset a password first with: hafen password",
                path.display()
            )
        })?;
        let hash = hash.trim().to_string();
        PasswordHash::new(&hash).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self {
            hash,
            sessions: Mutex::default(),
            attempt: Default::default(),
        })
    }

    async fn verify(self: &Arc<Self>, password: String) -> bool {
        // one attempt at a time, and a wrong one costs a second
        let _attempt = self.attempt.lock().await;
        let auth = self.clone();
        let check = move || {
            let hash = PasswordHash::new(&auth.hash).unwrap();
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        };
        let ok = spawn_blocking(check).await.unwrap_or(false);
        if !ok {
            sleep(Duration::from_secs(1)).await;
        }
        ok
    }

    fn create_session(&self) -> String {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).expect("no random numbers");
        let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, created| created.elapsed() < MAX_AGE);
        sessions.insert(token.clone(), Instant::now());
        token
    }

    fn is_logged_in(&self, headers: &HeaderMap) -> bool {
        let sessions = self.sessions.lock().unwrap();
        session_cookie(headers)
            .and_then(|token| sessions.get(token))
            .is_some_and(|created| created.elapsed() < MAX_AGE)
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
    if !auth.verify(login.password).await {
        return (StatusCode::FORBIDDEN, "wrong password").into_response();
    }
    set_cookie(&headers, &auth.create_session(), MAX_AGE.as_secs()).into_response()
}

pub async fn logout(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(token) = session_cookie(&headers) {
        auth.sessions.lock().unwrap().remove(token);
    }
    set_cookie(&headers, "", 0)
}

pub async fn guard(State(auth): State<Arc<Auth>>, request: Request, next: Next) -> Response {
    let (method, path) = (request.method(), request.uri().path());
    if method != Method::GET && method != Method::HEAD && !is_same_origin(request.headers()) {
        return (StatusCode::FORBIDDEN, "request from another origin").into_response();
    }
    if !["/", "/api/login"].contains(&path) && !auth.is_logged_in(request.headers()) {
        return (StatusCode::UNAUTHORIZED, "not logged in").into_response();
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
    fn sessions_need_a_known_token() {
        let auth = Auth {
            hash: String::new(),
            sessions: Mutex::default(),
            attempt: Default::default(),
        };
        let cookie = format!("other=1; hafen_session={}", auth.create_session());
        assert!(auth.is_logged_in(&headers(&[(header::COOKIE, &cookie)])));
        assert!(!auth.is_logged_in(&headers(&[(header::COOKIE, "hafen_session=")])));
        assert!(!auth.is_logged_in(&HeaderMap::new()));
    }
}
