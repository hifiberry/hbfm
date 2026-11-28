//! Fixed-window rate limiting and client IP detection.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::http::HeaderMap;
use chrono::{DateTime, Duration, Utc};
use moka::future::Cache;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bucket {
    ApiSession,
    ApiIp,
    LoginIp,
    LoginName,
}

impl Bucket {
    const ALL: [Bucket; 4] = [
        Bucket::ApiSession,
        Bucket::ApiIp,
        Bucket::LoginIp,
        Bucket::LoginName,
    ];

    fn default_limit(self) -> (u32, Duration) {
        match self {
            Bucket::ApiSession => (600, Duration::minutes(10)),
            Bucket::ApiIp => (1200, Duration::minutes(10)),
            Bucket::LoginIp => (20, Duration::minutes(15)),
            Bucket::LoginName => (10, Duration::minutes(15)),
        }
    }
}

const MAX_ENTRIES: u64 = 200_000;

type Counters = Cache<(Bucket, String, i64), Arc<AtomicU32>>;

#[derive(Clone)]
pub struct Limits {
    counters: Counters,
    limits: [(u32, Duration); 4],
}

impl Default for Limits {
    fn default() -> Self {
        Limits::with_limits(&[])
    }
}

impl Limits {
    /// Replace the (count, window) of some buckets; the rest keep their
    /// defaults. Meant for tests.
    pub fn with_limits(overrides: &[(Bucket, u32, Duration)]) -> Limits {
        let mut limits = Bucket::ALL.map(Bucket::default_limit);
        for (bucket, count, window) in overrides {
            limits[*bucket as usize] = (*count, *window);
        }
        let longest = limits.iter().map(|(_, w)| *w).max().unwrap_or_default();
        let ttl = longest.to_std().unwrap_or(StdDuration::from_secs(900));
        Limits {
            counters: Cache::builder()
                .max_capacity(MAX_ENTRIES)
                .time_to_live(ttl)
                .build(),
            limits,
        }
    }

    /// Count one request against `bucket` for `key`; `true` means allowed.
    pub async fn check(&self, bucket: Bucket, key: &str, now: DateTime<Utc>) -> bool {
        let (max, window) = self.limits[bucket as usize];
        let secs = window.num_seconds().max(1);
        let start = now.timestamp().div_euclid(secs) * secs;
        let counter = self
            .counters
            .get_with((bucket, key.to_string(), start), async {
                Arc::new(AtomicU32::new(0))
            })
            .await;
        counter.fetch_add(1, Ordering::Relaxed) < max
    }

    /// The two login buckets: per IP (when known) and per typed login name.
    pub async fn check_login(&self, ip: Option<IpAddr>, name: &str, now: DateTime<Utc>) -> bool {
        let mut ok = true;
        if let Some(ip) = ip {
            ok &= self.check(Bucket::LoginIp, &ip.to_string(), now).await;
        }
        let name = name.trim().to_lowercase();
        ok &= self.check(Bucket::LoginName, &name, now).await;
        ok
    }
}

/// The client's address: with `trust_forwarded` the rightmost
/// `X-Forwarded-For` entry (the one our proxy appended), else the peer.
pub fn client_ip(
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    trust_forwarded: bool,
) -> Option<IpAddr> {
    if trust_forwarded {
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .next_back()
            .and_then(|s| s.trim().parse::<IpAddr>().ok());
        if forwarded.is_some() {
            return forwarded;
        }
    }
    peer.map(|p| p.ip())
}
