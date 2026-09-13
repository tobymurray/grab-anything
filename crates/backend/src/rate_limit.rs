//! Per-client rate limiting.
//!
//! A deliberately small fixed-window limiter: one counter per client key per
//! window. It exists to turn "unbounded" into "bounded" for the unauthenticated
//! surface (`POST /api/lists`, bootstrap token minting, WebSocket upgrades) and
//! to put a ceiling on authenticated request rates. It is not a substitute for
//! a reverse proxy's limiter in front of a public deployment, but it means the
//! process defends itself even when there is none.
//!
//! Client identity is the peer IP address, or — only when the operator has
//! said the process is behind a trusted proxy — the first address in
//! `X-Forwarded-For`. Trusting that header from arbitrary clients would let
//! them pick their own bucket, so it is opt-in (`TRUST_PROXY_HEADERS=on`).

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, MatchedPath, Request, State},
    http::{HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

/// Fixed-window counter keyed by client.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<Buckets>>,
    /// Maximum requests per window. `0` disables the limiter.
    limit: u32,
    window: Duration,
}

struct Buckets {
    map: HashMap<String, (Instant, u32)>,
    last_sweep: Instant,
}

/// Keep memory bounded: sweep expired buckets when the map grows past this.
const SWEEP_THRESHOLD: usize = 10_000;

impl RateLimiter {
    pub fn new(limit: u32, window: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Buckets {
                map: HashMap::new(),
                last_sweep: Instant::now(),
            })),
            limit,
            window,
        }
    }

    /// Per-minute convenience constructor.
    pub fn per_minute(limit: u32) -> Self {
        Self::new(limit, Duration::from_secs(60))
    }

    pub fn is_disabled(&self) -> bool {
        self.limit == 0
    }

    /// Record one request for `key`. `Ok(())` if it is within the limit,
    /// otherwise `Err(retry_after)`.
    pub fn check(&self, key: &str) -> Result<(), Duration> {
        self.check_at(key, Instant::now())
    }

    /// Same as [`check`](Self::check) with an explicit clock, for tests.
    pub fn check_at(&self, key: &str, now: Instant) -> Result<(), Duration> {
        if self.limit == 0 {
            return Ok(());
        }
        let mut buckets = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if buckets.map.len() > SWEEP_THRESHOLD && now.duration_since(buckets.last_sweep) > self.window {
            let window = self.window;
            buckets.map.retain(|_, (start, _)| now.duration_since(*start) < window);
            buckets.last_sweep = now;
        }

        let entry = buckets.map.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) >= self.window {
            *entry = (now, 0);
        }
        if entry.1 >= self.limit {
            let retry_after = self.window.saturating_sub(now.duration_since(entry.0));
            return Err(retry_after.max(Duration::from_secs(1)));
        }
        entry.1 += 1;
        Ok(())
    }
}

/// The set of limiters the middleware chooses from, plus the proxy-trust flag.
#[derive(Clone)]
pub struct RateLimits {
    /// Applies to every `/api/*` request that is not in the unauthenticated class.
    pub general: RateLimiter,
    /// Applies to the unauthenticated surface: list creation, bootstrap token
    /// minting, WebSocket upgrades.
    pub unauthenticated: RateLimiter,
    /// Trust `X-Forwarded-For` for the client key.
    pub trust_proxy_headers: bool,
}

impl RateLimits {
    /// Everything disabled — for tests and for operators who front the process
    /// with their own limiter.
    pub fn disabled() -> Self {
        Self {
            general: RateLimiter::per_minute(0),
            unauthenticated: RateLimiter::per_minute(0),
            trust_proxy_headers: false,
        }
    }
}

/// Is this (method, matched route) part of the unauthenticated surface?
pub fn is_unauthenticated_route(method: &Method, matched: &str) -> bool {
    matches!(
        (method, matched),
        (&Method::POST, "/api/lists") | (&Method::POST, "/api/lists/{list_id}/tokens") | (&Method::GET, "/api/ws")
    )
}

/// Derive the client key from the request.
pub fn client_key(headers: &HeaderMap, peer: Option<SocketAddr>, trust_proxy_headers: bool) -> String {
    if trust_proxy_headers
        && let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = xff.split(',').next()
        && let Ok(ip) = first.trim().parse::<IpAddr>()
    {
        return ip.to_string();
    }
    match peer {
        Some(addr) => addr.ip().to_string(),
        None => "unknown".to_string(),
    }
}

/// Axum middleware: pick the limiter by route class and enforce it.
pub async fn limit(State(limits): State<RateLimits>, req: Request, next: Next) -> Response {
    let matched = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string())
        .unwrap_or_else(|| req.uri().path().to_string());
    let limiter = if is_unauthenticated_route(req.method(), &matched) {
        &limits.unauthenticated
    } else {
        &limits.general
    };
    if limiter.is_disabled() {
        return next.run(req).await;
    }

    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let key = client_key(req.headers(), peer, limits.trust_proxy_headers);

    match limiter.check(&key) {
        Ok(()) => next.run(req).await,
        Err(retry_after) => {
            tracing::warn!(client = %key, route = %matched, "Rate limit exceeded");
            (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", retry_after.as_secs().to_string())],
                "Too many requests",
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_up_to_limit_then_rejects_within_window() {
        let l = RateLimiter::new(3, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(l.check_at("a", t0).is_ok());
        assert!(l.check_at("a", t0).is_ok());
        assert!(l.check_at("a", t0).is_ok());
        let err = l.check_at("a", t0 + Duration::from_secs(10)).unwrap_err();
        assert!(err <= Duration::from_secs(60) && err >= Duration::from_secs(1));
    }

    #[test]
    fn keys_are_independent() {
        let l = RateLimiter::new(1, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(l.check_at("a", t0).is_ok());
        assert!(l.check_at("b", t0).is_ok());
        assert!(l.check_at("a", t0).is_err());
    }

    #[test]
    fn window_resets() {
        let l = RateLimiter::new(1, Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(l.check_at("a", t0).is_ok());
        assert!(l.check_at("a", t0 + Duration::from_secs(59)).is_err());
        assert!(l.check_at("a", t0 + Duration::from_secs(60)).is_ok());
    }

    #[test]
    fn zero_limit_disables() {
        let l = RateLimiter::new(0, Duration::from_secs(60));
        assert!(l.is_disabled());
        for _ in 0..1000 {
            assert!(l.check("a").is_ok());
        }
    }

    #[test]
    fn sweep_bounds_memory() {
        let l = RateLimiter::new(5, Duration::from_secs(1));
        let t0 = Instant::now();
        for i in 0..(SWEEP_THRESHOLD + 10) {
            l.check_at(&format!("k{i}"), t0).unwrap();
        }
        // After the window passes, the next check sweeps the expired entries.
        l.check_at("fresh", t0 + Duration::from_secs(2)).unwrap();
        let len = l.inner.lock().unwrap().map.len();
        assert!(len < SWEEP_THRESHOLD, "expected sweep, map has {len} entries");
    }

    #[test]
    fn client_key_prefers_forwarded_only_when_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.9, 10.0.0.1".parse().unwrap());
        let peer: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        assert_eq!(client_key(&headers, Some(peer), true), "203.0.113.9");
        assert_eq!(client_key(&headers, Some(peer), false), "127.0.0.1");
        assert_eq!(client_key(&HeaderMap::new(), None, true), "unknown");
        // Garbage in the header falls back to the peer.
        headers.insert("x-forwarded-for", "not-an-ip".parse().unwrap());
        assert_eq!(client_key(&headers, Some(peer), true), "127.0.0.1");
    }

    #[test]
    fn route_classification() {
        assert!(is_unauthenticated_route(&Method::POST, "/api/lists"));
        assert!(is_unauthenticated_route(&Method::POST, "/api/lists/{list_id}/tokens"));
        assert!(is_unauthenticated_route(&Method::GET, "/api/ws"));
        assert!(!is_unauthenticated_route(&Method::GET, "/api/lists"));
        assert!(!is_unauthenticated_route(&Method::POST, "/api/sync"));
        assert!(!is_unauthenticated_route(
            &Method::POST,
            "/api/lists/{list_id}/tokens/authorized"
        ));
    }
}
