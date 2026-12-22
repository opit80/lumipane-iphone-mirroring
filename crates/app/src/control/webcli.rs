//! The web commands' arguments (Safari Web Inspector, device webinspector.rs).
//! The terminal checks them, sends the words as they are (a JSON array on
//! the pipe), and the running Lumipane reads them again with the same
//! parser, so both sides agree.
//!
//! Elements are `@e3` (a ref from the last `snapshot` or `find`), `text=...`,
//! `role=button [name]`, `label=...`, or a CSS selector.

use std::{path::PathBuf, time::Duration};

use device::webinspector::{Check, FindAction, FindBy, Get, Op, Request, Until};

/// `wait` for an element or text, unless told otherwise.
pub const WAIT_MS: u64 = 10_000;
/// The longest `wait`.
pub const MAX_WAIT_MS: u64 = 600_000;
/// `network log` lines, unless told otherwise.
pub const NETWORK_LIMIT: usize = 50;

/// A parsed web command.
#[derive(Debug, Clone, PartialEq)]
pub struct WebCommand {
    pub request: Request,
    /// `click --real`: a real tap at the element (HID), not a JavaScript click.
    pub real: bool,
    /// `screenshot --page`: where the PNG goes (empty: not named yet).
    pub path: Option<PathBuf>,
}

/// Whether `command` (with these words) is a web command.
pub fn is_web(command: &str, tail: &[&str]) -> bool {
    let numbers = |a: &str, b: &str| a.parse::<f64>().is_ok() && b.parse::<f64>().is_ok();
    match command {
        "snapshot" | "get" | "is" | "find" | "logs" | "network" | "eval" | "tabs" => true,
        "press" | "tap" | "click" => !matches!(words(tail)[..], [x, y] if numbers(x, y)),
        "fill" => !matches!(tail, [x, y, ..] if numbers(x, y)),
        "wait" => !matches!(tail, [ms] if ms.parse::<u64>().is_ok()),
        "screenshot" => tail.contains(&"--page"),
        _ => false,
    }
}

/// The words that are not options.
fn words<'a>(tail: &[&'a str]) -> Vec<&'a str> {
    tail.iter().copied().filter(|w| !w.starts_with("--") && *w != "-i").collect()
}

/// Options and the words left.
struct Args<'a> {
    words: Vec<&'a str>,
    flags: Vec<&'a str>,
    values: Vec<(&'a str, &'a str)>,
}

/// Split options from words: `flags` take no value, `valued` take one.
/// A lone `--` ends the options (for text that starts with dashes).
fn split<'a>(tail: &[&'a str], flags: &[&str], valued: &[&str]) -> Result<Args<'a>, String> {
    let mut a = Args { words: Vec::new(), flags: Vec::new(), values: Vec::new() };
    let mut it = tail.iter().copied();
    while let Some(w) = it.next() {
        if w == "--" {
            a.words.extend(it.by_ref());
            break;
        }
        if flags.contains(&w) {
            if a.flags.contains(&w) {
                return Err(format!("{w} given twice"));
            }
            a.flags.push(w);
        } else if valued.contains(&w) {
            let v = it.next().ok_or_else(|| format!("{w} needs a value"))?;
            if a.values.iter().any(|(n, _)| *n == w) {
                return Err(format!("{w} given twice"));
            }
            a.values.push((w, v));
        } else if w.starts_with("--") || (w.starts_with('-') && w.len() == 2 && w.as_bytes()[1].is_ascii_alphabetic()) {
            return Err(format!("unknown option {w}"));
        } else {
            a.words.push(w);
        }
    }
    Ok(a)
}

impl<'a> Args<'a> {
    fn flag(&self, name: &str) -> bool {
        self.flags.contains(&name)
    }

    fn value(&self, name: &str) -> Option<&'a str> {
        self.values.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
    }
}

fn target(s: &str) -> Result<String, String> {
    let s = s.trim();
    if s.is_empty() {
        return Err("no element given".into());
    }
    if s.parse::<f64>().is_ok() {
        return Err(format!("{s:?} is a number, not an element. A screen position takes two (x y)"));
    }
    if let Some(r) = s.strip_prefix('@')
        && (r.len() < 2 || !r.starts_with('e') || !r[1..].bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(format!("{s:?} is not a ref (refs look like @e3)"));
    }
    Ok(s.to_string())
}

fn wait_ms(s: &str) -> Result<u64, String> {
    s.parse::<u64>()
        .ok()
        .filter(|ms| *ms <= MAX_WAIT_MS)
        .ok_or_else(|| format!("{s:?} is not a timeout in ms (0 to {MAX_WAIT_MS})"))
}

/// The whole command line of a web command (the command word first).
pub fn parse(args: &[String]) -> Result<WebCommand, String> {
    let all: Vec<&str> = args.iter().map(String::as_str).collect();
    let (&command, tail) = all.split_first().ok_or("no command")?;
    let usage = |u: &str| Err(format!("usage: {u}"));
    let mut real = false;
    let mut path = None;
    let (op, tab) = match command {
        "tabs" => {
            let a = split(tail, &[], &[])?;
            if !a.words.is_empty() {
                return usage("tabs");
            }
            (Op::Tabs, None)
        }
        "snapshot" => {
            let a = split(tail, &["-i", "--interactive", "--full"], &["--tab"])?;
            if !a.words.is_empty() {
                return usage("snapshot [-i] [--full] [--tab <tab>]");
            }
            (Op::Snapshot { interactive: a.flag("-i") || a.flag("--interactive"), full: a.flag("--full") }, a.value("--tab"))
        }
        "click" | "press" | "tap" => {
            let a = split(tail, &["--real"], &["--tab"])?;
            real = a.flag("--real");
            match a.words[..] {
                [t] => {
                    let target = target(t)?;
                    (if real { Op::Locate { target } } else { Op::Click { target } }, a.value("--tab"))
                }
                _ => return usage(&format!("{command} <x> <y> | {command} <@ref|selector> [--real] [--tab <tab>]")),
            }
        }
        "fill" => {
            let a = split(tail, &[], &["--tab"])?;
            match &a.words[..] {
                [t, text @ ..] if !text.is_empty() => (Op::Fill { target: target(t)?, text: text.join(" ") }, a.value("--tab")),
                _ => return usage("fill <x> <y> <text> | fill <@ref|selector> <text> [--tab <tab>]"),
            }
        }
        "get" => {
            let a = split(tail, &[], &["--tab"])?;
            let what = a.words.first().and_then(|w| Get::parse(w));
            match (what, &a.words[..]) {
                (Some(what), [_]) if !what.needs_target() => (Op::Get { what, target: None }, a.value("--tab")),
                (Some(what), [_, t]) if what.needs_target() => (Op::Get { what, target: Some(target(t)?) }, a.value("--tab")),
                _ => return usage(&format!("get <{}> [<@ref|selector>]", Get::NAMES.replace(", ", "|"))),
            }
        }
        "is" => {
            let a = split(tail, &[], &["--tab"])?;
            let check = a.words.first().and_then(|w| Check::parse(w));
            match (check, &a.words[..]) {
                (Some(Check::Text), [_, t, value @ ..]) if !value.is_empty() => {
                    (Op::Is { check: Check::Text, target: target(t)?, value: Some(value.join(" ")) }, a.value("--tab"))
                }
                (Some(check), [_, t]) if check != Check::Text => (Op::Is { check, target: target(t)?, value: None }, a.value("--tab")),
                _ => return usage(&format!("is <{}> <@ref|selector> [text]", Check::NAMES.replace(", ", "|"))),
            }
        }
        "find" => {
            let a = split(tail, &[], &["--tab"])?;
            (find(&a.words)?, a.value("--tab"))
        }
        "wait" => {
            let a = split(tail, &[], &["--tab", "--timeout"])?;
            let mut w = a.words.clone();
            let mut ms = a.value("--timeout").map(wait_ms).transpose()?;
            // A trailing number is the timeout (`wait text Done 5000`).
            let least = if w.first() == Some(&"text") { 3 } else { 2 };
            if ms.is_none() && w.len() >= least && w.last().is_some_and(|l| l.parse::<u64>().is_ok()) {
                ms = Some(wait_ms(w.pop().unwrap())?);
            }
            let timeout = Duration::from_millis(ms.unwrap_or(WAIT_MS));
            let until = match &w[..] {
                ["text", text @ ..] if !text.is_empty() => Until::Text(text.join(" ")),
                ["absent" | "hidden", t] => Until::Absent(target(t)?),
                ["visible", t] => Until::Visible(target(t)?),
                [t] if !["text", "absent", "hidden", "visible"].contains(t) => Until::Visible(target(t)?),
                _ => return usage("wait <ms> | wait <@ref|selector> [ms] | wait text <text> [ms] | wait absent <@ref|selector> [ms]"),
            };
            (Op::Wait { until, timeout }, a.value("--tab"))
        }
        "logs" => {
            let a = split(tail, &["--clear"], &["--since", "--tab"])?;
            if !a.words.is_empty() {
                return usage("logs [--since <n>] [--clear] [--tab <tab>]");
            }
            let since = a.value("--since").map(|s| s.parse::<u64>().map_err(|_| format!("{s:?} is not a message number"))).transpose()?;
            (Op::Logs { since, clear: a.flag("--clear") }, a.value("--tab"))
        }
        "network" => {
            let a = split(tail, &[], &["--limit", "--tab"])?;
            if !matches!(a.words[..], [] | ["log"]) {
                return usage("network log [--limit <n>] [--tab <tab>]");
            }
            let limit = match a.value("--limit") {
                Some(n) => n.parse::<usize>().ok().filter(|n| (1..=1000).contains(n)).ok_or_else(|| format!("{n:?} is not a limit (1 to 1000)"))?,
                None => NETWORK_LIMIT,
            };
            (Op::Network { limit }, a.value("--tab"))
        }
        "eval" => {
            let a = split(tail, &[], &["--tab"])?;
            let js = a.words.join(" ");
            if js.trim().is_empty() {
                return usage("eval <javascript> [--tab <tab>]");
            }
            (Op::Eval { js }, a.value("--tab"))
        }
        "screenshot" => {
            let a = split(tail, &["--page", "--full"], &["--out", "--tab"])?;
            path = Some(PathBuf::from(match (a.value("--out"), &a.words[..]) {
                (Some(p), []) => p,
                (None, [p]) => *p,
                // The terminal names one (the running Lumipane always gets it).
                (None, []) => "",
                _ => return usage("screenshot --page [--full] [path | --out <path>] [--tab <tab>]"),
            }));
            (Op::Shot { full: a.flag("--full") }, a.value("--tab"))
        }
        _ => return Err("not a web command".into()),
    };
    Ok(WebCommand { request: Request { op, tab: tab.map(str::to_string) }, real, path })
}

/// `find [text|label|role|selector] <query...> [click | fill <text...>]`.
fn find(words: &[&str]) -> Result<Op, String> {
    let usage = || "usage: find [text|label|role|selector] <query> [click | fill <text>]".to_string();
    let (by, rest) = match words.split_first() {
        Some((w, rest)) if FindBy::parse(w).is_some() && !rest.is_empty() => (FindBy::parse(w).unwrap(), rest),
        _ => (FindBy::Text, words),
    };
    // The action: `fill <text>` after at least one query word, or a last `click`.
    let (query, action) = match rest.iter().skip(1).position(|w| *w == "fill") {
        Some(i) if i + 2 < rest.len() => (&rest[..i + 1], FindAction::Fill(rest[i + 2..].join(" "))),
        Some(_) => return Err(usage()),
        None => match rest.split_last() {
            Some((&"click", q)) if !q.is_empty() => (q, FindAction::Click),
            _ => (rest, FindAction::List),
        },
    };
    if query.is_empty() {
        return Err(usage());
    }
    let (query, name) = match by {
        // `find role button Sign in`: the role, then part of its name.
        FindBy::Role => (query[0].to_string(), (query.len() > 1).then(|| query[1..].join(" "))),
        _ => (query.join(" "), None),
    };
    Ok(Op::Find { by, query, name, action })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> WebCommand {
        parse(&line.split(' ').map(String::from).collect::<Vec<_>>()).unwrap_or_else(|e| panic!("{line}: {e}"))
    }

    fn op(line: &str) -> Op {
        parsed(line).request.op
    }

    fn bad(line: &str) -> String {
        parse(&line.split(' ').map(String::from).collect::<Vec<_>>()).unwrap_err()
    }

    #[test]
    fn web_commands_are_told_from_screen_commands() {
        let is = |line: &str| {
            let w: Vec<&str> = line.split(' ').collect();
            is_web(w[0], &w[1..])
        };
        for web in ["snapshot -i", "click @e3", "tap #login", "press text=OK", "fill @e2 hello", "fill #q two words", "wait text Done",
            "wait #spinner", "screenshot --page", "tabs", "eval document.title", "network log", "click 12 --real"] {
            assert!(is(web), "{web}");
        }
        for screen in ["click 10 20", "tap 1.5 2", "fill 10 20 hello", "wait 500", "screenshot", "screenshot x.png", "home"] {
            assert!(!is(screen), "{screen}");
        }
    }

    #[test]
    fn commands_parse() {
        assert_eq!(op("snapshot"), Op::Snapshot { interactive: false, full: false });
        assert_eq!(op("snapshot -i --full"), Op::Snapshot { interactive: true, full: true });
        let s = parsed("snapshot --tab wikipedia");
        assert_eq!(s.request.tab.as_deref(), Some("wikipedia"));
        assert_eq!(op("click @e12"), Op::Click { target: "@e12".into() });
        let real = parsed("tap @e1 --real");
        assert!(real.real && real.request.op == Op::Locate { target: "@e1".into() });
        assert_eq!(op("press button.primary"), Op::Click { target: "button.primary".into() });
        assert_eq!(op("fill @e2 ali@example.com"), Op::Fill { target: "@e2".into(), text: "ali@example.com".into() });
        assert_eq!(op("fill input[name=q] two  words"), Op::Fill { target: "input[name=q]".into(), text: "two  words".into() });
        assert_eq!(op("get text @e1"), Op::Get { what: Get::Text, target: Some("@e1".into()) });
        assert_eq!(op("get attrs #x"), Op::Get { what: Get::Attrs, target: Some("#x".into()) });
        assert_eq!(op("get url"), Op::Get { what: Get::Url, target: None });
        assert_eq!(op("is visible @e4"), Op::Is { check: Check::Visible, target: "@e4".into(), value: None });
        assert_eq!(op("is text h1 Example Domain"), Op::Is { check: Check::Text, target: "h1".into(), value: Some("Example Domain".into()) });
        assert_eq!(op("logs"), Op::Logs { since: None, clear: false });
        assert_eq!(op("logs --since 12 --clear"), Op::Logs { since: Some(12), clear: true });
        assert_eq!(op("network log"), Op::Network { limit: NETWORK_LIMIT });
        assert_eq!(op("network log --limit 5"), Op::Network { limit: 5 });
        assert_eq!(op("network"), Op::Network { limit: NETWORK_LIMIT });
        assert_eq!(op("eval document.querySelectorAll('a').length"), Op::Eval { js: "document.querySelectorAll('a').length".into() });
        assert_eq!(op("eval 1 + 2"), Op::Eval { js: "1 + 2".into() });
        assert_eq!(op("tabs"), Op::Tabs);
        let shot = parsed("screenshot --page --full x.png");
        assert_eq!((shot.request.op, shot.path), (Op::Shot { full: true }, Some(PathBuf::from("x.png"))));
        assert_eq!(parsed("screenshot --page --out y.png").path, Some(PathBuf::from("y.png")));
    }

    #[test]
    fn waits_take_a_timeout_at_the_end_or_as_an_option() {
        let wait = |until: Until, ms: u64| Op::Wait { until, timeout: Duration::from_millis(ms) };
        assert_eq!(op("wait text Done"), wait(Until::Text("Done".into()), WAIT_MS));
        assert_eq!(op("wait text All done 5000"), wait(Until::Text("All done".into()), 5000));
        assert_eq!(op("wait text 2025"), wait(Until::Text("2025".into()), WAIT_MS));
        assert_eq!(op("wait #spinner 300"), wait(Until::Visible("#spinner".into()), 300));
        assert_eq!(op("wait absent .loading --timeout 2000"), wait(Until::Absent(".loading".into()), 2000));
        assert_eq!(op("wait visible @e3"), wait(Until::Visible("@e3".into()), WAIT_MS));
    }

    #[test]
    fn find_reads_its_kind_query_and_action() {
        let find = |by, q: &str, name: Option<&str>, action| Op::Find { by, query: q.into(), name: name.map(String::from), action };
        assert_eq!(op("find Sign in"), find(FindBy::Text, "Sign in", None, FindAction::List));
        assert_eq!(op("find text Sign in click"), find(FindBy::Text, "Sign in", None, FindAction::Click));
        assert_eq!(op("find label Email fill ali@example.com"), find(FindBy::Label, "Email", None, FindAction::Fill("ali@example.com".into())));
        assert_eq!(op("find role button Log in click"), find(FindBy::Role, "button", Some("Log in"), FindAction::Click));
        assert_eq!(op("find selector a[href] click"), find(FindBy::Selector, "a[href]", None, FindAction::Click));
        // Lone words are the query.
        assert_eq!(op("find click"), find(FindBy::Text, "click", None, FindAction::List));
        assert_eq!(op("find text"), find(FindBy::Text, "text", None, FindAction::List));
    }

    #[test]
    fn bad_web_arguments_say_how() {
        for line in [
            "snapshot extra", "snapshot --tab", "snapshot -x", "click", "click a b c", "click @x", "click @e", "fill @e1", "get", "get text",
            "get url @e1", "get color @e1", "is", "is visible", "is text h1", "is shiny @e1", "find", "find text Sign fill", "wait",
            "wait text", "wait #x 999999999", "logs --since x", "network log --limit 0", "network stats", "eval", "tabs x",
            "screenshot --page a b", "snapshot -i -i",
        ] {
            assert!(!bad(line).is_empty(), "{line}");
        }
        assert!(bad("click").starts_with("usage: click"));
        assert!(bad("click @x").contains("not a ref"));
    }

    #[test]
    fn a_double_dash_ends_options() {
        assert_eq!(op("fill #q -- --not-an-option"), Op::Fill { target: "#q".into(), text: "--not-an-option".into() });
        assert_eq!(op("eval -- -1"), Op::Eval { js: "-1".into() });
    }
}
