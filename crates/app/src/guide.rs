//! Local patch: "Let AI agents use your iPhone", a setup guide in the
//! information panel (panel.rs draws it in place of the card). It walks
//! through what agent control needs on the iPhone (Safari's Web Inspector,
//! Remote Automation, Allow Paste, staying unlocked) with each step's state
//! checked live, and how to try a command.
//!
//! Reached from the panel's "AI agents" button, `Lumipane.exe setup`, and
//! once by itself: the first time a web command finds the Web Inspector
//! off (a marker file in the data folder remembers that).
//!
//! The check is `webinspector::Op::Status`, asked only while the guide is
//! open (one at a time, a few seconds apart) or answered by the agent's own
//! web commands; once webinspectord is connected it costs the phone nothing.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use device::webinspector::{self as wi, Inspection, WebError, rpc::Automation};
use serde_json::{Value, json};

use crate::{App, control::Answer};

/// How long after one check the next starts while the guide is open.
const RECHECK: Duration = Duration::from_secs(4);

/// What is known about the Web Inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Web {
    /// Not checked yet (or the iPhone changed).
    #[default]
    Unknown,
    /// webinspectord answered: Web Inspector is on.
    On(Inspection),
    /// No answer from webinspectord: Web Inspector is off.
    Off,
}

impl Web {
    /// From a web command's or a check's outcome. None: it says nothing
    /// about the setting (a page error, the session ending...).
    pub fn from_result(result: &anyhow::Result<wi::Outcome>) -> Option<Self> {
        match result {
            Ok(o) => Some(match o.inspection {
                Some(i) => Self::On(i),
                // Any other answer came from a page: Safari is there.
                None => Self::On(Inspection { safari: true, automation: Automation::Unknown }),
            }),
            Err(e) => match e.downcast_ref::<WebError>() {
                Some(WebError::Unavailable(_)) => Some(Self::Off),
                // Reached, but no page: the inspector itself is on.
                Some(WebError::NoPage(_)) => Some(Self::On(Inspection { safari: false, automation: Automation::Unknown })),
                None => None,
            },
        }
    }

    /// Keep what the newer news doesn't say (a page answer knows nothing
    /// about Remote Automation).
    fn merge(self, newer: Self) -> Self {
        match (self, newer) {
            (Self::On(old), Self::On(new)) if new.automation == Automation::Unknown => {
                Self::On(Inspection { automation: old.automation, ..new })
            }
            _ => newer,
        }
    }
}

/// A step's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Done,
    /// Needs doing.
    Needed,
    /// Can't tell yet (or being checked).
    Unknown,
    /// Not needed for most agents.
    Optional,
    /// Good to know; nothing to check.
    Tip,
}

impl Mark {
    pub fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Needed => "needed",
            Self::Unknown => "unknown",
            Self::Optional => "optional",
            Self::Tip => "tip",
        }
    }
}

/// One step as shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// For `setup --json`.
    pub id: &'static str,
    pub title: &'static str,
    pub mark: Mark,
    /// Why it matters.
    pub why: &'static str,
    /// Where on the iPhone (accent colour).
    pub path: Option<&'static str>,
    /// What the check found, when there is something to say.
    pub note: Option<&'static str>,
}

/// The commands under "Try it", as shown (the copy gets Lumipane's full
/// path). A line break shows where a long one wraps; copied, it is a space.
pub const TRY: [&str; 2] = ["Lumipane.exe open\nhttp://localhost:3000", "Lumipane.exe help"];

/// Everything the guide page shows; it is redrawn when this changes.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub steps: Vec<Step>,
    /// The line beside "Check now".
    pub status: &'static str,
}

/// The steps for what is known now.
pub fn steps(connected: bool, web: Web, checking: bool) -> Vec<Step> {
    let web = if connected { web } else { Web::Unknown };
    let (inspector, inspector_note) = match web {
        // webinspectord only answers while Web Inspector is on; Safari
        // itself is listed only while it runs, so it isn't required here.
        Web::On(_) => (Mark::Done, None),
        Web::Off => (Mark::Needed, Some("Off. Turn it on and this updates by itself.")),
        Web::Unknown if !connected => (Mark::Unknown, Some("Connect your iPhone to check.")),
        Web::Unknown if checking => (Mark::Unknown, Some("Checking…")),
        Web::Unknown => (Mark::Unknown, None),
    };
    let (automation, automation_note) = match web {
        Web::On(Inspection { automation: Automation::Available, .. }) => (Mark::Done, None),
        Web::On(Inspection { automation: Automation::NotAvailable, .. }) => {
            (Mark::Optional, Some("Off. Fine unless your tool needs it."))
        }
        _ => (Mark::Optional, None),
    };
    vec![
        Step {
            id: "connected",
            title: "Connect your iPhone",
            mark: if connected { Mark::Done } else { Mark::Needed },
            why: "Mirroring in this window, Developer Mode on.",
            path: None,
            note: None,
        },
        Step {
            id: "webInspector",
            title: "Turn on Web Inspector",
            mark: inspector,
            why: "Agents open sites, read console errors and click or fill page elements.",
            path: Some("Settings › Apps › Safari › Advanced › Web Inspector"),
            note: inspector_note,
        },
        Step {
            id: "remoteAutomation",
            title: "Remote Automation",
            mark: automation,
            why: "Only for WebDriver-style tools. Same page, below Web Inspector.",
            path: None,
            note: automation_note,
        },
        Step {
            id: "allowPaste",
            title: "Allow Paste",
            mark: Mark::Tip,
            why: "Typing goes through the iPhone's clipboard. If iOS asks, tap Allow Paste.",
            path: None,
            note: Some("Some apps offer Settings › Apps › (the app) › Paste from Other Apps. Safari may not."),
        },
        Step {
            id: "unlocked",
            title: "Keep it unlocked",
            mark: Mark::Tip,
            why: "Locked, it shows nothing and takes no taps. Set a longer Auto-Lock:",
            path: Some("Settings › Display & Brightness › Auto-Lock"),
            note: None,
        },
    ]
}

/// The steps an agent can't do without.
const REQUIRED: [&str; 2] = ["connected", "webInspector"];

/// How many of the required steps are done, of how many.
pub fn progress(steps: &[Step]) -> (usize, usize) {
    let required = steps.iter().filter(|s| REQUIRED.contains(&s.id));
    let (done, total) = required.fold((0, 0), |(d, t), s| (d + usize::from(s.mark == Mark::Done), t + 1));
    (done, total)
}

/// Its line beside the progress bar.
pub fn left(done: usize, total: usize) -> String {
    match total.saturating_sub(done) {
        0 => "Ready".into(),
        1 => "1 step left".into(),
        n => format!("{n} steps left"),
    }
}

/// The status line.
pub fn status(connected: bool, checking: bool) -> &'static str {
    match (connected, checking) {
        (false, _) => "Waiting for your iPhone",
        (true, true) => "Checking your iPhone…",
        (true, false) => "Checks automatically",
    }
}

/// Show the guide by itself now? Only the first time the Web Inspector is
/// found off.
pub fn auto_show(already_shown: bool, web: Web) -> bool {
    !already_shown && web == Web::Off
}

/// Is a new check due? One at a time; while the guide is open, RECHECK
/// after the last one ended.
pub fn check_due(open: bool, connected: bool, checking: bool, last: Option<Instant>, now: Instant) -> bool {
    open && connected && !checking && last.is_none_or(|t| now.duration_since(t) >= RECHECK)
}

/// The marker file: the guide has shown itself once.
#[derive(Debug, Clone)]
pub struct Marker(PathBuf);

impl Marker {
    pub fn new(dir: PathBuf) -> Self {
        Self(dir.join("agent-guide-shown"))
    }

    pub fn shown(&self) -> bool {
        self.0.exists()
    }

    pub fn mark(&self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.0, b"1");
    }
}

/// `setup`'s answer.
pub fn reply(steps: &[Step]) -> Value {
    let lines: Vec<String> = steps
        .iter()
        .map(|s| {
            let mut line = format!("{}: {}", s.title, s.mark.name());
            if let Some(n) = s.note {
                line.push_str(&format!(" ({})", n.trim_end_matches('.')));
            }
            if s.mark == Mark::Needed
                && let Some(p) = s.path
            {
                line.push_str(&format!(" -> {p}"));
            }
            line
        })
        .collect();
    let data = json!({
        "steps": steps.iter().map(|s| json!({ "id": s.id, "title": s.title, "state": s.mark.name(), "note": s.note, "path": s.path })).collect::<Vec<_>>(),
    });
    crate::control::done(format!("the setup guide is open beside the mirror\n{}", lines.join("\n")), data)
}

/// The guide's state in the window.
pub struct Guide {
    /// Shown in the panel instead of the card.
    pub open: bool,
    pub web: Web,
    check: Option<device::apps::Pending<wi::Outcome>>,
    /// When the last check ended.
    checked: Option<Instant>,
    /// `setup` commands waiting for the check.
    answers: Vec<Answer>,
    marker: Marker,
}

impl Guide {
    pub fn new() -> Self {
        Self { open: false, web: Web::Unknown, check: None, checked: None, answers: Vec::new(), marker: Marker::new(device::paths::data_dir()) }
    }

    /// A check is under way (keep the event loop ticking).
    pub fn polling(&self) -> bool {
        self.check.is_some()
    }

    fn view(&self, connected: bool) -> View {
        let checking = self.check.is_some();
        View { steps: steps(connected, self.web, checking), status: status(connected, checking) }
    }
}

impl App {
    fn guide_connected(&self) -> Option<&device::DeviceHandle> {
        self.device.as_ref().filter(|d| self.link.is_some() && d.wants_connection())
    }

    /// Show the guide in the panel (opening it), and check now.
    pub(crate) fn open_guide(&mut self) {
        self.guide.open = true;
        self.panel_apps.editing = false;
        let full = self.window.as_ref().is_some_and(|w| w.fullscreen().is_some());
        if let Some(p) = self.panel.as_mut()
            && !p.is_open()
            && !full
            && self.display.is_none()
        {
            p.set_open(true);
            self.panel_refresh_at = None;
        }
        self.guide.checked = None;
        self.guide_poll();
        self.sync_panel();
    }

    /// A click on the guide.
    pub(crate) fn guide_item(&mut self, item: crate::panel::GuideItem) {
        use crate::panel::GuideItem;
        match item {
            GuideItem::Open => self.open_guide(),
            GuideItem::Done => self.guide.open = false,
            GuideItem::Check => {
                self.guide.checked = None;
                self.guide_poll();
            }
            GuideItem::Copy(i) => {
                let Some(shown) = TRY.get(i) else { return };
                let text = full_command(shown);
                match crate::winclip::write_text(self.hwnd, &text) {
                    Some(seq) => {
                        // Ours, not a copy for the iPhone.
                        self.clip_sent = seq;
                        self.toast("Copied, with Lumipane's full path", 2.5);
                    }
                    None => self.toast("Couldn't copy it", 2.5),
                }
            }
        }
        self.sync_panel();
    }

    /// The panel's guide content (None: the card).
    pub(crate) fn guide_view(&self) -> Option<View> {
        self.guide.open.then(|| self.guide.view(self.guide_connected().is_some()))
    }

    /// From `about_to_wait`: collect a finished check, start a due one.
    pub(crate) fn guide_poll(&mut self) {
        if let Some(pending) = self.guide.check.as_mut() {
            let result = match pending.try_recv() {
                Ok(None) => return,
                Ok(Some(o)) => Ok(o),
                Err(e) => Err(e),
            };
            self.guide.check = None;
            self.guide.checked = Some(Instant::now());
            if let Err(e) = &result {
                tracing::info!("setup guide: web inspector check: {e:#}");
            }
            if let Some(web) = Web::from_result(&result) {
                self.guide.web = self.guide.web.merge(web);
            }
            let connected = self.guide_connected().is_some();
            let steps = steps(connected, self.guide.web, false);
            for answer in self.guide.answers.drain(..) {
                let _ = answer.send(Ok(reply(&steps)));
            }
            self.sync_panel();
        }
        let connected = self.guide_connected().is_some();
        if !check_due(self.guide.open || !self.guide.answers.is_empty(), connected, false, self.guide.checked, Instant::now()) {
            return;
        }
        let request = wi::Request { op: wi::Op::Status, tab: None };
        match self.guide_connected().map(|d| d.web(request)) {
            Some(Ok(pending)) => {
                self.guide.check = Some(pending);
                self.sync_panel();
            }
            Some(Err(e)) => {
                // No Web Inspector actor (the apps extra is off), or busy.
                tracing::info!("setup guide: can't check the web inspector: {e:#}");
                self.guide.checked = Some(Instant::now());
            }
            None => {}
        }
    }

    /// What an agent's web command found out about the setup.
    /// The first time it finds the Web Inspector off, the guide shows
    /// itself.
    pub(crate) fn guide_web_result(&mut self, web: Web) {
        self.guide.web = self.guide.web.merge(web);
        if auto_show(self.guide.marker.shown(), web) {
            self.guide.marker.mark();
            tracing::info!("setup guide: the web inspector is off; showing the guide once");
            self.open_guide();
            self.toast("Web Inspector is off on the iPhone · see AI agents beside this window", 6.0);
        } else if self.guide.open {
            self.sync_panel();
        }
    }

    /// `setup`: show the guide; answer once the check is in.
    pub(crate) fn guide_setup(&mut self, answer: Answer) {
        if self.guide_connected().is_none() {
            self.open_guide();
            let _ = answer.send(Ok(reply(&steps(false, Web::Unknown, false))));
            return;
        }
        self.guide.answers.push(answer);
        self.open_guide();
        if self.guide.check.is_none() && !self.guide.answers.is_empty() {
            // Couldn't start one: answer with what is known.
            let steps = steps(true, self.guide.web, false);
            for answer in self.guide.answers.drain(..) {
                let _ = answer.send(Ok(reply(&steps)));
            }
        }
    }

    /// The iPhone went away: what was checked was about it.
    pub(crate) fn guide_disconnected(&mut self) {
        self.guide.web = Web::Unknown;
        self.guide.check = None;
        self.guide.checked = None;
        let steps = steps(false, Web::Unknown, false);
        for answer in self.guide.answers.drain(..) {
            let _ = answer.send(Ok(reply(&steps)));
        }
    }
}

/// A "Try it" command with Lumipane's full path, ready for a terminal.
fn full_command(shown: &str) -> String {
    let shown = shown.replace('\n', " ");
    let args = shown.strip_prefix("Lumipane.exe").unwrap_or(&shown);
    match std::env::current_exe() {
        Ok(exe) => format!("\"{}\"{args}", exe.display()),
        Err(_) => shown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(safari: bool, automation: Automation) -> Web {
        Web::On(Inspection { safari, automation })
    }

    fn marks(connected: bool, web: Web) -> Vec<Mark> {
        steps(connected, web, false).iter().map(|s| s.mark).collect()
    }

    #[test]
    fn steps_follow_what_was_detected() {
        use Mark::*;
        assert_eq!(marks(true, on(true, Automation::Available)), [Done, Done, Done, Tip, Tip]);
        assert_eq!(marks(true, on(true, Automation::NotAvailable)), [Done, Done, Optional, Tip, Tip]);
        assert_eq!(marks(true, on(true, Automation::Unknown)), [Done, Done, Optional, Tip, Tip]);
        // Safari not running: webinspectord answered, so the setting is on.
        assert_eq!(marks(true, on(false, Automation::Available)), [Done, Done, Done, Tip, Tip]);
        assert_eq!(marks(true, Web::Off), [Done, Needed, Optional, Tip, Tip]);
        assert_eq!(marks(true, Web::Unknown), [Done, Unknown, Optional, Tip, Tip]);
        // Nothing connected: nothing is known, whatever was before.
        assert_eq!(marks(false, on(true, Automation::Available)), [Needed, Unknown, Optional, Tip, Tip]);
        let off = &steps(true, Web::Off, false)[1];
        assert_eq!(off.path, Some("Settings › Apps › Safari › Advanced › Web Inspector"));
        assert!(off.note.unwrap().starts_with("Off"));
        assert_eq!(steps(true, Web::Unknown, true)[1].note, Some("Checking…"));
        assert_eq!(steps(false, Web::Unknown, true)[1].note, Some("Connect your iPhone to check."));
        assert!(steps(true, on(true, Automation::NotAvailable), false)[2].note.is_some());
        assert_eq!(status(true, true), "Checking your iPhone…");
        assert_eq!(status(false, true), "Waiting for your iPhone");
    }

    #[test]
    fn results_say_what_they_can() {
        let ok = |inspection| Ok(wi::Outcome { inspection, ..Default::default() });
        let full = Inspection { safari: true, automation: Automation::Available };
        assert_eq!(Web::from_result(&ok(Some(full))), Some(Web::On(full)));
        // A page command worked: Safari is there; automation unknown.
        assert_eq!(Web::from_result(&ok(None)), Some(on(true, Automation::Unknown)));
        let err = |e: anyhow::Error| Web::from_result(&Err(e));
        assert_eq!(err(WebError::Unavailable("no answer".into()).into()), Some(Web::Off));
        assert_eq!(err(WebError::NoPage("no page".into()).into()), Some(on(false, Automation::Unknown)));
        assert_eq!(err(anyhow::anyhow!("the web command timed out")), None);
        // A page answer keeps the known Remote Automation state.
        assert_eq!(on(true, Automation::Available).merge(on(true, Automation::Unknown)), on(true, Automation::Available));
        assert_eq!(on(true, Automation::Available).merge(Web::Off), Web::Off);
        assert_eq!(Web::Off.merge(on(false, Automation::NotAvailable)), on(false, Automation::NotAvailable));
    }

    #[test]
    fn progress_counts_only_what_agents_need() {
        let p = |connected, web| progress(&steps(connected, web, false));
        assert_eq!(p(false, Web::Unknown), (0, 2));
        assert_eq!(p(true, Web::Off), (1, 2));
        // Remote Automation off is fine: ready.
        assert_eq!(p(true, on(true, Automation::NotAvailable)), (2, 2));
        assert_eq!(left(0, 2), "2 steps left");
        assert_eq!(left(1, 2), "1 step left");
        assert_eq!(left(2, 2), "Ready");
    }

    #[test]
    fn shows_itself_once_and_only_for_a_missing_inspector() {
        let dir = std::env::temp_dir().join(format!("lumipane-guide-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let marker = Marker::new(dir.join("data"));
        assert!(!marker.shown());
        assert!(!auto_show(marker.shown(), on(true, Automation::Unknown)));
        assert!(!auto_show(marker.shown(), Web::Unknown));
        assert!(auto_show(marker.shown(), Web::Off));
        marker.mark();
        assert!(marker.shown(), "remembered (the folder is made if needed)");
        assert!(!auto_show(marker.shown(), Web::Off));
        assert!(Marker::new(dir.join("data")).shown(), "and survives a restart");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checks_run_one_at_a_time_while_open() {
        let now = Instant::now();
        assert!(check_due(true, true, false, None, now));
        assert!(!check_due(false, true, false, None, now), "closed: no checks");
        assert!(!check_due(true, false, false, None, now), "nothing connected");
        assert!(!check_due(true, true, true, None, now), "one at a time");
        assert!(!check_due(true, true, false, Some(now), now));
        assert!(check_due(true, true, false, Some(now), now + RECHECK));
    }

    #[test]
    fn setup_answer_lists_the_steps() {
        let v = reply(&steps(true, Web::Off, false));
        let message = v["message"].as_str().unwrap();
        assert!(message.contains("Turn on Web Inspector: needed (Off. Turn it on and this updates by itself) -> Settings › Apps › Safari › Advanced › Web Inspector"));
        assert_eq!(v["steps"][1]["id"], "webInspector");
        assert_eq!(v["steps"][1]["state"], "needed");
        assert_eq!(v["steps"].as_array().unwrap().len(), 5);
        assert!(full_command(TRY[1]).ends_with("\" help"));
        assert!(full_command(TRY[0]).ends_with("\" open http://localhost:3000"));
    }
}
