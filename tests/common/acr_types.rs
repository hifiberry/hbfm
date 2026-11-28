//! Copies of audiocontrol's Last.fm response structs, used to check that
//! hbfm's JSON deserialises the way audiocontrol reads it.
//!
//! Source: hifiberry/acr, crates/audiocontrol-metadata/src/lastfm.rs
//! (lines 63-217). Copied with their serde attributes unchanged; the only
//! edit is `pub` on the response structs and their fields so tests can
//! reach them.
#![allow(dead_code)]

use serde::{
    de::{self, Deserializer, Unexpected},
    Deserialize,
};

// Helper function to deserialize "0" or "1" string to bool
fn deserialize_string_to_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    match s.as_str() {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(de::Error::invalid_value(
            Unexpected::Str(&s),
            &"a string '0' or '1'",
        )),
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmTrackInfoArtist {
    pub name: String,
    pub mbid: Option<String>,
    pub url: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmTrackInfoAlbumImage {
    #[serde(rename = "#text")]
    pub url: String,
    pub size: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmTrackInfoAlbum {
    pub artist: String,
    pub title: String,
    pub mbid: Option<String>,
    pub url: String,
    #[serde(default)] // image array can be missing
    pub image: Vec<LastfmTrackInfoAlbumImage>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmTag {
    pub name: String,
    pub url: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmTopTags {
    #[serde(default, rename = "tag")] // tag array can be missing or not an array if empty
    pub tags: Vec<LastfmTag>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmWiki {
    pub published: String,
    pub summary: String,
    pub content: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmArtistImage {
    #[serde(rename = "#text")]
    pub url: String,
    pub size: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmSimilarArtist {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub image: Vec<LastfmArtistImage>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmSimilar {
    #[serde(default, rename = "artist")]
    pub artists: Vec<LastfmSimilarArtist>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmArtistDetails {
    pub name: String,
    pub mbid: Option<String>,
    pub url: String,
    #[serde(default)]
    pub image: Vec<LastfmArtistImage>,
    pub streamable: String,
    pub stats: Option<serde_json::Value>, // Contains playcount, listeners
    pub similar: Option<LastfmSimilar>,
    #[serde(rename = "tags")]
    pub tags: Option<LastfmTopTags>,
    pub bio: Option<LastfmWiki>,
}

#[derive(Deserialize, Debug)]
pub struct LastfmArtistInfoResponse {
    pub artist: LastfmArtistDetails,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LastfmTrackInfoDetails {
    pub name: String,
    pub mbid: Option<String>,
    pub url: String,
    pub duration: String, // Duration in milliseconds, or "0"
    pub listeners: String,
    pub playcount: String,
    pub artist: LastfmTrackInfoArtist,
    pub album: Option<LastfmTrackInfoAlbum>,
    #[serde(rename = "toptags")]
    pub tags: Option<LastfmTopTags>, // Changed from TopTags to Option<LastfmTopTags>
    pub wiki: Option<LastfmWiki>,
    #[serde(deserialize_with = "deserialize_string_to_bool", default)]
    // userloved might be missing if not authenticated for the call
    pub userloved: bool,
    #[serde(rename = "userplaycount")]
    pub user_playcount: Option<String>,
}

#[derive(Deserialize, Debug)]
pub struct LastfmTrackInfoResponse {
    pub track: LastfmTrackInfoDetails,
}

// Auth token response
#[derive(Debug, Deserialize)]
pub struct TokenResponse {
    pub token: String,
}

// Added to parse Last.fm's own error responses
#[derive(Debug, Deserialize)]
pub struct LastfmErrorResponse {
    pub error: i32,
    pub message: String,
}

// Session response
#[derive(Debug, Deserialize)]
pub struct SessionResponse {
    pub session: Session,
}

#[derive(Debug, Deserialize)]
pub struct Session {
    pub name: String,
    pub key: String,
    #[allow(dead_code)] // Field from Last.fm API, not currently used
    pub subscriber: i32, // Last.fm returns 0 or 1
}
