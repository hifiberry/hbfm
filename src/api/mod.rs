pub mod response;
pub mod signature;

use std::collections::BTreeMap;

use response::{ApiError, Format};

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
