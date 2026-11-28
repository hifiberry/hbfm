use std::sync::Arc;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::cache::Caches;
use crate::config::Config;
use crate::export::ExportSlots;
use crate::lastfm::LastfmSource;
use crate::login::LoginProvider;
use crate::mail::Mailer;
use crate::nowplaying::NowPlaying;
use crate::ratelimit::Limits;

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub config: Arc<Config>,
    pub clock: Arc<dyn Clock>,
    pub login: Arc<dyn LoginProvider>,
    pub caches: Caches,
    pub now_playing: NowPlaying,
    pub limits: Limits,
    /// Last.fm, for imports; `None` when no API key is configured.
    pub lastfm: Option<Arc<dyn LastfmSource>>,
    /// Outgoing mail; `None` unless both SMTP URL and sender are configured.
    pub mailer: Option<Arc<dyn Mailer>>,
    /// Running exports; caps how many hold a database connection at once.
    pub exports: ExportSlots,
}
