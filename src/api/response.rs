use axum::{
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Xml,
}

type Attrs = Vec<(String, String)>;

/// A response tree that renders to both Last.fm's XML and its JSON conversion.
#[derive(Debug, Clone)]
pub enum Node {
    Text {
        name: String,
        attrs: Attrs,
        text: String,
    },
    Elem {
        name: String,
        attrs: Attrs,
        children: Vec<Node>,
        arrays: Vec<String>,
    },
    /// An integer: a JSON number, but element text in XML.
    Int { name: String, value: i64 },
}

impl Node {
    pub fn text(name: impl Into<String>, text: impl Into<String>) -> Node {
        Node::Text {
            name: name.into(),
            attrs: vec![],
            text: text.into(),
        }
    }

    pub fn int(name: impl Into<String>, value: i64) -> Node {
        Node::Int {
            name: name.into(),
            value,
        }
    }

    pub fn elem(name: impl Into<String>, children: Vec<Node>) -> Node {
        Node::Elem {
            name: name.into(),
            attrs: vec![],
            children,
            arrays: vec![],
        }
    }

    /// Add an attribute. `Node::Int` has none (Last.fm never puts one on a
    /// numeric field); asking for one is a bug, caught in debug builds and
    /// ignored in release builds.
    pub fn attr(mut self, k: impl Into<String>, v: impl Into<String>) -> Node {
        match &mut self {
            Node::Text { attrs, .. } | Node::Elem { attrs, .. } => attrs.push((k.into(), v.into())),
            Node::Int { name, .. } => {
                if cfg!(debug_assertions) {
                    panic!("Node::Int takes no attributes (<{name}>)");
                }
            }
        }
        self
    }

    /// Force children called `child_name` to render as a JSON array.
    pub fn array(mut self, child_name: impl Into<String>) -> Node {
        if let Node::Elem { arrays, .. } = &mut self {
            arrays.push(child_name.into());
        }
        self
    }

    fn name(&self) -> &str {
        match self {
            Node::Text { name, .. } | Node::Elem { name, .. } | Node::Int { name, .. } => name,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Node::Int { value, .. } => Value::from(*value),
            Node::Text { attrs, text, .. } => {
                if attrs.is_empty() {
                    Value::String(text.clone())
                } else {
                    let mut m = Map::new();
                    for (k, v) in attrs {
                        m.insert(k.clone(), Value::String(v.clone()));
                    }
                    m.insert("#text".into(), Value::String(text.clone()));
                    Value::Object(m)
                }
            }
            Node::Elem {
                attrs,
                children,
                arrays,
                ..
            } => {
                let mut m = Map::new();
                // Group children by name, keeping first-appearance order.
                let mut groups: Vec<(&str, Vec<Value>)> = vec![];
                for c in children {
                    match groups.iter_mut().find(|(n, _)| *n == c.name()) {
                        Some((_, vs)) => vs.push(c.to_json()),
                        None => groups.push((c.name(), vec![c.to_json()])),
                    }
                }
                for (n, mut vs) in groups {
                    let forced = arrays.iter().any(|a| a == n);
                    let v = if vs.len() == 1 && !forced {
                        vs.remove(0)
                    } else {
                        Value::Array(vs)
                    };
                    m.insert(n.to_string(), v);
                }
                if !attrs.is_empty() {
                    let a: Map<String, Value> = attrs
                        .iter()
                        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                        .collect();
                    m.insert("@attr".into(), Value::Object(a));
                }
                Value::Object(m)
            }
        }
    }

    fn write_xml(&self, out: &mut String) {
        let no_attrs = Vec::new();
        let (name, attrs) = match self {
            Node::Text { name, attrs, .. } | Node::Elem { name, attrs, .. } => (name, attrs),
            Node::Int { name, .. } => (name, &no_attrs),
        };
        out.push('<');
        out.push_str(name);
        for (k, v) in attrs {
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            escape_into(v, out, true);
            out.push('"');
        }
        match self {
            Node::Int { value, .. } => {
                out.push('>');
                out.push_str(&value.to_string());
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
            Node::Text { text, .. } => {
                out.push('>');
                escape_into(text, out, false);
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
            Node::Elem { children, .. } if children.is_empty() => out.push_str("/>"),
            Node::Elem { children, .. } => {
                out.push('>');
                for c in children {
                    c.write_xml(out);
                }
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
        }
    }
}

fn escape_into(s: &str, out: &mut String, attr: bool) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            c if is_xml_char(c) => out.push(c),
            _ => {}
        }
    }
}

/// XML 1.0 `Char`: other characters cannot appear in a document at all.
fn is_xml_char(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{A}' | '\u{D}' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";

fn build(status: StatusCode, content_type: &'static str, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

/// Render a successful response (HTTP 200).
pub fn render(root: &Node, fmt: Format) -> Response {
    // `lfm-empty` stands for a success with no payload: `{}` / `<lfm status="ok"></lfm>`.
    let empty = matches!(root, Node::Elem { name, .. } if name == "lfm-empty");
    match fmt {
        Format::Json if empty => build(StatusCode::OK, "application/json", "{}".into()),
        Format::Xml if empty => build(
            StatusCode::OK,
            "text/xml; charset=utf-8",
            format!("{XML_HEAD}<lfm status=\"ok\"></lfm>"),
        ),
        Format::Json => {
            let mut m = Map::new();
            m.insert(root.name().to_string(), root.to_json());
            build(
                StatusCode::OK,
                "application/json",
                Value::Object(m).to_string(),
            )
        }
        Format::Xml => {
            let mut s = format!("{XML_HEAD}<lfm status=\"ok\">");
            root.write_xml(&mut s);
            s.push_str("</lfm>");
            build(StatusCode::OK, "text/xml; charset=utf-8", s)
        }
    }
}

fn status_for(code: u16) -> StatusCode {
    match code {
        4 | 9 | 10 | 13 | 14 | 15 | 26 => StatusCode::FORBIDDEN,
        8 => StatusCode::INTERNAL_SERVER_ERROR,
        29 => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::BAD_REQUEST,
    }
}

pub fn render_error(code: u16, message: &str, fmt: Format) -> Response {
    let status = status_for(code);
    match fmt {
        Format::Json => build(
            status,
            "application/json",
            json!({"error": code, "message": message}).to_string(),
        ),
        Format::Xml => {
            let mut s = format!("{XML_HEAD}<lfm status=\"failed\"><error code=\"{code}\">");
            escape_into(message, &mut s, false);
            s.push_str("</error></lfm>");
            build(status, "text/xml; charset=utf-8", s)
        }
    }
}

pub fn default_message(code: u16) -> &'static str {
    match code {
        3 => "Invalid Method - No method with that name in this package",
        4 => "Authentication Failed",
        6 => "Invalid parameters",
        8 => "Operation failed",
        9 => "Invalid session key - Please re-authenticate",
        10 => "Invalid API key",
        13 => "Invalid method signature supplied",
        14 => "Unauthorized Token - This token has not been authorized",
        15 => "This token has expired",
        26 => "Suspended API key",
        _ => "Operation failed",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub code: u16,
    pub message: String,
}

impl ApiError {
    pub fn new(code: u16) -> ApiError {
        ApiError {
            code,
            message: default_message(code).to_string(),
        }
    }

    pub fn with_message(code: u16, message: impl Into<String>) -> ApiError {
        ApiError {
            code,
            message: message.into(),
        }
    }

    /// Render in the requested format (the bare `IntoResponse` uses XML,
    /// Last.fm's default).
    pub fn render(&self, fmt: Format) -> Response {
        render_error(self.code, &self.message, fmt)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        self.render(Format::Xml)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::response::IntoResponse;

    async fn body(r: axum::response::Response) -> String {
        String::from_utf8(to_bytes(r.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap()
    }

    fn scrobble() -> Node {
        Node::elem("scrobble", vec![Node::text("track", "Song")])
    }

    #[tokio::test]
    async fn json_single_child_is_object_and_arrays_forced() {
        let n = Node::elem("scrobbles", vec![scrobble()]).attr("accepted", "1");
        assert_eq!(
            body(render(&n, Format::Json)).await,
            r#"{"scrobbles":{"scrobble":{"track":"Song"},"@attr":{"accepted":"1"}}}"#
        );
        let n = Node::elem("scrobbles", vec![scrobble()])
            .attr("accepted", "1")
            .array("scrobble");
        assert_eq!(
            body(render(&n, Format::Json)).await,
            r#"{"scrobbles":{"scrobble":[{"track":"Song"}],"@attr":{"accepted":"1"}}}"#
        );
    }

    #[tokio::test]
    async fn json_text_with_attrs() {
        let n = Node::text("track", "Song").attr("corrected", "0");
        assert_eq!(
            body(render(&n, Format::Json)).await,
            r##"{"track":{"corrected":"0","#text":"Song"}}"##
        );
    }

    #[tokio::test]
    async fn json_empty_elem_is_object() {
        assert_eq!(
            body(render(&Node::elem("toptags", vec![]), Format::Json)).await,
            r#"{"toptags":{}}"#
        );
    }

    #[tokio::test]
    async fn xml_drops_chars_illegal_in_xml_1_0() {
        let n = Node::text(
            "name",
            "a\u{0}b\u{1}c\u{b}d\u{c}e\u{1f}f\u{fffe}g\u{ffff}h\ti\nj\rk\u{10000}",
        )
        .attr("k", "x\u{8}y");
        let b = body(render(&n, Format::Xml)).await;
        assert!(
            b.contains("<name k=\"xy\">abcdefgh\ti\nj\rk\u{10000}</name>"),
            "{b:?}"
        );
    }

    #[tokio::test]
    async fn lfm_empty_renders_empty_json_object() {
        assert_eq!(
            body(render(&Node::elem("lfm-empty", vec![]), Format::Json)).await,
            "{}"
        );
    }

    #[tokio::test]
    async fn lfm_empty_renders_empty_lfm_in_xml() {
        assert_eq!(
            body(render(&Node::elem("lfm-empty", vec![]), Format::Xml)).await,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<lfm status=\"ok\"></lfm>"
        );
    }

    #[tokio::test]
    async fn xml_escapes_text() {
        let n = Node::text("name", "A & B <C>");
        let b = body(render(&n, Format::Xml)).await;
        assert_eq!(
            b,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<lfm status=\"ok\"><name>A &amp; B &lt;C&gt;</name></lfm>"
        );
    }

    #[tokio::test]
    async fn int_is_element_text_in_xml_and_a_number_in_json() {
        let n = Node::elem("session", vec![Node::int("subscriber", 0)]);
        assert_eq!(
            body(render(&n, Format::Xml)).await,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<lfm status=\"ok\"><session><subscriber>0</subscriber></session></lfm>"
        );
        assert_eq!(
            body(render(&n, Format::Json)).await,
            r#"{"session":{"subscriber":0}}"#
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "Node::Int takes no attributes")]
    fn attr_on_int_is_a_bug() {
        let _ = Node::int("subscriber", 0).attr("k", "v");
    }

    #[tokio::test]
    async fn error_bodies() {
        let r = ApiError::new(10).into_response();
        assert_eq!(r.status(), 403);
        assert_eq!(
            body(render_error(10, "Invalid API key", Format::Json)).await,
            r#"{"error":10,"message":"Invalid API key"}"#
        );
        let x = body(render_error(10, "Invalid API key", Format::Xml)).await;
        assert!(
            x.contains(r#"<lfm status="failed"><error code="10">Invalid API key</error></lfm>"#)
        );
        assert_eq!(ApiError::new(8).into_response().status(), 500);
        assert_eq!(ApiError::new(6).into_response().status(), 400);
    }
}
