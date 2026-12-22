//! One attached page: the WebKit inspector protocol (JSON) on top of
//! `_rpc_forwardSocketData:`. Since iOS 12.2 pages speak through targets:
//! every command is wrapped in `Target.sendMessageToTarget`, answers and
//! events come back in `Target.dispatchMessageFromTarget`, and a navigation
//! to another process swaps the target (`Target.didCommitProvisionalTarget`).
//! No I/O here: text in, text out, so it can be tested with scripted streams.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{Value as Json, json};

/// Console messages kept per page.
pub const CONSOLE_KEEP: usize = 500;
/// Requests kept per page.
pub const NETWORK_KEEP: usize = 300;
/// Longest console text kept.
const TEXT_KEEP: usize = 4000;
/// Domains turned on for every target, for the buffers and navigations.
pub const DOMAINS: [&str; 3] = ["Console.enable", "Network.enable", "Page.enable"];

/// A console message (errors and exceptions included).
#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    pub seq: u64,
    pub level: String,
    pub source: String,
    pub text: String,
    pub url: String,
    pub line: u64,
    pub column: u64,
    pub repeat: u64,
}

/// A request seen by the Network domain.
#[derive(Debug, Clone, PartialEq)]
pub struct NetEntry {
    pub seq: u64,
    pub id: String,
    pub method: String,
    pub url: String,
    pub kind: String,
    pub status: Option<u64>,
    pub mime: String,
    pub state: NetState,
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetState {
    Pending,
    Finished,
    Failed,
    Canceled,
    Redirected,
}

impl NetState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::Redirected => "redirected",
        }
    }
}

/// A command's answer: its `result`, or the protocol error's text.
pub type Answer = Result<Json, String>;

pub struct PageSession {
    pub app: String,
    pub page: u64,
    /// Our sender (and session) identifier for this attachment.
    pub sender: String,
    pub attached: bool,
    /// Speaks through targets (Target.targetCreated seen).
    pub wrapped: bool,
    /// The committed target commands go to.
    pub target: Option<String>,
    /// Targets that appeared and need their domains turned on.
    pub fresh_targets: Vec<String>,
    next: u64,
    /// Outer Target.sendMessageToTarget ids -> the wrapped command's id.
    outer: HashMap<u64, u64>,
    replies: HashMap<u64, Answer>,
    /// Commands whose answers nobody waits for.
    ignored: HashSet<u64>,
    pub console: VecDeque<LogEntry>,
    pub network: VecDeque<NetEntry>,
    seq: u64,
    /// Main-frame navigations and target swaps seen.
    pub navigations: u64,
    pub url: String,
    pub title: String,
}

fn cut(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

impl PageSession {
    pub fn new(app: &str, page: u64, sender: String) -> Self {
        Self {
            app: app.into(),
            page,
            sender,
            attached: false,
            wrapped: false,
            target: None,
            fresh_targets: Vec::new(),
            next: 1,
            outer: HashMap::new(),
            replies: HashMap::new(),
            ignored: HashSet::new(),
            console: VecDeque::new(),
            network: VecDeque::new(),
            seq: 0,
            navigations: 0,
            url: String::new(),
            title: String::new(),
        }
    }

    /// A new attachment (after a reconnect): new sender, targets forgotten,
    /// buffers kept.
    pub fn reattach(&mut self, sender: String) {
        self.sender = sender;
        self.attached = false;
        self.wrapped = false;
        self.target = None;
        self.fresh_targets.clear();
        self.outer.clear();
        self.replies.clear();
        self.ignored.clear();
    }

    /// The connection went away.
    pub fn detached(&mut self) {
        self.attached = false;
        self.target = None;
        self.outer.clear();
        self.replies.clear();
    }

    /// Protocol text for `method` (to `target`, or the committed one) and
    /// the id its answer will carry.
    pub fn command(&mut self, method: &str, params: Json, target: Option<&str>) -> (u64, String) {
        let id = self.next;
        self.next += 1;
        let inner = json!({ "id": id, "method": method, "params": params });
        let target = target.map(str::to_string).or_else(|| self.target.clone());
        let text = match target.filter(|_| self.wrapped) {
            Some(t) => {
                let oid = self.next;
                self.next += 1;
                self.outer.insert(oid, id);
                json!({ "id": oid, "method": "Target.sendMessageToTarget", "params": { "targetId": t, "message": inner.to_string() } })
                    .to_string()
            }
            None => inner.to_string(),
        };
        (id, text)
    }

    /// A command nobody waits for (its answer is dropped).
    pub fn command_ignored(&mut self, method: &str, params: Json, target: Option<&str>) -> String {
        let (id, text) = self.command(method, params, target);
        self.ignored.insert(id);
        text
    }

    /// The answer to `id`, once it came.
    pub fn take_reply(&mut self, id: u64) -> Option<Answer> {
        self.replies.remove(&id)
    }

    /// Answers nobody waits for any more (a new command starts).
    pub fn clear_replies(&mut self) {
        self.replies.clear();
        self.outer.clear();
    }

    /// Forget a command (timed out).
    pub fn forget(&mut self, id: u64) {
        self.replies.remove(&id);
        self.ignored.insert(id);
    }

    /// Text from the page.
    pub fn receive(&mut self, text: &str) {
        let Ok(j) = serde_json::from_str::<Json>(text) else {
            tracing::debug!("webinspector: unreadable page message ({} bytes)", text.len());
            return;
        };
        if j["method"] == "Target.dispatchMessageFromTarget" {
            let inner = j["params"]["message"].as_str().and_then(|m| serde_json::from_str::<Json>(m).ok());
            if let Some(inner) = inner {
                self.inner(inner);
            }
            return;
        }
        if let Some(oid) = j.get("id").and_then(Json::as_u64)
            && let Some(id) = self.outer.remove(&oid)
        {
            // The wrapper's own answer: only an error matters (then the
            // wrapped command will never be answered).
            if let Some(e) = j.get("error") {
                self.reply(id, Err(error_text(e)));
            }
            return;
        }
        match j["method"].as_str() {
            Some("Target.targetCreated") => {
                let info = &j["params"]["targetInfo"];
                let Some(id) = info["targetId"].as_str() else { return };
                self.wrapped = true;
                if info["isProvisional"] == true {
                    tracing::debug!("webinspector: provisional target");
                    self.fresh_targets.push(id.to_string());
                } else if self.target.is_none() || info["type"] == "page" {
                    self.target = Some(id.to_string());
                    self.fresh_targets.push(id.to_string());
                }
            }
            Some("Target.didCommitProvisionalTarget") => {
                if let Some(new) = j["params"]["newTargetId"].as_str() {
                    tracing::debug!("webinspector: target swapped after a navigation");
                    if !self.fresh_targets.iter().any(|t| t == new) && self.target.as_deref() != Some(new) {
                        self.fresh_targets.push(new.to_string());
                    }
                    self.target = Some(new.to_string());
                    self.navigations += 1;
                }
            }
            Some("Target.targetDestroyed") => {
                let gone = j["params"]["targetId"].as_str();
                if gone.is_some() && self.target.as_deref() == gone {
                    self.target = None;
                }
                self.fresh_targets.retain(|t| Some(t.as_str()) != gone);
            }
            // Not wrapped (old protocol): answers and events come as is.
            _ => self.inner(j),
        }
    }

    fn reply(&mut self, id: u64, answer: Answer) {
        if !self.ignored.remove(&id) {
            self.replies.insert(id, answer);
        }
    }

    fn inner(&mut self, j: Json) {
        if let Some(id) = j.get("id").and_then(Json::as_u64) {
            let answer = match j.get("error") {
                Some(e) => Err(error_text(e)),
                None => Ok(j.get("result").cloned().unwrap_or(Json::Null)),
            };
            self.reply(id, answer);
            return;
        }
        let Some(method) = j["method"].as_str() else { return };
        let p = &j["params"];
        match method {
            "Console.messageAdded" => {
                let m = &p["message"];
                self.seq += 1;
                let s = |k: &str| m[k].as_str().unwrap_or("").to_string();
                let entry = LogEntry {
                    seq: self.seq,
                    level: s("level"),
                    source: s("source"),
                    text: cut(m["text"].as_str().unwrap_or(""), TEXT_KEEP),
                    url: s("url"),
                    line: m["line"].as_u64().unwrap_or(0),
                    column: m["column"].as_u64().unwrap_or(0),
                    repeat: m["repeatCount"].as_u64().unwrap_or(1).max(1),
                };
                push(&mut self.console, entry, CONSOLE_KEEP);
            }
            "Console.messageRepeatCountUpdated" => {
                if let (Some(last), Some(count)) = (self.console.back_mut(), p["count"].as_u64()) {
                    last.repeat = count;
                }
            }
            "Network.requestWillBeSent" => {
                let id = p["requestId"].as_str().unwrap_or("").to_string();
                if p.get("redirectResponse").is_some_and(|r| !r.is_null())
                    && let Some(e) = self.request(&id)
                {
                    e.status = p["redirectResponse"]["status"].as_u64();
                    e.state = NetState::Redirected;
                }
                self.seq += 1;
                let r = &p["request"];
                let entry = NetEntry {
                    seq: self.seq,
                    id,
                    method: r["method"].as_str().unwrap_or("GET").to_string(),
                    url: r["url"].as_str().unwrap_or("").to_string(),
                    kind: p["type"].as_str().unwrap_or("").to_string(),
                    status: None,
                    mime: String::new(),
                    state: NetState::Pending,
                    error: String::new(),
                };
                push(&mut self.network, entry, NETWORK_KEEP);
            }
            "Network.responseReceived" => {
                let id = p["requestId"].as_str().unwrap_or("");
                if let Some(e) = self.request(id) {
                    e.status = p["response"]["status"].as_u64();
                    e.mime = p["response"]["mimeType"].as_str().unwrap_or("").to_string();
                    if e.kind.is_empty() {
                        e.kind = p["type"].as_str().unwrap_or("").to_string();
                    }
                }
            }
            "Network.loadingFinished" => {
                if let Some(e) = self.request(p["requestId"].as_str().unwrap_or("")) {
                    e.state = NetState::Finished;
                }
            }
            "Network.loadingFailed" => {
                if let Some(e) = self.request(p["requestId"].as_str().unwrap_or("")) {
                    e.state = if p["canceled"] == true { NetState::Canceled } else { NetState::Failed };
                    e.error = p["errorText"].as_str().unwrap_or("").to_string();
                }
            }
            "Page.frameNavigated" => {
                let f = &p["frame"];
                if f.get("parentId").is_none_or(Json::is_null) {
                    self.url = f["url"].as_str().unwrap_or("").to_string();
                    self.navigations += 1;
                }
            }
            _ => {}
        }
    }

    /// The latest entry for a request id (redirects reuse it).
    fn request(&mut self, id: &str) -> Option<&mut NetEntry> {
        self.network.iter_mut().rev().find(|e| e.id == id && e.state != NetState::Redirected)
    }

    /// Console messages after `since`.
    pub fn logs_since(&self, since: u64) -> impl Iterator<Item = &LogEntry> {
        self.console.iter().filter(move |e| e.seq > since)
    }

    pub fn clear_logs(&mut self) {
        self.console.clear();
    }
}

fn push<T>(ring: &mut VecDeque<T>, item: T, keep: usize) {
    if ring.len() == keep {
        ring.pop_front();
    }
    ring.push_back(item);
}

fn error_text(e: &Json) -> String {
    e["message"].as_str().map(str::to_string).unwrap_or_else(|| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_target(target: &str, inner: Json) -> String {
        json!({ "method": "Target.dispatchMessageFromTarget", "params": { "targetId": target, "message": inner.to_string() } })
            .to_string()
    }

    fn session() -> PageSession {
        let mut s = PageSession::new("PID:1", 1, "S".into());
        s.receive(&json!({ "method": "Target.targetCreated", "params": { "targetInfo": { "targetId": "page-1", "type": "page" } } }).to_string());
        s
    }

    #[test]
    fn commands_are_wrapped_for_the_committed_target_and_answers_unwrapped() {
        let mut s = session();
        assert!(s.wrapped);
        assert_eq!(s.target.as_deref(), Some("page-1"));
        assert_eq!(s.fresh_targets, ["page-1"]);
        let (id, text) = s.command("Runtime.evaluate", json!({ "expression": "1+1" }), None);
        let outer: Json = serde_json::from_str(&text).unwrap();
        assert_eq!(outer["method"], "Target.sendMessageToTarget");
        assert_eq!(outer["params"]["targetId"], "page-1");
        let inner: Json = serde_json::from_str(outer["params"]["message"].as_str().unwrap()).unwrap();
        assert_eq!((inner["id"].as_u64(), inner["method"].as_str()), (Some(id), Some("Runtime.evaluate")));
        // The wrapper's ack, then the real answer.
        s.receive(&json!({ "id": outer["id"], "result": {} }).to_string());
        assert_eq!(s.take_reply(id), None);
        s.receive(&from_target("page-1", json!({ "id": id, "result": { "result": { "type": "number", "value": 2 } } })));
        assert_eq!(s.take_reply(id).unwrap().unwrap()["result"]["value"], 2);
    }

    #[test]
    fn a_failed_wrapper_fails_the_wrapped_command() {
        let mut s = session();
        let (id, text) = s.command("Page.navigate", json!({ "url": "https://x/" }), None);
        let outer: Json = serde_json::from_str(&text).unwrap();
        s.receive(&json!({ "id": outer["id"], "error": { "code": -32000, "message": "Missing target for given targetId" } }).to_string());
        assert_eq!(s.take_reply(id), Some(Err("Missing target for given targetId".into())));
    }

    #[test]
    fn a_cross_process_navigation_swaps_the_target() {
        let mut s = session();
        s.fresh_targets.clear();
        s.receive(&json!({ "method": "Target.targetCreated", "params": { "targetInfo": { "targetId": "page-2", "type": "page", "isProvisional": true } } }).to_string());
        assert_eq!(s.target.as_deref(), Some("page-1"), "provisional targets are not used yet");
        assert_eq!(s.fresh_targets, ["page-2"], "but their domains get turned on");
        s.receive(&json!({ "method": "Target.didCommitProvisionalTarget", "params": { "oldTargetId": "page-1", "newTargetId": "page-2" } }).to_string());
        s.receive(&json!({ "method": "Target.targetDestroyed", "params": { "targetId": "page-1" } }).to_string());
        assert_eq!(s.target.as_deref(), Some("page-2"));
        assert_eq!(s.navigations, 1);
        let (_, text) = s.command("Runtime.evaluate", json!({}), None);
        assert!(text.contains("page-2"));
    }

    #[test]
    fn ignored_answers_are_dropped() {
        let mut s = session();
        let text = s.command_ignored("Console.enable", json!({}), Some("page-1"));
        let inner_id = {
            let outer: Json = serde_json::from_str(&text).unwrap();
            let inner: Json = serde_json::from_str(outer["params"]["message"].as_str().unwrap()).unwrap();
            inner["id"].as_u64().unwrap()
        };
        s.receive(&from_target("page-1", json!({ "id": inner_id, "result": {} })));
        assert_eq!(s.take_reply(inner_id), None);
    }

    #[test]
    fn unwrapped_pages_talk_directly() {
        let mut s = PageSession::new("PID:1", 1, "S".into());
        let (id, text) = s.command("Runtime.evaluate", json!({}), None);
        assert!(!text.contains("sendMessageToTarget"));
        s.receive(&json!({ "id": id, "error": { "message": "nope" } }).to_string());
        assert_eq!(s.take_reply(id), Some(Err("nope".into())));
    }

    #[test]
    fn console_and_network_events_fill_the_buffers() {
        let mut s = session();
        let console = |text: &str, level: &str| {
            from_target(
                "page-1",
                json!({ "method": "Console.messageAdded", "params": { "message": {
                    "source": "javascript", "level": level, "text": text, "url": "https://x/app.js", "line": 12, "column": 3 } } }),
            )
        };
        s.receive(&console("hello", "log"));
        s.receive(&console("boom", "error"));
        s.receive(&from_target("page-1", json!({ "method": "Console.messageRepeatCountUpdated", "params": { "count": 3 } })));
        assert_eq!(s.console.len(), 2);
        assert_eq!((s.console[1].level.as_str(), s.console[1].line, s.console[1].repeat), ("error", 12, 3));
        assert_eq!(s.logs_since(s.console[0].seq).count(), 1);
        let net = |m: &str, p: Json| from_target("page-1", json!({ "method": m, "params": p }));
        s.receive(&net("Network.requestWillBeSent", json!({ "requestId": "1", "request": { "url": "http://a/", "method": "GET" }, "type": "Document" })));
        s.receive(&net(
            "Network.requestWillBeSent",
            json!({ "requestId": "1", "request": { "url": "https://a/", "method": "GET" }, "redirectResponse": { "status": 301 } }),
        ));
        s.receive(&net("Network.responseReceived", json!({ "requestId": "1", "response": { "status": 200, "mimeType": "text/html" } })));
        s.receive(&net("Network.loadingFinished", json!({ "requestId": "1" })));
        s.receive(&net("Network.requestWillBeSent", json!({ "requestId": "2", "request": { "url": "https://a/x.js", "method": "POST" } })));
        s.receive(&net("Network.loadingFailed", json!({ "requestId": "2", "errorText": "cancelled", "canceled": true })));
        let got: Vec<_> = s.network.iter().map(|e| (e.url.as_str(), e.status, e.state)).collect();
        assert_eq!(
            got,
            [
                ("http://a/", Some(301), NetState::Redirected),
                ("https://a/", Some(200), NetState::Finished),
                ("https://a/x.js", None, NetState::Canceled)
            ]
        );
        for i in 0..CONSOLE_KEEP + 5 {
            s.receive(&console(&format!("m{i}"), "log"));
        }
        assert_eq!(s.console.len(), CONSOLE_KEEP);
    }

    #[test]
    fn main_frame_navigations_are_counted() {
        let mut s = session();
        s.receive(&from_target("page-1", json!({ "method": "Page.frameNavigated", "params": { "frame": { "id": "1", "url": "https://b/" } } })));
        s.receive(&from_target("page-1", json!({ "method": "Page.frameNavigated", "params": { "frame": { "id": "2", "parentId": "1", "url": "https://ad/" } } })));
        assert_eq!((s.navigations, s.url.as_str()), (1, "https://b/"));
    }
}
