use md5::{Digest, Md5};

use super::Params;

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Last.fm `api_sig`: MD5 over the sorted `name`+`value` pairs (without
/// `format`, `callback`, `api_sig`) followed by the secret, as lowercase hex.
pub fn sign(params: &Params, secret: &str) -> String {
    let mut hasher = Md5::new();
    // Params is a BTreeMap, so iteration is sorted by name (byte order).
    for (k, v) in params.iter() {
        if matches!(k, "format" | "callback" | "api_sig") {
            continue;
        }
        hasher.update(k.as_bytes());
        hasher.update(v.as_bytes());
    }
    hasher.update(secret.as_bytes());
    hex(&hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md5_hex(s: &str) -> String {
        hex(&Md5::digest(s.as_bytes()))
    }

    #[test]
    fn signature_matches_lastfm_example() {
        let p = Params::from_request(
            "api_key=xxx&method=auth.getSession&token=yyy&format=json",
            None,
        );
        assert_eq!(
            sign(&p, "zzz"),
            md5_hex("api_keyxxxmethodauth.getSessiontokenyyyzzz")
        );
    }

    #[test]
    fn signature_uses_utf8_bytes() {
        let p = Params::from_request(
            "",
            Some("artist=Sigur+R%C3%B3s&api_sig=ignored&callback=f".as_bytes()),
        );
        assert_eq!(sign(&p, "s"), md5_hex("artistSigur Róss"));
    }
}
