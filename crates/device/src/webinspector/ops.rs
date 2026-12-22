//! What the web commands ask for, the JavaScript that does it in the page
//! (helper.js), and how answers are printed.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value as Json, json};

use super::page::{LogEntry, NetEntry};

/// The helper's name on the page's window; bump with helper.js changes a
/// running page may still hold.
const HELPER_NAME: &str = "__lumipane_web_v1";
const HELPER: &str = include_str!("helper.js");

/// A web command.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Safari's pages.
    Tabs,
    /// Whether the Web Inspector answers, Safari is inspectable and Remote
    /// Automation is on (for the setup guide). Free once connected; never
    /// touches a page.
    Status,
    /// Bring Safari up and load `url` in the tab in front (or a new one),
    /// confirmed once the new document is there.
    Open { url: String, new_tab: bool },
    /// After the clipboard route: wait for a Safari page showing `url`.
    Confirm { url: String },
    Snapshot { interactive: bool, full: bool },
    Click { target: String },
    /// Scroll an element into view and say where it is on the phone's
    /// screen (for a real tap).
    Locate { target: String },
    Fill { target: String, text: String },
    Get { what: Get, target: Option<String> },
    Is { check: Check, target: String, value: Option<String> },
    Find { by: FindBy, query: String, name: Option<String>, action: FindAction },
    Wait { until: Until, timeout: Duration },
    Logs { since: Option<u64>, clear: bool },
    Network { limit: usize },
    Eval { js: String },
    /// The page's content as a PNG (the viewport, or the whole page).
    Shot { full: bool },
}

impl Op {
    /// For the log: never addresses, text or scripts.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Tabs => "tabs",
            Self::Status => "status",
            Self::Open { .. } => "open",
            Self::Confirm { .. } => "confirm open",
            Self::Snapshot { .. } => "snapshot",
            Self::Click { .. } => "click",
            Self::Locate { .. } => "locate",
            Self::Fill { .. } => "fill",
            Self::Get { .. } => "get",
            Self::Is { .. } => "is",
            Self::Find { .. } => "find",
            Self::Wait { .. } => "wait",
            Self::Logs { .. } => "logs",
            Self::Network { .. } => "network log",
            Self::Eval { .. } => "eval",
            Self::Shot { .. } => "page screenshot",
        }
    }

    /// How long it may take, from the request.
    pub fn limit(&self) -> Duration {
        match self {
            Self::Open { .. } => Duration::from_secs(40),
            Self::Wait { timeout, .. } => *timeout + Duration::from_secs(10),
            Self::Locate { .. } | Self::Shot { .. } => Duration::from_secs(25),
            Self::Confirm { .. } => Duration::from_secs(20),
            _ => Duration::from_secs(15),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Get {
    Text,
    Attrs,
    Value,
    Url,
    Title,
}

impl Get {
    pub const NAMES: &str = "text, attrs, value, url, title";

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "text" => Self::Text,
            "attrs" | "attributes" => Self::Attrs,
            "value" => Self::Value,
            "url" => Self::Url,
            "title" => Self::Title,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Attrs => "attrs",
            Self::Value => "value",
            Self::Url => "url",
            Self::Title => "title",
        }
    }

    /// Whether it is about an element.
    pub fn needs_target(self) -> bool {
        !matches!(self, Self::Url | Self::Title)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Visible,
    Hidden,
    Exists,
    Absent,
    Editable,
    Checked,
    Focused,
    Text,
}

impl Check {
    pub const NAMES: &str = "visible, hidden, exists, absent, editable, checked, focused, text";

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "visible" => Self::Visible,
            "hidden" => Self::Hidden,
            "exists" => Self::Exists,
            "absent" => Self::Absent,
            "editable" => Self::Editable,
            "checked" => Self::Checked,
            "focused" => Self::Focused,
            "text" => Self::Text,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Visible => "visible",
            Self::Hidden => "hidden",
            Self::Exists => "exists",
            Self::Absent => "absent",
            Self::Editable => "editable",
            Self::Checked => "checked",
            Self::Focused => "focused",
            Self::Text => "text",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindBy {
    Text,
    Label,
    Role,
    Selector,
}

impl FindBy {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "text" => Self::Text,
            "label" => Self::Label,
            "role" => Self::Role,
            "selector" | "css" => Self::Selector,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Label => "label",
            Self::Role => "role",
            Self::Selector => "selector",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FindAction {
    List,
    Click,
    Fill(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Until {
    /// The page's text contains this.
    Text(String),
    /// An element is there and visible.
    Visible(String),
    /// An element is gone (or hidden).
    Absent(String),
}

/// The JavaScript that runs one helper operation (installing the helper on
/// a page that doesn't have it yet).
pub fn helper_call(args: &Json) -> String {
    format!(
        "(function(){{var M=window.{HELPER_NAME};if(!M){{M=({HELPER})();\
         Object.defineProperty(window,'{HELPER_NAME}',{{value:M,configurable:true}});}}return M.run({args});}})()"
    )
}

/// The helper's answer: its value, or its error.
pub fn helper_result(answer: Json) -> Result<Json> {
    match answer.get("ok").and_then(Json::as_bool) {
        Some(true) => Ok(answer.get("value").cloned().unwrap_or(Json::Null)),
        Some(false) => bail!("{}", answer["error"].as_str().unwrap_or("the page helper failed")),
        None => bail!("the page helper did not answer (a Content Security Policy or a navigation in progress?)"),
    }
}

/// A string as a JavaScript literal.
pub fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// One snapshot node, as the helper reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub reference: String,
    pub role: String,
    pub name: String,
    pub depth: usize,
    pub rect: [i64; 4],
    /// value="..", checked, disabled and the like, already printed.
    pub extras: Vec<String>,
    pub offscreen: bool,
}

/// The nodes of a snapshot answer.
pub fn nodes(snapshot: &Json) -> Result<Vec<Node>> {
    let list = snapshot["nodes"].as_array().ok_or_else(|| anyhow!("the snapshot has no nodes"))?;
    list.iter()
        .map(|n| {
            let s = |k: &str| n[k].as_str().unwrap_or("").to_string();
            let reference = s("ref");
            if reference.is_empty() {
                bail!("a snapshot node has no ref");
            }
            let mut rect = [0i64; 4];
            for (i, v) in n["rect"].as_array().into_iter().flatten().take(4).enumerate() {
                rect[i] = v.as_f64().unwrap_or(0.0).round() as i64;
            }
            let mut extras = Vec::new();
            if let Some(l) = n["level"].as_u64() {
                extras.push(format!("level={l}"));
            }
            if let Some(v) = n["value"].as_str() {
                extras.push(format!("value={}", js_str(v)));
            }
            if let Some(p) = n["placeholder"].as_str() {
                extras.push(format!("placeholder={}", js_str(p)));
            }
            match &n["checked"] {
                Json::Bool(true) => extras.push("checked".into()),
                Json::Bool(false) => extras.push("unchecked".into()),
                Json::String(s) => extras.push(format!("checked={s}")),
                _ => {}
            }
            for flag in ["disabled", "focused", "selected", "readonly"] {
                if n[flag] == true {
                    extras.push(flag.into());
                }
            }
            if let Some(e) = n["expanded"].as_bool() {
                extras.push(if e { "expanded" } else { "collapsed" }.into());
            }
            if let Some(h) = n["href"].as_str() {
                extras.push(format!("href={h}"));
            }
            Ok(Node {
                reference,
                role: s("role"),
                name: s("name"),
                depth: n["depth"].as_u64().unwrap_or(0) as usize,
                rect,
                extras,
                offscreen: n["offscreen"] == true,
            })
        })
        .collect()
}

/// The snapshot as text: a header, then one line per node, indented by
/// depth: `@e3 [button] "Sign in" disabled (x,y wxh)`.
pub fn snapshot_text(snapshot: &Json, nodes: &[Node]) -> String {
    let v = &snapshot["viewport"];
    let n = |k: &str| v[k].as_f64().unwrap_or(0.0);
    let mut out = format!(
        "page {} {}\nviewport {}x{} css px, scroll {},{}, zoom {}; rects are (x,y wxh) in css px from the viewport's top left\n",
        js_str(snapshot["title"].as_str().unwrap_or("")),
        snapshot["url"].as_str().unwrap_or(""),
        n("innerWidth").round(),
        n("innerHeight").round(),
        n("scrollX").round(),
        n("scrollY").round(),
        (n("scale") * 100.0).round() / 100.0,
    );
    if nodes.is_empty() {
        out.push_str("(nothing on screen)");
    }
    for (i, node) in nodes.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&"  ".repeat(node.depth.min(20)));
        out.push_str(&format!("@{} [{}]", node.reference, node.role));
        if !node.name.is_empty() {
            out.push_str(&format!(" {}", js_str(&node.name)));
        }
        for e in &node.extras {
            out.push(' ');
            out.push_str(e);
        }
        let [x, y, w, h] = node.rect;
        out.push_str(&format!(" ({x},{y} {w}x{h})"));
        if node.offscreen {
            out.push_str(" offscreen");
        }
    }
    if snapshot["truncated"] == true {
        out.push_str("\n(truncated: the page has more; use -i or scroll)");
    }
    out
}

pub fn log_json(e: &LogEntry) -> Json {
    json!({ "seq": e.seq, "level": e.level, "source": e.source, "text": e.text, "url": e.url, "line": e.line,
        "column": e.column, "repeat": e.repeat })
}

pub fn log_line(e: &LogEntry) -> String {
    // WebKit says "undefined" for code without a source (eval).
    let at = if e.url.is_empty() || e.url == "undefined" { String::new() } else { format!(" ({}:{}:{})", e.url, e.line, e.column) };
    let repeat = if e.repeat > 1 { format!(" x{}", e.repeat) } else { String::new() };
    let source = if e.source.is_empty() || e.source == "console-api" { String::new() } else { format!(" {}", e.source) };
    format!("[{}] {}{source}: {}{at}{repeat}", e.seq, e.level, e.text)
}

pub fn net_json(e: &NetEntry) -> Json {
    json!({ "seq": e.seq, "method": e.method, "url": e.url, "type": e.kind, "status": e.status, "mimeType": e.mime,
        "state": e.state.name(), "error": e.error })
}

pub fn net_line(e: &NetEntry) -> String {
    let status = e.status.map(|s| s.to_string()).unwrap_or_else(|| "-".into());
    let kind = if e.kind.is_empty() { String::new() } else { format!(" [{}]", e.kind) };
    let error = if e.error.is_empty() { String::new() } else { format!(": {}", e.error) };
    format!("{} {status} {}{kind} {}{error}", e.method, e.url, e.state.name())
}

/// Base64 (standard alphabet, padding optional).
pub fn base64(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => bail!("bad base64"),
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

/// The bytes of a `data:` URL.
pub fn data_url(url: &str) -> Result<Vec<u8>> {
    let (head, body) = url.split_once(',').ok_or_else(|| anyhow!("not a data URL"))?;
    if !head.ends_with(";base64") {
        bail!("the data URL is not base64");
    }
    base64(body)
}

/// Whether Safari showing `actual` is the page asked for as `wanted`:
/// same host (ignoring "www." and the scheme, which redirects change) and
/// path (ignoring a trailing slash); the fragment and query are not looked
/// at unless both have one.
pub fn same_page(wanted: &str, actual: &str) -> bool {
    fn split(u: &str) -> Option<(String, String, Option<String>)> {
        let (_, rest) = u.split_once("://")?;
        let rest = rest.split('#').next().unwrap_or("");
        let (rest, query) = match rest.split_once('?') {
            Some((r, q)) => (r, Some(q.to_string())),
            None => (rest, None),
        };
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let host = host.rsplit('@').next().unwrap_or("").to_ascii_lowercase();
        let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
        let host = host.strip_suffix(":443").or_else(|| host.strip_suffix(":80")).unwrap_or(&host).to_string();
        Some((host, path.trim_end_matches('/').to_string(), query))
    }
    match (split(wanted), split(actual)) {
        (Some((h1, p1, q1)), Some((h2, p2, q2))) => {
            h1 == h2 && p1 == p2 && match (q1, q2) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
        }
        _ => false,
    }
}

/// Only the fragment differs: the same document stays.
pub fn fragment_only(before: &str, after: &str) -> bool {
    let base = |u: &str| u.split('#').next().unwrap_or("").to_string();
    after.contains('#') && before != after && base(before) == base(after)
}

/// The page's address as text for a reply, cut to a sane length.
pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let cut: String = s.chars().take(n.saturating_sub(1)).collect();
    format!("{cut}…")
}

/// The JSON value for a reply line: strings as they are, the rest as JSON.
pub fn value_text(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        Json::Null => "null".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webinspector::page::NetState;

    #[test]
    fn helper_calls_install_once_and_pass_arguments_as_json() {
        let js = helper_call(&json!({ "op": "click", "target": "a[href='x\"y']" }));
        assert!(js.starts_with("(function(){var M=window.__lumipane_web_v1;"));
        assert!(js.contains(r#"M.run({"op":"click","target":"a[href='x\"y']"})"#));
        assert!(js.contains("function () {"), "the helper source is embedded");
        assert_eq!(helper_result(json!({ "ok": true, "value": 5 })).unwrap(), json!(5));
        assert_eq!(helper_result(json!({ "ok": false, "error": "nothing matches" })).unwrap_err().to_string(), "nothing matches");
        assert!(helper_result(json!({})).is_err());
    }

    #[test]
    fn snapshot_nodes_are_parsed_and_printed_as_a_tree() {
        let snap = json!({
            "url": "https://example.com/", "title": "Example Domain", "truncated": false,
            "viewport": { "innerWidth": 390, "innerHeight": 664, "scrollX": 0, "scrollY": 0, "scale": 1 },
            "nodes": [
                { "ref": "e1", "role": "heading", "name": "Example Domain", "depth": 0, "level": 1, "rect": [24, 120, 342, 38] },
                { "ref": "e2", "role": "text", "name": "This domain is for use in examples.", "depth": 0, "rect": [24, 180, 342, 60.4] },
                { "ref": "e3", "role": "link", "name": "More information...", "depth": 1, "rect": [24, 260, 140, 20],
                  "href": "https://www.iana.org/domains/example" },
                { "ref": "e4", "role": "textbox", "name": "Email", "depth": 1, "value": "a\"b", "focused": true, "rect": [0, 0, 10, 10], "offscreen": true },
                { "ref": "e5", "role": "checkbox", "name": "Remember", "depth": 1, "checked": false, "disabled": true, "rect": [0, 0, 1, 1] }
            ]
        });
        let nodes = nodes(&snap).unwrap();
        assert_eq!(nodes.len(), 5);
        assert_eq!(nodes[1].rect, [24, 180, 342, 60]);
        let text = snapshot_text(&snap, &nodes);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "page \"Example Domain\" https://example.com/");
        assert!(lines[1].starts_with("viewport 390x664 css px"));
        assert_eq!(lines[2], "@e1 [heading] \"Example Domain\" level=1 (24,120 342x38)");
        assert_eq!(lines[4], "  @e3 [link] \"More information...\" href=https://www.iana.org/domains/example (24,260 140x20)");
        assert_eq!(lines[5], "  @e4 [textbox] \"Email\" value=\"a\\\"b\" focused (0,0 10x10) offscreen");
        assert_eq!(lines[6], "  @e5 [checkbox] \"Remember\" unchecked disabled (0,0 1x1)");
        assert!(super::nodes(&json!({ "nodes": [{ "role": "x" }] })).is_err());
        assert!(super::nodes(&json!({})).is_err());
    }

    #[test]
    fn logs_and_requests_print_one_line_each() {
        let e = LogEntry {
            seq: 4, level: "error".into(), source: "javascript".into(), text: "TypeError: x is undefined".into(),
            url: "https://a/app.js".into(), line: 10, column: 2, repeat: 1,
        };
        assert_eq!(log_line(&e), "[4] error javascript: TypeError: x is undefined (https://a/app.js:10:2)");
        let n = NetEntry {
            seq: 1, id: "1".into(), method: "GET".into(), url: "https://a/x".into(), kind: "Fetch".into(), status: Some(404),
            mime: "".into(), state: NetState::Finished, error: "".into(),
        };
        assert_eq!(net_line(&n), "GET 404 https://a/x [Fetch] finished");
        assert_eq!(net_json(&n)["state"], "finished");
    }

    #[test]
    fn base64_and_data_urls_decode() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVsbG8").unwrap(), b"hello");
        assert_eq!(data_url("data:image/png;base64,iVBORw0K").unwrap()[..4], [0x89, b'P', b'N', b'G']);
        assert!(data_url("data:text/plain,hi").is_err());
        assert!(base64("a$b").is_err());
    }

    #[test]
    fn pages_are_matched_across_redirects() {
        assert!(same_page("https://example.com", "https://example.com/"));
        assert!(same_page("http://example.com/a/", "https://www.example.com/a"));
        assert!(same_page("https://a.com/x?q=1", "https://a.com/x?q=1#top"));
        assert!(same_page("https://a.com/x", "https://a.com/x?utm=1"));
        assert!(!same_page("https://a.com/x?q=1", "https://a.com/x?q=2"));
        assert!(!same_page("https://a.com/x", "https://b.com/x"));
        assert!(!same_page("https://a.com/x", "https://a.com/y"));
        assert!(same_page("https://a.com:443/", "https://a.com/"));
        assert!(fragment_only("https://a/x", "https://a/x#b"));
        assert!(!fragment_only("https://a/x#b", "https://a/x#b"));
        assert!(!fragment_only("https://a/x", "https://a/y#b"));
    }

    #[test]
    fn values_print_plainly() {
        assert_eq!(value_text(&json!("Example")), "Example");
        assert_eq!(value_text(&json!({ "a": 1 })), "{\"a\":1}");
        assert_eq!(value_text(&Json::Null), "null");
        assert_eq!(short("abcdef", 4), "abc…");
    }
}
