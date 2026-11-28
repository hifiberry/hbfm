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
    open_pool(&config).await
}

/// Connect with `HBFM_DB_POOL_SIZE` connections at most and migrate.
async fn open_pool(config: &Config) -> anyhow::Result<sqlx::PgPool> {
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(config.db_pool_size)
        .connect(&config.database_url)
        .await?;
    hbfm::MIGRATOR.run(&db).await?;
    Ok(db)
}

async fn serve() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let db = open_pool(&config).await?;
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
        exports: Default::default(),
    };
    // Cancelled on SIGTERM or Ctrl-C: stops the background tasks and starts
    // the graceful shutdown of the HTTP server.
    let shutdown = tokio_util::sync::CancellationToken::new();
    let mut tasks = Vec::new();
    if state.lastfm.is_some() {
        tasks.push(tokio::spawn(hbfm::import::run(
            state.clone(),
            shutdown.clone(),
        )));
    } else {
        tracing::info!("HBFM_LASTFM_API_KEY is not set; importing from Last.fm is disabled");
    }
    tasks.push(tokio::spawn(hbfm::maintenance::run_daily(
        state.clone(),
        shutdown.clone(),
    )));
    tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            wait_for_signal().await;
            tracing::info!("shutting down");
            shutdown.cancel();
        }
    });
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(
        listener,
        hbfm::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown.clone().cancelled_owned())
    .await?;
    // Also stop the tasks if the server ended on its own.
    shutdown.cancel();
    let joined = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        futures_util::future::join_all(tasks),
    )
    .await;
    if joined.is_err() {
        tracing::warn!("background tasks did not stop within 10 s; exiting anyway");
    }
    Ok(())
}

/// Resolves on SIGTERM or Ctrl-C.
async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(e) => {
                tracing::warn!("cannot listen for SIGTERM: {e}");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
