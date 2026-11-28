use std::sync::Arc;

use hbfm::{
    cache::Caches, login::HttpLoginProvider, nowplaying::NowPlaying, AppState, Config, SystemClock,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_logging();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["serve"] => serve().await,
        ["app", "add", name] => {
            let db = connect().await?;
            let (key, secret) = hbfm::apps::register(&db, name).await?;
            println!("api_key={key}\nsecret={secret}");
            Ok(())
        }
        ["app", "block", key] => {
            let db = connect().await?;
            if hbfm::apps::block(&db, key).await? {
                println!(
                    "blocked. A running server keeps serving this key from its cache until the \
entry expires (up to 10 minutes)."
                );
                Ok(())
            } else {
                anyhow::bail!("no application with that api_key")
            }
        }
        _ => anyhow::bail!("usage: hbfm [serve | app add <name> | app block <api_key>]"),
    }
}

/// Log to stderr at `info` unless `RUST_LOG` says otherwise. Nothing logged
/// may carry a password or what a user played, so there is no per-request
/// log line (getInfo URLs name tracks).
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .compact()
        .init();
}

async fn connect() -> anyhow::Result<sqlx::PgPool> {
    let config = Config::from_env()?;
    let db = sqlx::PgPool::connect(&config.database_url).await?;
    hbfm::MIGRATOR.run(&db).await?;
    Ok(db)
}

async fn serve() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let db = sqlx::PgPool::connect(&config.database_url).await?;
    hbfm::MIGRATOR.run(&db).await?;
    let bind = config.bind;
    let login = HttpLoginProvider::new(
        config.login_url.clone(),
        config.login_user_url.clone(),
        config.login_secret_header.clone(),
        config.login_secret.clone(),
    );
    let lastfm = config.lastfm_api_key.clone().map(|key| {
        Arc::new(hbfm::lastfm::HttpLastfm::new(key, None)) as Arc<dyn hbfm::lastfm::LastfmSource>
    });
    let mailer = match (&config.smtp_url, &config.mail_from) {
        (Some(url), Some(from)) => {
            Some(Arc::new(hbfm::mail::SmtpMailer::new(url, from)?) as Arc<dyn hbfm::mail::Mailer>)
        }
        _ => {
            tracing::info!(
                "HBFM_SMTP_URL or HBFM_MAIL_FROM is not set; notice emails are disabled"
            );
            None
        }
    };
    let state = AppState {
        db,
        config: Arc::new(config),
        clock: Arc::new(SystemClock),
        login: Arc::new(login),
        caches: Caches::default(),
        now_playing: NowPlaying::default(),
        limits: Default::default(),
        lastfm,
        mailer,
    };
    // Cancelled on shutdown once graceful shutdown is wired up.
    let shutdown = tokio_util::sync::CancellationToken::new();
    if state.lastfm.is_some() {
        tokio::spawn(hbfm::import::run(state.clone(), shutdown.clone()));
    } else {
        tracing::info!("HBFM_LASTFM_API_KEY is not set; importing from Last.fm is disabled");
    }
    tokio::spawn(hbfm::maintenance::run_daily(
        state.clone(),
        shutdown.clone(),
    ));
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        hbfm::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
