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

/// Fixed-window request counter keyed by client.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<Buckets>>,
    limit: u32,
    window: Duration,
}

struct Buckets {
    map: HashMap<String, (Instant, u32)>,
    last_sweep: Instant,
}

const SWEEP_THRESHOLD: usize = 10_000;

impl Buckets {
    fn sweep_expired(&mut self, now: Instant, window: Duration) {
        self.map.retain(|_, (start, _)| now.duration_since(*start) < window);
        self.last_sweep = now;
    }
}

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

    pub fn per_minute(limit: u32) -> Self {
        Self::new(limit, Duration::from_secs(60))
    }

    pub fn is_disabled(&self) -> bool {
        self.limit == 0
    }

    /// Returns `Err(retry_after)` once `key` has used up the current window's limit.
    pub fn check(&self, key: &str) -> Result<(), Duration> {
        self.check_at(key, Instant::now())
    }

    pub fn check_at(&self, key: &str, now: Instant) -> Result<(), Duration> {
        if self.is_disabled() {
            return Ok(());
        }
        let mut buckets = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if buckets.map.len() > SWEEP_THRESHOLD && now.duration_since(buckets.last_sweep) > self.window {
            buckets.sweep_expired(now, self.window);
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

/// Caps how many connections one client may hold open at once; 0 disables.
#[derive(Clone)]
pub struct ConnectionLimiter {
    open: Arc<Mutex<HashMap<String, u32>>>,
    max: u32,
}

/// One open connection; dropping it frees the slot.
pub struct ConnectionSlot {
    open: Arc<Mutex<HashMap<String, u32>>>,
    key: String,
}

impl ConnectionLimiter {
    pub fn new(max: u32) -> Self {
        Self {
            open: Arc::default(),
            max,
        }
    }

    /// Returns `None` if `key` already holds the maximum number of connections.
    pub fn acquire(&self, key: &str) -> Option<ConnectionSlot> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let count = open.entry(key.to_string()).or_insert(0);
        if self.max != 0 && *count >= self.max {
            return None;
        }
        *count += 1;
        Some(ConnectionSlot {
            open: self.open.clone(),
            key: key.to_string(),
        })
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = open.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.key);
            }
        }
    }
}

#[derive(Clone)]
pub struct RateLimits {
    pub general: RateLimiter,
    pub unauthenticated: RateLimiter,
    pub ws_connections: ConnectionLimiter,
    pub trust_proxy_headers: bool,
}

impl RateLimits {
    pub fn disabled() -> Self {
        Self {
            general: RateLimiter::per_minute(0),
            unauthenticated: RateLimiter::per_minute(0),
            ws_connections: ConnectionLimiter::new(0),
            trust_proxy_headers: false,
        }
    }
}

pub fn is_unauthenticated_route(method: &Method, matched: &str) -> bool {
    matches!(
        (method, matched),
        (&Method::POST, "/api/lists") | (&Method::GET, "/api/ws")
    )
}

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

pub async fn limit(State(limits): State<RateLimits>, mut req: Request, next: Next) -> Response {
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

    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let key = client_key(req.headers(), peer, limits.trust_proxy_headers);

    match limiter.check(&key) {
        Ok(()) => {
            if matched == "/api/ws" {
                let Some(slot) = limits.ws_connections.acquire(&key) else {
                    tracing::warn!(client = %key, "Too many open WebSocket connections");
                    return too_many_requests(Duration::from_secs(60), "Too many open connections");
                };
                req.extensions_mut().insert(Arc::new(slot));
            }
            next.run(req).await
        }
        Err(retry_after) => {
            tracing::warn!(client = %key, route = %matched, "Rate limit exceeded");
            too_many_requests(retry_after, "Too many requests")
        }
    }
}

fn too_many_requests(retry_after: Duration, message: &'static str) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [("retry-after", retry_after.as_secs().to_string())],
        message,
    )
        .into_response()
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
    fn first_check_after_window_sweeps_expired_buckets() {
        let l = RateLimiter::new(5, Duration::from_secs(1));
        let t0 = Instant::now();
        for i in 0..(SWEEP_THRESHOLD + 10) {
            l.check_at(&format!("k{i}"), t0).unwrap();
        }
        l.check_at("fresh", t0 + Duration::from_secs(2)).unwrap();
        let len = l.inner.lock().unwrap().map.len();
        assert!(len < SWEEP_THRESHOLD, "expected sweep, map has {len} entries");
    }

    #[test]
    fn connection_slots_are_per_client_and_freed_on_drop() {
        let l = ConnectionLimiter::new(2);
        let a1 = l.acquire("a").unwrap();
        let _a2 = l.acquire("a").unwrap();
        assert!(l.acquire("a").is_none());
        let b = l.acquire("b").unwrap();
        drop(a1);
        assert!(l.acquire("a").is_some());
        drop(b);
        assert!(
            !l.open.lock().unwrap().contains_key("b"),
            "an idle client leaves no entry"
        );
    }

    #[test]
    fn client_key_prefers_forwarded_only_when_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.9, 10.0.0.1".parse().unwrap());
        let peer: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        assert_eq!(client_key(&headers, Some(peer), true), "203.0.113.9");
        assert_eq!(client_key(&headers, Some(peer), false), "127.0.0.1");
        assert_eq!(client_key(&HeaderMap::new(), None, true), "unknown");
    }

    #[test]
    fn client_key_falls_back_to_peer_when_forwarded_is_not_an_ip() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "not-an-ip".parse().unwrap());
        let peer: SocketAddr = "127.0.0.1:5555".parse().unwrap();
        assert_eq!(client_key(&headers, Some(peer), true), "127.0.0.1");
    }

    #[test]
    fn route_classification() {
        assert!(is_unauthenticated_route(&Method::POST, "/api/lists"));
        assert!(is_unauthenticated_route(&Method::GET, "/api/ws"));
        assert!(!is_unauthenticated_route(&Method::GET, "/api/lists"));
        assert!(!is_unauthenticated_route(&Method::POST, "/api/sync"));
        assert!(!is_unauthenticated_route(
            &Method::POST,
            "/api/lists/{list_id}/tokens/authorized"
        ));
    }
}
