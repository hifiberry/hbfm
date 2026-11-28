//! `artist.getInfo`, answered from hbfm's own scrobbles.

use super::response::{ApiError, Node};
use super::track::{db_error, field, info_user, url_component};
use super::{Call, MethodResult};
use crate::normalise::normalise;
use crate::scrobbles;

pub async fn get_info(call: &Call<'_>) -> MethodResult {
    let artist = field(&call.params, "artist", None)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            ApiError::with_message(
                6,
                "Invalid parameters - Your request is missing a required parameter: artist",
            )
        })?;
    let user = info_user(call).await?;
    let norm = normalise(&artist);
    let name = scrobbles::latest_artist_name(&call.state.db, &norm)
        .await
        .map_err(db_error)?
        .ok_or_else(|| ApiError::with_message(6, "Artist not found"))?;
    let counts = scrobbles::artist_counts(&call.state.db, &norm, user.as_ref().map(|u| u.id))
        .await
        .map_err(db_error)?;
    let base = call.state.config.base_url.trim_end_matches('/');
    let mut stats = vec![
        Node::text("listeners", counts.listeners.to_string()),
        Node::text("playcount", counts.playcount.to_string()),
    ];
    if let Some(n) = counts.user_playcount {
        stats.push(Node::text("userplaycount", n.to_string()));
    }
    Ok(Node::elem(
        "artist",
        vec![
            Node::text("name", name.as_str()),
            Node::text("mbid", ""),
            Node::text("url", format!("{base}/music/{}", url_component(&name))),
            Node::text("streamable", "0"),
            Node::elem("stats", stats),
            Node::elem("similar", vec![]),
            Node::elem("tags", vec![]),
        ],
    ))
}
