pub mod artist;
pub mod auth;
pub mod response;
pub mod signature;
pub mod track;

use std::collections::BTreeMap;

use std::net::{IpAddr, SocketAddr};

use axum::{
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, Uri},
    response::Response,
    Extension,
};

use crate::apps::{self, Application};
use crate::ratelimit::{client_ip, Bucket};
use crate::state::AppState;
use response::{render, ApiError, Format, Node};

/// Methods that must carry a valid `api_sig`.
const SIGNED_METHODS: &[&str] = &[
    "auth.getsession",
    "auth.getmobilesession",
    "track.scrobble",
    "track.updatenowplaying",
    "track.love",
    "track.unlove",
];

pub struct Call<'a> {
    pub state: &'a AppState,
    pub params: Params,
    pub app: Application,
    pub fmt: Format,
    /// The client address, when known.
    pub ip: Option<IpAddr>,
}

pub type MethodResult = Result<Node, ApiError>;

/// Map a database failure to error 8, logging it. The log line names only
/// the failure, never request data.
pub(crate) fn db_error(e: impl std::fmt::Display) -> ApiError {
    tracing::error!("database error: {e}");
    ApiError::new(8)
}

/// The `/2.0/` endpoint, for GET and POST alike.
pub async fn handler(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let ip = client_ip(
        &headers,
        peer.map(|Extension(ConnectInfo(a))| a),
        state.config.trust_forwarded,
    );
    let body = (!body.is_empty()).then_some(&body[..]);
    let params = Params::from_request(uri.query().unwrap_or(""), body);
    let fmt = Format::from(&params);
    match run(&state, params, fmt, ip).await {
        Ok(node) => render(&node, fmt),
        Err(e) => e.render(fmt),
    }
}

async fn run(state: &AppState, params: Params, fmt: Format, ip: Option<IpAddr>) -> MethodResult {
    let now = state.clock.now();
    let limited = || ApiError::with_message(29, "Rate limit exceeded");
    if let Some(ip) = ip {
        if !state
            .limits
            .check(Bucket::ApiIp, &ip.to_string(), now)
            .await
        {
            return Err(limited());
        }
    }
    if let Some(sk) = params.get("sk").filter(|s| !s.is_empty()) {
        if !state.limits.check(Bucket::ApiSession, sk, now).await {
            return Err(limited());
        }
    }
    let app = apps::resolve(
        &state.db,
        &state.caches,
        params.get("api_key").unwrap_or(""),
    )
    .await?;
    let method = params.get("method").unwrap_or("").to_ascii_lowercase();
    if SIGNED_METHODS.contains(&method.as_str()) {
        let given = params.get("api_sig").ok_or_else(|| ApiError::new(13))?;
        if let Some(secret) = &app.secret {
            if !given.eq_ignore_ascii_case(&signature::sign(&params, secret)) {
                return Err(ApiError::new(13));
            }
        }
    }
    dispatch(Call {
        state,
        params,
        app,
        fmt,
        ip,
    })
    .await
}

async fn dispatch(call: Call<'_>) -> MethodResult {
    let method = call.params.get("method").unwrap_or("").to_ascii_lowercase();
    match method.as_str() {
        "auth.gettoken" => auth::get_token(&call).await,
        "auth.getsession" => auth::get_session(&call).await,
        "auth.getmobilesession" => auth::get_mobile_session(&call).await,
        "track.scrobble" => track::scrobble(&call).await,
        "track.updatenowplaying" => track::update_now_playing(&call).await,
        "track.love" => track::love(&call).await,
        "track.unlove" => track::unlove(&call).await,
        "track.getinfo" => track::get_info(&call).await,
        "artist.getinfo" => artist::get_info(&call).await,
        _ => Err(ApiError::new(3)),
    }
}

/// Request parameters from the query string and a form-encoded body.
#[derive(Debug, Clone, Default)]
pub struct Params(BTreeMap<String, String>);

impl Params {
    /// Merge query and form body; a form value wins over a query value.
    pub fn from_request(query: &str, form_body: Option<&[u8]>) -> Params {
        let mut map = BTreeMap::new();
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            map.insert(k.into_owned(), v.into_owned());
        }
        if let Some(body) = form_body {
            for (k, v) in form_urlencoded::parse(body) {
                map.insert(k.into_owned(), v.into_owned());
            }
        }
        Params(map)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    /// A parameter that must be present and non-empty (error 6 otherwise).
    pub fn require(&self, name: &str) -> Result<&str, ApiError> {
        match self.get(name) {
            Some(v) if !v.is_empty() => Ok(v),
            _ => Err(ApiError::with_message(
                6,
                format!(
                    "Invalid parameters - Your request is missing a required parameter: {name}"
                ),
            )),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

impl From<&Params> for Format {
    fn from(p: &Params) -> Format {
        match p.get("format") {
            Some(f) if f.eq_ignore_ascii_case("json") => Format::Json,
            _ => Format::Xml,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_value_overrides_query() {
        let p = Params::from_request("a=1&b=2", Some(b"a=3"));
        assert_eq!(p.get("a"), Some("3"));
        assert_eq!(p.get("b"), Some("2"));
    }

    #[test]
    fn require_and_format() {
        let p = Params::from_request("a=&format=JSON", None);
        assert_eq!(p.require("a").unwrap_err().code, 6);
        assert_eq!(p.require("zz").unwrap_err().code, 6);
        assert!(matches!(Format::from(&p), Format::Json));
        assert!(matches!(Format::from(&Params::default()), Format::Xml));
        assert!(matches!(
            Format::from(&Params::from_request("format=x", None)),
            Format::Xml
        ));
    }
}
