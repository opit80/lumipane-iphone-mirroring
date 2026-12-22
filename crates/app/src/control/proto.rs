//! The pipe's line protocol. One request line from the terminal, one answer
//! line back: `ok <JSON object>` (its "message" is the plain-text answer,
//! the rest is `--json`'s data) or `error: <text>`.

use std::{path::PathBuf, time::Duration};

use serde_json::{Map, Value, json};

use super::screen::{Direction, Point};

/// The longest line either side accepts (a long address fits; garbage is
/// cut off there).
pub const MAX_LINE: usize = 256 * 1024;
/// The longest answer line (a page snapshot or a long text).
pub const MAX_REPLY: usize = 16 * 1024 * 1024;

/// Longest long press, swipe or scroll.
pub const MAX_GESTURE_MS: u32 = 10_000;

/// What a terminal asks the running Lumipane for. Points are in points
/// (see screen.rs).
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Open this http(s) address in Safari.
    OpenUrl(String),
    /// Open this http(s) address in a new Safari tab.
    OpenTab(String),
    /// A Safari Web Inspector command: its words, command first (webcli.rs).
    Web(Vec<String>),
    /// Bring this app (bundle id) to the front.
    Launch(String),
    /// Save the screen to this .png file (an absolute path).
    Screenshot(PathBuf),
    /// The connected phone.
    Status,
    /// Show the agent setup guide; its checks.
    Setup,
    Tap(Point),
    LongPress(Point, u32),
    Swipe(Point, Point, u32),
    /// A swipe through the middle: direction, fraction of the screen.
    Scroll(Direction, f64),
    /// Text for the focused field.
    Type(String),
    /// Tap, then type.
    Fill(Point, String),
    Key(Key),
    /// Put text on the iPhone's clipboard.
    ClipboardWrite(String),
}

/// A key or button by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Home,
    AppSwitcher,
    /// A keyboard key: its name and HID usage (page 7).
    Press(&'static str, u16),
    /// Command and a letter (the letter's usage).
    Cmd(char, u16),
}

/// Named keyboard keys (HID usages, page 7).
const KEYS: [(&str, u16); 12] = [
    ("enter", 0x28),
    ("return", 0x28),
    ("escape", 0x29),
    ("esc", 0x29),
    ("backspace", 0x2A),
    ("tab", 0x2B),
    ("space", 0x2C),
    ("delete", 0x4C),
    ("right", 0x4F),
    ("left", 0x50),
    ("down", 0x51),
    ("up", 0x52),
];

impl Key {
    pub fn parse(name: &str) -> Result<Self, String> {
        let name = name.trim().to_ascii_lowercase();
        match name.as_str() {
            "home" => return Ok(Self::Home),
            "app-switcher" => return Ok(Self::AppSwitcher),
            _ => {}
        }
        if let Some(&(n, usage)) = KEYS.iter().find(|k| k.0 == name) {
            return Ok(Self::Press(n, usage));
        }
        if let Some(letter) = name.strip_prefix("cmd+")
            && let &[c @ b'a'..=b'z'] = letter.as_bytes()
        {
            return Ok(Self::Cmd(c as char, 0x04 + (c - b'a') as u16));
        }
        let names: Vec<&str> = KEYS.iter().map(|k| k.0).collect();
        Err(format!("unknown key {name:?} (home, app-switcher, {}, cmd+a to cmd+z)", names.join(", ")))
    }

    pub fn name(&self) -> String {
        match self {
            Self::Home => "home".into(),
            Self::AppSwitcher => "app-switcher".into(),
            Self::Press(n, _) => (*n).into(),
            Self::Cmd(c, _) => format!("cmd+{c}"),
        }
    }
}

/// The answer: data with its "message", or the error text.
pub type Reply = Result<Value, String>;

/// A successful answer: `message` plus `data`'s fields.
pub fn done(message: impl Into<String>, data: Value) -> Value {
    let mut map = match data {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    map.insert("message".into(), Value::String(message.into()));
    Value::Object(map)
}

impl Request {
    /// How long the terminal waits for the answer.
    pub fn timeout(&self) -> Duration {
        let gesture = |ms: u32| Duration::from_millis(ms as u64) + Duration::from_secs(10);
        match self {
            // Web Inspector, then maybe the clipboard and a check.
            Self::OpenUrl(_) | Self::OpenTab(_) => Duration::from_secs(75),
            Self::Web(words) => super::webcli::parse(words).map_or(Duration::from_secs(10), |c| c.request.op.limit() + Duration::from_secs(5)),
            Self::Launch(_) | Self::Screenshot(_) | Self::Type(_) | Self::ClipboardWrite(_) => Duration::from_secs(20),
            Self::Fill(..) => Duration::from_secs(25),
            Self::Status => Duration::from_secs(5),
            // A Web Inspector check (it may have to connect first).
            Self::Setup => Duration::from_secs(40),
            Self::Tap(_) | Self::Key(_) => Duration::from_secs(10),
            Self::LongPress(_, ms) | Self::Swipe(_, _, ms) => gesture(*ms),
            Self::Scroll(..) => gesture(super::SCROLL_MS),
        }
    }

    /// The request line, newline included.
    pub fn encode(&self) -> Result<String, String> {
        let line = match self {
            Self::OpenUrl(url) => format!("open-url {url}"),
            Self::OpenTab(url) => format!("open-tab {url}"),
            // JSON keeps line breaks (in a script) off the line.
            Self::Web(words) => format!("web {}", serde_json::to_string(words).map_err(|e| e.to_string())?),
            Self::Launch(id) => format!("launch {id}"),
            Self::Screenshot(path) => format!("screenshot {}", path.to_str().ok_or("the path is not valid Unicode")?),
            Self::Status => "status".into(),
            Self::Setup => "setup".into(),
            Self::Tap(p) => format!("tap {} {}", p.x, p.y),
            Self::LongPress(p, ms) => format!("long-press {} {} {ms}", p.x, p.y),
            Self::Swipe(a, b, ms) => format!("swipe {} {} {} {} {ms}", a.x, a.y, b.x, b.y),
            Self::Scroll(d, amount) => format!("scroll {} {amount}", d.name()),
            Self::Type(text) => format!("type {text}"),
            Self::Fill(p, text) => format!("fill {} {} {text}", p.x, p.y),
            Self::Key(k) => format!("key {}", k.name()),
            Self::ClipboardWrite(text) => format!("clipboard-write {text}"),
        };
        if line.chars().any(char::is_control) {
            return Err("the text contains line breaks or control characters".into());
        }
        if line.len() >= MAX_LINE {
            return Err("the request is too long".into());
        }
        Ok(line + "\n")
    }

    /// One request line (without its newline).
    pub fn parse(line: &str) -> Result<Self, String> {
        if line.chars().any(char::is_control) {
            return Err("the request contains control characters".into());
        }
        let (command, arg) = line.split_once(' ').unwrap_or((line, ""));
        let missing = |what: &str| Err(format!("{command} needs {what}"));
        let words: Vec<&str> = arg.split_whitespace().collect();
        match command {
            "open-url" if arg.trim().is_empty() => missing("an address"),
            "open-url" => Ok(Self::OpenUrl(arg.trim().to_string())),
            "open-tab" if arg.trim().is_empty() => missing("an address"),
            "open-tab" => Ok(Self::OpenTab(arg.trim().to_string())),
            "web" => match serde_json::from_str::<Vec<String>>(arg) {
                Ok(words) if !words.is_empty() => Ok(Self::Web(words)),
                _ => missing("its words as a JSON array"),
            },
            "launch" => match words[..] {
                [id] => Ok(Self::Launch(id.to_string())),
                _ => missing("a bundle id"),
            },
            "screenshot" if arg.trim().is_empty() => missing("a file path"),
            "screenshot" => Ok(Self::Screenshot(PathBuf::from(arg))),
            "status" if words.is_empty() => Ok(Self::Status),
            "setup" if words.is_empty() => Ok(Self::Setup),
            "tap" => match words[..] {
                [x, y] => Ok(Self::Tap(point(x, y)?)),
                _ => missing("x y"),
            },
            "long-press" => match words[..] {
                [x, y, ms] => Ok(Self::LongPress(point(x, y)?, millis(ms)?)),
                _ => missing("x y ms"),
            },
            "swipe" => match words[..] {
                [x1, y1, x2, y2, ms] => Ok(Self::Swipe(point(x1, y1)?, point(x2, y2)?, millis(ms)?)),
                _ => missing("x1 y1 x2 y2 ms"),
            },
            "scroll" => match words[..] {
                [d, amount] => Ok(Self::Scroll(direction(d)?, fraction(amount)?)),
                _ => missing("a direction and an amount"),
            },
            "type" if arg.is_empty() => missing("some text"),
            "type" => Ok(Self::Type(arg.to_string())),
            "fill" => match arg.splitn(3, ' ').collect::<Vec<_>>()[..] {
                [x, y, text] if !text.is_empty() => Ok(Self::Fill(point(x, y)?, text.to_string())),
                _ => missing("x y text"),
            },
            "key" => match words[..] {
                [name] => Ok(Self::Key(Key::parse(name)?)),
                _ => missing("a key name"),
            },
            "clipboard-write" => Ok(Self::ClipboardWrite(arg.to_string())),
            _ => Err("unknown request".into()),
        }
    }
}

/// A position in points: two numbers, not negative.
pub fn point(x: &str, y: &str) -> Result<Point, String> {
    let n = |s: &str| {
        s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).ok_or_else(|| format!("{s:?} is not a screen position"))
    };
    Ok(Point { x: n(x)?, y: n(y)? })
}

pub fn millis(s: &str) -> Result<u32, String> {
    s.parse::<u32>()
        .ok()
        .filter(|ms| (1..=MAX_GESTURE_MS).contains(ms))
        .ok_or_else(|| format!("{s:?} is not a duration in ms (1 to {MAX_GESTURE_MS})"))
}

pub fn direction(s: &str) -> Result<Direction, String> {
    Direction::parse(s).ok_or_else(|| format!("{s:?} is not a direction (up, down, left, right)"))
}

/// A scroll amount: a fraction of the screen, above 0, at most 1.
pub fn fraction(s: &str) -> Result<f64, String> {
    s.parse::<f64>()
        .ok()
        .filter(|v| *v > 0.0 && *v <= 1.0)
        .ok_or_else(|| format!("{s:?} is not an amount (a fraction of the screen, above 0 and up to 1)"))
}

/// The answer line, newline included: always one line, whatever the text.
pub fn encode_reply(reply: &Reply) -> String {
    let line = match reply {
        // JSON escapes line breaks inside strings.
        Ok(data) => format!("ok {data}"),
        Err(e) => format!("error: {}", e.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>()),
    };
    if line.len() < MAX_REPLY {
        return line + "\n";
    }
    match reply {
        Ok(data) => {
            let message = data.get("message").and_then(Value::as_str).unwrap_or("done");
            let short = json!({ "message": message.chars().take(1000).collect::<String>() });
            format!("ok {short}\n")
        }
        Err(_) => {
            let mut cut = MAX_REPLY - 1;
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            format!("{}\n", &line[..cut])
        }
    }
}

/// An answer line (without its newline).
pub fn parse_reply(line: &str) -> Reply {
    let garbled = || "Lumipane sent a garbled answer".to_string();
    if let Some(data) = line.strip_prefix("ok ") {
        let data: Value = serde_json::from_str(data).map_err(|_| garbled())?;
        if data.get("message").and_then(Value::as_str).is_none() {
            return Err(garbled());
        }
        Ok(data)
    } else if let Some(text) = line.strip_prefix("error: ") {
        Err(text.to_string())
    } else {
        Err(garbled())
    }
}

/// Collects bytes up to the first newline, at most `limit` of them
/// ([`MAX_LINE`] for requests, [`MAX_REPLY`] for answers).
pub struct LineBuf {
    bytes: Vec<u8>,
    limit: usize,
}

impl Default for LineBuf {
    fn default() -> Self {
        Self::new(MAX_LINE)
    }
}

impl LineBuf {
    pub fn new(limit: usize) -> Self {
        Self { bytes: Vec::new(), limit }
    }

    /// Add what arrived: the finished line (without "\n" or "\r\n"), or why
    /// it is refused, once there is one. Bytes after the newline are dropped.
    pub fn push(&mut self, bytes: &[u8]) -> Option<Result<String, String>> {
        let end = bytes.iter().position(|&b| b == b'\n');
        self.bytes.extend_from_slice(&bytes[..end.unwrap_or(bytes.len())]);
        if self.bytes.len() >= self.limit {
            return Some(Err("the line is too long".into()));
        }
        end?;
        let mut line = std::mem::take(&mut self.bytes);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Some(String::from_utf8(line).map_err(|_| "the line is not UTF-8 text".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    #[test]
    fn requests_round_trip() {
        for r in [
            Request::OpenUrl("http://localhost:3000/a?b".into()),
            Request::Launch("com.apple.mobilesafari".into()),
            Request::Screenshot(PathBuf::from(r"C:\Users\me\shot 1.png")),
            Request::Status,
            Request::Setup,
            Request::Tap(p(12.5, 874.0)),
            Request::LongPress(p(1.0, 2.0), 800),
            Request::Swipe(p(200.0, 700.0), p(200.0, 100.0), 300),
            Request::Scroll(Direction::Down, 0.5),
            Request::Type(" Merhaba dünya, ışık! ".into()),
            Request::Fill(p(100.0, 200.0), "a b  c".into()),
            Request::Key(Key::Cmd('v', 0x19)),
            Request::Key(Key::AppSwitcher),
            Request::ClipboardWrite("kopya metin".into()),
            Request::OpenTab("https://example.com/".into()),
            Request::Web(vec!["eval".into(), "(() => {\n  return 1;\n})()".into(), "--tab".into(), "örnek".into()]),
            Request::Web(vec!["fill".into(), "@e2".into(), "a  b".into()]),
        ] {
            let line = r.encode().unwrap();
            assert!(line.ends_with('\n') && line.matches('\n').count() == 1, "{line:?}");
            assert_eq!(Request::parse(line.trim_end_matches('\n')).unwrap(), r);
        }
    }

    #[test]
    fn text_that_would_break_the_line_is_refused() {
        assert!(Request::Type("two\nlines".into()).encode().is_err());
        assert!(Request::OpenUrl("http://x/\nkey home".into()).encode().is_err());
        assert!(Request::Type("x".repeat(MAX_LINE)).encode().is_err());
    }

    #[test]
    fn garbage_requests_are_refused() {
        for line in [
            "", "open-url", "open-url ", "screenshot", "hello world", "OPEN-URL http://x/", "open-url\thttp://x/", "\u{0}\u{1}",
            "status now", "tap", "tap 1", "tap 1 2 3", "tap -1 5", "tap x 5", "tap NaN 5", "tap inf 5", "long-press 1 2",
            "long-press 1 2 0", "long-press 1 2 99999", "long-press 1 2 1.5", "swipe 1 2 3 4", "scroll down", "scroll sideways 0.5",
            "scroll down 0", "scroll down 1.5", "type", "fill 1 2", "fill 1 2 ", "fill a 2 x", "key", "key f13", "key cmd+",
            "key cmd+1", "key cmd+ab", "key home end", "launch", "launch a b", "open-tab", "web", "web []", "web snapshot", "web {}",
        ] {
            assert!(Request::parse(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn keys_by_name() {
        assert_eq!(Key::parse("Enter").unwrap(), Key::Press("enter", 0x28));
        assert_eq!(Key::parse("home").unwrap(), Key::Home);
        assert_eq!(Key::parse("cmd+L").unwrap(), Key::Cmd('l', 0x0F));
        assert_eq!(Key::parse("up").unwrap(), Key::Press("up", 0x52));
        assert!(Key::parse("f13").unwrap_err().contains("cmd+a to cmd+z"));
    }

    #[test]
    fn gestures_wait_long_enough() {
        assert!(Request::LongPress(p(1.0, 1.0), 5000).timeout() > Request::Tap(p(1.0, 1.0)).timeout());
        assert!(Request::Swipe(p(1.0, 1.0), p(2.0, 2.0), 10_000).timeout() > Duration::from_secs(15));
    }

    #[test]
    fn answers_are_one_line() {
        let ok = Ok(done("opened http://192.168.1.20:3000/", json!({ "url": "http://192.168.1.20:3000/" })));
        let line = encode_reply(&ok);
        assert!(line.starts_with("ok {") && line.ends_with("}\n") && line.matches('\n').count() == 1);
        assert_eq!(parse_reply(line.trim_end()), ok);
        let multiline = Ok(done("a\nb", Value::Null));
        assert_eq!(encode_reply(&multiline).matches('\n').count(), 1);
        assert_eq!(parse_reply(encode_reply(&multiline).trim_end()), multiline);
        assert_eq!(encode_reply(&Err("two\nlines\r".into())), "error: two lines \n");
        let long = encode_reply(&Err("é".repeat(MAX_REPLY)));
        assert!(long.len() <= MAX_REPLY && long.matches('\n').count() == 1);
        let huge = encode_reply(&Ok(done("big", json!({ "x": "y".repeat(MAX_REPLY) }))));
        assert!(huge.len() <= MAX_REPLY && parse_reply(huge.trim_end()).is_ok());
    }

    #[test]
    fn garbled_answers_are_errors() {
        assert_eq!(parse_reply("error: no iPhone connected"), Err("no iPhone connected".into()));
        for line in ["HTTP/1.1 200 OK", "", "ok", "ok not json", "ok {}", "ok [1]", "ok {\"message\": 5}"] {
            assert!(parse_reply(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn lines_are_collected_and_capped() {
        let mut b = LineBuf::default();
        assert_eq!(b.push(b"open-url ht"), None);
        assert_eq!(b.push(b"tp://x/\r\nextra"), Some(Ok("open-url http://x/".into())));
        let mut b = LineBuf::default();
        assert_eq!(b.push(&[0xff, 0xfe, b'\n']), Some(Err("the line is not UTF-8 text".into())));
        let mut b = LineBuf::new(8 * 1024);
        let chunk = [b'a'; 1024];
        let mut result = None;
        for _ in 0..16 {
            result = b.push(&chunk);
            if result.is_some() {
                break;
            }
        }
        assert_eq!(result, Some(Err("the line is too long".into())));
    }
}
