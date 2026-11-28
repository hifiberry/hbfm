use std::sync::Arc;

use hbfm::{cache::Caches, login::NoLogin, nowplaying::NowPlaying, AppState, Config, SystemClock};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // `serve` is the only command for now; `app` subcommands arrive later.
    serve().await
}

async fn serve() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let db = sqlx::PgPool::connect(&config.database_url).await?;
    hbfm::MIGRATOR.run(&db).await?;
    let bind = config.bind;
    let state = AppState {
        db,
        config: Arc::new(config),
        clock: Arc::new(SystemClock),
        login: Arc::new(NoLogin),
        caches: Caches::default(),
        now_playing: NowPlaying::default(),
    };
    let listener = tokio::net::TcpListener::bind(bind).await?;
    axum::serve(listener, hbfm::router(state)).await?;
    Ok(())
}
