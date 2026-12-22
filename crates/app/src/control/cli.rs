//! The command line, in the style of Callstack's agent-device (what agents
//! already use for iOS simulators): `Lumipane.exe <command> [args] [--json]`.
//! Plain output is one line, `ok ...` or `error: ...`; `--json` prints
//! agent-device's envelope instead. Web page commands (Safari Web
//! Inspector) are recognised here and parsed in webcli.rs; `help` lists all.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::{
    proto::{self, Key, Request},
    webcli,
    web,
};

pub const SWIPE_MS: u32 = 300;
pub const LONG_PRESS_MS: u32 = 800;
pub const SCROLL_AMOUNT: f64 = 0.5;
/// The longest `wait`.
const MAX_WAIT_MS: u64 = 600_000;

/// `help`: the commands (details in docs/wiki/Terminal-and-AI-Agents.md).
pub const HELP: &str = "Lumipane.exe <command> [args] [--json]  (positions in points; elements: @e3, text=..., role=button Name, label=..., or CSS)
screen:  devices | open <url> [--new-tab] | open <bundle id> | screenshot [path] | tap <x> <y> | longpress <x> <y> [ms]
         swipe <x1> <y1> <x2> <y2> [ms] | scroll <up|down|left|right> [amount] | type <text> | fill <x> <y> <text>
         home | app-switcher | key <name> | clipboard write <text> | wait <ms>
setup:   setup  (shows the AI agents guide beside the mirror; says what is ready on the iPhone)
safari:  tabs | snapshot [-i] [--full] | click <element> [--real] | fill <element> <text> | get text|attrs|value <element>
         get url|title | is visible|hidden|exists|absent|editable|checked|focused <element> | is text <element> <text>
         find [text|label|role|selector] <query> [click | fill <text>] | wait text <text> [ms] | wait [absent] <element> [ms]
         logs [--since <n>] [--clear] | network log [--limit <n>] | eval <javascript> | screenshot --page [--full] [path]
         (web commands take --tab <id|part of address or title>; Settings > Apps > Safari > Advanced > Web Inspector on)";

/// What to do.
#[derive(Debug, PartialEq)]
pub enum Action {
    /// Ask the running Lumipane.
    Send(Request),
    /// Just wait (no Lumipane needed).
    Wait(u64),
    /// The command list (no Lumipane needed).
    Help,
}

/// A failed command: agent-device's error code, the text, the exit code.
#[derive(Debug, PartialEq)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
    pub exit: i32,
}

impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), exit: 1 }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("INVALID_ARGS", message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new("UNSUPPORTED_OPERATION", message)
    }

    pub fn not_running() -> Self {
        Self { code: "LUMIPANE_NOT_RUNNING", message: "Lumipane is not running".into(), exit: 2 }
    }

    /// An error the running Lumipane answered with.
    pub fn from_lumipane(message: String) -> Self {
        let code = if message == super::NO_IPHONE { "DEVICE_NOT_FOUND" } else { "COMMAND_FAILED" };
        Self::new(code, message)
    }
}

#[derive(Debug, PartialEq)]
pub struct Invocation {
    pub json: bool,
    pub action: Result<Action, Failure>,
}

/// The command line after the program name. None: not a control command
/// (the window starts as usual). `default_shot` names a screenshot when
/// no path is given.
pub fn parse(args: &[String], default_shot: impl FnOnce() -> PathBuf) -> Option<Invocation> {
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--json").collect();
    let (&command, tail) = rest.split_first()?;
    if command.starts_with('-') {
        return None;
    }
    Some(Invocation { json, action: action(command, tail, default_shot) })
}

fn action(command: &str, tail: &[&str], default_shot: impl FnOnce() -> PathBuf) -> Result<Action, Failure> {
    let send = |r: Request| Ok(Action::Send(r));
    let point = |x: &str, y: &str| proto::point(x, y).map_err(Failure::invalid);
    let millis = |s: &str| proto::millis(s).map_err(Failure::invalid);
    let usage = |text: &str| Err(Failure::invalid(format!("usage: {text}")));
    if webcli::is_web(command, tail) {
        return web_action(command, tail, default_shot);
    }
    match command {
        "open" => {
            let new_tab = tail.contains(&"--new-tab");
            let rest: Vec<&str> = tail.iter().copied().filter(|w| *w != "--new-tab").collect();
            match rest[..] {
                [target] if target.contains("://") && new_tab => send(Request::OpenTab(target.to_string())),
                [target] if target.contains("://") => send(Request::OpenUrl(target.to_string())),
                [target] if web::is_bundle_id(target) && !new_tab => send(Request::Launch(target.to_string())),
                [_] if !new_tab => Err(Failure::invalid("only URLs (http, https) and app bundle ids are supported")),
                _ => usage("open <url> [--new-tab] | open <bundle id>"),
            }
        }
        "screenshot" => {
            let (options, words) = options(tail, &["--out"])?;
            let path = match (options.first(), &words[..]) {
                (Some((_, path)), []) | (None, [path]) => PathBuf::from(path),
                (None, []) => default_shot(),
                _ => return usage("screenshot [path] | screenshot --out <path>"),
            };
            send(Request::Screenshot(path))
        }
        "press" | "tap" | "click" => match tail {
            [x, y] => send(Request::Tap(point(x, y)?)),
            _ => usage(&format!("{command} <x> <y> | {command} <@ref|selector> [--real]")),
        },
        "longpress" | "long-press" => {
            let (options, words) = options(tail, &["--duration-ms"])?;
            let ms = options.first().map(|(_, ms)| millis(ms)).transpose()?;
            match words[..] {
                [x, y] => send(Request::LongPress(point(x, y)?, ms.unwrap_or(LONG_PRESS_MS))),
                [x, y, d] if ms.is_none() => send(Request::LongPress(point(x, y)?, millis(d)?)),
                _ => usage(&format!("{command} <x> <y> [durationMs]")),
            }
        }
        "swipe" => {
            let (options, words) = options(tail, &["--duration-ms"])?;
            let ms = options.first().map(|(_, ms)| millis(ms)).transpose()?;
            match words[..] {
                [x1, y1, x2, y2] => send(Request::Swipe(point(x1, y1)?, point(x2, y2)?, ms.unwrap_or(SWIPE_MS))),
                [x1, y1, x2, y2, d] if ms.is_none() => send(Request::Swipe(point(x1, y1)?, point(x2, y2)?, millis(d)?)),
                _ => usage("swipe <x1> <y1> <x2> <y2> [--duration-ms <ms>]"),
            }
        }
        "scroll" => match tail {
            [d] => send(Request::Scroll(proto::direction(d).map_err(Failure::invalid)?, SCROLL_AMOUNT)),
            [d, amount] => send(Request::Scroll(
                proto::direction(d).map_err(Failure::invalid)?,
                proto::fraction(amount).map_err(Failure::invalid)?,
            )),
            _ => usage("scroll <up|down|left|right> [amount]"),
        },
        "type" => match tail.join(" ") {
            text if text.is_empty() => usage("type <text>"),
            text => send(Request::Type(text)),
        },
        "fill" => match tail {
            [x, y, text @ ..] if !text.is_empty() && !text.join(" ").is_empty() => {
                send(Request::Fill(point(x, y)?, text.join(" ")))
            }
            _ => usage("fill <x> <y> <text> | fill <@ref|selector> <text>"),
        },
        "home" if tail.is_empty() => send(Request::Key(Key::Home)),
        "app-switcher" if tail.is_empty() => send(Request::Key(Key::AppSwitcher)),
        "key" => match tail {
            [name] => send(Request::Key(Key::parse(name).map_err(Failure::invalid)?)),
            _ => usage("key <name>"),
        },
        "back" => Err(Failure::unsupported("back is not available on iOS")),
        "keyboard" => Err(Failure::unsupported("keyboard dismiss is not available through Lumipane")),
        "wait" => match (tail.first().map(|ms| ms.parse::<u64>()), tail.len()) {
            (Some(Ok(ms)), 1) if ms <= MAX_WAIT_MS => Ok(Action::Wait(ms)),
            (Some(Ok(_)), 1) => Err(Failure::invalid(format!("wait at most {MAX_WAIT_MS} ms"))),
            _ => usage("wait <ms>"),
        },
        "help" if tail.is_empty() => Ok(Action::Help),
        "devices" if tail.is_empty() => send(Request::Status),
        "setup" if tail.is_empty() => send(Request::Setup),
        "device" if tail.is_empty() || tail == ["status"] => send(Request::Status),
        "clipboard" => match tail {
            ["write", text @ ..] if !text.is_empty() => send(Request::ClipboardWrite(text.join(" "))),
            ["write"] => usage("clipboard write <text>"),
            ["read"] => Err(Failure::unsupported("clipboard read is not supported by Lumipane yet")),
            _ => usage("clipboard read | clipboard write <text>"),
        },
        _ => Err(Failure::unsupported("not supported by Lumipane yet")),
    }
}

/// A web command: checked here, sent as its words; `screenshot --page`
/// gets its file named (the running Lumipane has its own working folder).
fn web_action(command: &str, tail: &[&str], default_shot: impl FnOnce() -> PathBuf) -> Result<Action, Failure> {
    let mut words: Vec<String> = std::iter::once(command).chain(tail.iter().copied()).map(String::from).collect();
    let parsed = webcli::parse(&words).map_err(Failure::invalid)?;
    if command == "screenshot" {
        let mut options: Vec<String> = Vec::new();
        let mut it = tail.iter();
        while let Some(&w) = it.next() {
            match w {
                "--out" => {
                    it.next();
                }
                "--tab" => options.extend(["--tab".to_string(), it.next().map(|s| s.to_string()).unwrap_or_default()]),
                w if w.starts_with("--") => options.push(w.to_string()),
                _ => {}
            }
        }
        let path = parsed.path.filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(default_shot);
        let path = std::path::absolute(&path).map_err(|e| Failure::invalid(format!("{}: {e}", path.display())))?;
        let path = path.to_str().ok_or_else(|| Failure::invalid("the path is not valid Unicode"))?.to_string();
        words = std::iter::once("screenshot".to_string()).chain(options).chain(["--out".to_string(), path]).collect();
    }
    Ok(Action::Send(Request::Web(words)))
}

/// Options found (name, value), and the other words.
type Split<'a> = (Vec<(&'a str, &'a str)>, Vec<&'a str>);

/// Split `--name value` options (only `allowed` ones) from the words.
fn options<'a>(tail: &[&'a str], allowed: &[&str]) -> Result<Split<'a>, Failure> {
    let (mut found, mut words) = (Vec::new(), Vec::new());
    let mut it = tail.iter();
    while let Some(&a) = it.next() {
        if a.starts_with("--") {
            if !allowed.contains(&a) {
                return Err(Failure::invalid(format!("unknown option {a}")));
            }
            let value = it.next().ok_or_else(|| Failure::invalid(format!("{a} needs a value")))?;
            if found.iter().any(|(n, _)| *n == a) {
                return Err(Failure::invalid(format!("{a} given twice")));
            }
            found.push((a, *value));
        } else {
            words.push(a);
        }
    }
    Ok((found, words))
}

/// What to print.
pub fn render(json: bool, result: &Result<Value, Failure>) -> String {
    match (json, result) {
        (false, Ok(data)) => format!("ok {}", data.get("message").and_then(Value::as_str).unwrap_or("done")),
        (false, Err(f)) => format!("error: {}", f.message),
        (true, Ok(data)) => json!({ "success": true, "data": data }).to_string(),
        (true, Err(f)) => json!({ "success": false, "error": { "code": f.code, "message": f.message } }).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::screen::{Direction, Point};

    fn run(line: &str) -> Option<Invocation> {
        let args: Vec<String> = line.split(' ').filter(|s| !s.is_empty()).map(String::from).collect();
        parse(&args, || PathBuf::from(r"C:\Temp\default.png"))
    }

    fn sent(line: &str) -> Request {
        match run(line).unwrap().action {
            Ok(Action::Send(r)) => r,
            other => panic!("{line}: {other:?}"),
        }
    }

    fn failed(line: &str) -> Failure {
        match run(line).unwrap().action {
            Err(f) => f,
            other => panic!("{line}: {other:?}"),
        }
    }

    fn p(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    #[test]
    fn window_launches_are_not_commands() {
        assert_eq!(run(""), None);
        assert_eq!(run("--overlay"), None);
        assert_eq!(run("--console --vsync"), None);
        assert_eq!(run("--json"), None);
        assert_eq!(run("--open-url http://x/"), None);
    }

    #[test]
    fn commands_and_their_aliases() {
        assert_eq!(sent("open http://localhost:3000/"), Request::OpenUrl("http://localhost:3000/".into()));
        assert_eq!(sent("open com.apple.mobilesafari"), Request::Launch("com.apple.mobilesafari".into()));
        assert_eq!(sent("screenshot"), Request::Screenshot(r"C:\Temp\default.png".into()));
        assert_eq!(sent("screenshot shot.png"), Request::Screenshot("shot.png".into()));
        assert_eq!(sent("screenshot --out shot.png"), Request::Screenshot("shot.png".into()));
        for c in ["press", "tap", "click"] {
            assert_eq!(sent(&format!("{c} 201 437.5")), Request::Tap(p(201.0, 437.5)));
        }
        for c in ["longpress", "long-press"] {
            assert_eq!(sent(&format!("{c} 10 20")), Request::LongPress(p(10.0, 20.0), 800));
            assert_eq!(sent(&format!("{c} 10 20 1500")), Request::LongPress(p(10.0, 20.0), 1500));
            assert_eq!(sent(&format!("{c} 10 20 --duration-ms 1200")), Request::LongPress(p(10.0, 20.0), 1200));
        }
        assert_eq!(sent("swipe 200 700 200 100"), Request::Swipe(p(200.0, 700.0), p(200.0, 100.0), 300));
        assert_eq!(sent("swipe 200 700 200 100 --duration-ms 800"), Request::Swipe(p(200.0, 700.0), p(200.0, 100.0), 800));
        assert_eq!(sent("swipe --duration-ms 800 200 700 200 100"), Request::Swipe(p(200.0, 700.0), p(200.0, 100.0), 800));
        assert_eq!(sent("swipe 200 700 200 100 450"), Request::Swipe(p(200.0, 700.0), p(200.0, 100.0), 450));
        assert_eq!(sent("scroll down"), Request::Scroll(Direction::Down, 0.5));
        assert_eq!(sent("scroll Left 0.8"), Request::Scroll(Direction::Left, 0.8));
        assert_eq!(sent("type Merhaba dünya"), Request::Type("Merhaba dünya".into()));
        assert_eq!(sent("fill 100 200 ali@example.com"), Request::Fill(p(100.0, 200.0), "ali@example.com".into()));
        assert_eq!(sent("fill 100 200 two words"), Request::Fill(p(100.0, 200.0), "two words".into()));
        assert_eq!(sent("home"), Request::Key(Key::Home));
        assert_eq!(sent("app-switcher"), Request::Key(Key::AppSwitcher));
        assert_eq!(sent("key cmd+a"), Request::Key(Key::Cmd('a', 0x04)));
        assert_eq!(sent("devices"), Request::Status);
        assert_eq!(sent("device"), Request::Status);
        assert_eq!(sent("device status"), Request::Status);
        assert_eq!(sent("setup"), Request::Setup);
        assert_eq!(sent("clipboard write hello there"), Request::ClipboardWrite("hello there".into()));
        assert_eq!(run("wait 500").unwrap().action, Ok(Action::Wait(500)));
        assert_eq!(run("help").unwrap().action, Ok(Action::Help));
    }

    #[test]
    fn web_commands_go_as_their_words() {
        let web = |words: &[&str]| Request::Web(words.iter().map(|w| w.to_string()).collect());
        assert_eq!(sent("open https://example.com --new-tab"), Request::OpenTab("https://example.com".into()));
        assert_eq!(sent("snapshot -i"), web(&["snapshot", "-i"]));
        assert_eq!(sent("click @e3"), web(&["click", "@e3"]));
        assert_eq!(sent("tap @e3 --real"), web(&["tap", "@e3", "--real"]));
        assert_eq!(sent("fill #q hello world"), web(&["fill", "#q", "hello", "world"]));
        assert_eq!(sent("wait text Done 3000"), web(&["wait", "text", "Done", "3000"]));
        assert_eq!(sent("network log --limit 5"), web(&["network", "log", "--limit", "5"]));
        assert_eq!(sent("eval document.title --tab wiki"), web(&["eval", "document.title", "--tab", "wiki"]));
        // A page screenshot is named here, with an absolute path.
        let Request::Web(words) = sent("screenshot --page --full --tab wiki") else { panic!() };
        assert_eq!(words[..5], ["screenshot", "--page", "--full", "--tab", "wiki"]);
        assert_eq!(words[5], "--out");
        assert!(std::path::Path::new(&words[6]).is_absolute() && words[6].ends_with("default.png"), "{words:?}");
        let Request::Web(words) = sent("screenshot --page page.png") else { panic!() };
        assert!(words[3].ends_with("page.png") && std::path::Path::new(&words[3]).is_absolute(), "{words:?}");
        // What the running Lumipane reads back is the same command.
        let c = super::webcli::parse(&words).unwrap();
        assert_eq!(c.path.as_deref(), Some(std::path::Path::new(&words[3])));
    }

    #[test]
    fn json_can_go_anywhere() {
        let i = run("--json home").unwrap();
        assert!(i.json && i.action == Ok(Action::Send(Request::Key(Key::Home))));
        let i = run("tap 1 2 --json").unwrap();
        assert!(i.json && i.action == Ok(Action::Send(Request::Tap(p(1.0, 2.0)))));
        assert!(!run("home").unwrap().json);
    }

    #[test]
    fn bad_arguments_are_invalid() {
        for line in [
            "open", "open a b", "open Safari", "open localhost:3000", "tap", "tap 1", "tap 1 2 3", "tap -1 5", "press x y",
            "longpress 1 2 0", "longpress 1 2 3 4", "longpress 1 2 500 --duration-ms 600", "swipe 1 2 3", "swipe 1 2 3 4 --duration-ms",
            "swipe 1 2 3 4 --speed 5", "swipe 1 2 3 4 --duration-ms 1 --duration-ms 2", "scroll", "scroll sideways", "scroll down 0",
            "scroll down 2", "type", "fill 1 2", "fill @e1", "snapshot -x", "tap #a #b", "get text", "open --new-tab", "open com.apple.x --new-tab", "key", "key f13", "wait", "wait 999999999", "screenshot a b",
            "screenshot x.png --out y.png", "clipboard", "clipboard write", "click 12", "screenshot --page a b",
        ] {
            assert_eq!(failed(line).code, "INVALID_ARGS", "{line}");
            assert_eq!(failed(line).exit, 1, "{line}");
        }
    }

    #[test]
    fn what_lumipane_cannot_do_says_so() {
        assert_eq!(failed("back"), Failure::unsupported("back is not available on iOS"));
        assert_eq!(failed("keyboard dismiss").code, "UNSUPPORTED_OPERATION");
        assert_eq!(failed("clipboard read").code, "UNSUPPORTED_OPERATION");
        for line in ["alert accept", "alert dismiss"] {
            assert_eq!(failed(line), Failure::unsupported("not supported by Lumipane yet"), "{line}");
        }
    }

    #[test]
    fn output_is_one_line_plain_or_agent_device_json() {
        let parsed = |s: String| -> Value {
            assert!(!s.contains('\n'));
            serde_json::from_str(&s).unwrap()
        };
        let ok = Ok(proto::done("pressed home", json!({ "key": "home" })));
        assert_eq!(render(false, &ok), "ok pressed home");
        assert_eq!(parsed(render(true, &ok)), json!({ "success": true, "data": { "key": "home", "message": "pressed home" } }));
        let err = Err(Failure::from_lumipane(crate::control::NO_IPHONE.into()));
        assert_eq!(render(false, &err), "error: no iPhone connected");
        assert_eq!(
            parsed(render(true, &err)),
            json!({ "success": false, "error": { "code": "DEVICE_NOT_FOUND", "message": "no iPhone connected" } })
        );
        assert_eq!(Failure::from_lumipane("x".into()).code, "COMMAND_FAILED");
        assert_eq!(render(false, &Err(Failure::not_running())), "error: Lumipane is not running");
        assert_eq!(Failure::not_running().exit, 2);
    }
}
