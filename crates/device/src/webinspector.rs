//! Local patch: Safari Web Inspector control, so agents can drive web pages
//! on the real iPhone (snapshot, click, fill, logs, network...).
//!
//! One actor per phone session talks to webinspectord. It rides the
//! session's own service tunnel: `com.apple.webinspector.shim.remote` over
//! RSD (RSDCheckin, no TLS), the only way over Wi-Fi; over USB, if the shim
//! fails, lockdown's `com.apple.webinspector` (TLS). It connects on the
//! first web command and stays connected, attached to the pages it used, so
//! their console messages and requests keep collecting between commands.
//! Requests come from the window through `Source` (like apps.rs) and are
//! answered through `Pending`.
//!
//! Logged: operations and routes, never page contents, addresses, scripts
//! or key material.

mod calibrate;
pub mod ops;
pub mod page;
pub mod rpc;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use idevice::{Idevice, IdeviceError, IdeviceService, ReadWrite, RsdService};
use plist::Dictionary;
use serde_json::{Value as Json, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, WriteHalf},
    sync::{mpsc, oneshot},
    time::Instant,
};

pub use ops::{Check, FindAction, FindBy, Get, Op, Until};
use ops::{helper_call, helper_result, js_str};
use page::PageSession;
use rpc::PageInfo;

use crate::{
    apps::{self, Pending},
    screenshot,
    services::Services,
};

/// What to tell someone who sees no pages.
pub const HINT: &str = "is Web Inspector on? Settings > Apps > Safari > Advanced > Web Inspector";

/// The shim's connect, on the session's tunnel.
const SHIM_TIME: Duration = Duration::from_secs(8);
/// webinspectord's first report.
const HANDSHAKE_TIME: Duration = Duration::from_secs(5);
const LISTING_TIME: Duration = Duration::from_secs(3);
/// `Op::Status`: the app list and state after the handshake.
const STATUS_TIME: Duration = Duration::from_millis(1500);
const WRITE_TIME: Duration = Duration::from_secs(5);
/// A protocol command's answer.
const CALL_TIME: Duration = Duration::from_secs(10);
/// A page's answer to "are you in front?" (background tabs may be frozen).
const PROBE_TIME: Duration = Duration::from_millis(1500);
/// `open`: the new document has to be there by then.
const OPEN_TIME: Duration = Duration::from_secs(25);
/// The label webinspectord sees.
const LABEL: &str = "iphone-mirror";

/// A web command: what, and on which tab (`--tab`: an id, or part of its
/// address or title; none: the tab in front).
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub op: Op,
    pub tab: Option<String>,
}

/// A web command's answer.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// The plain-text answer (may be several lines).
    pub message: String,
    /// The `--json` data.
    pub data: Json,
    /// `is`: whether the check held (false: the command fails).
    pub pass: bool,
    /// `screenshot --page`: the PNG.
    pub png: Option<Vec<u8>>,
    /// `click --real`: where to tap, in the phone screenshot's pixels.
    pub tap: Option<(f64, f64)>,
    /// `Op::Status`: what webinspectord reports.
    pub inspection: Option<Inspection>,
}

impl Outcome {
    fn new(message: impl Into<String>, data: Json) -> Self {
        Self { message: message.into(), data, pass: true, png: None, tap: None, inspection: None }
    }
}

/// webinspectord answered (Web Inspector is on): what it reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inspection {
    /// Safari is among the inspectable apps (it may simply not be running).
    pub safari: bool,
    pub automation: rpc::Automation,
}

/// Why there was no page to work on (the caller may fall back).
#[derive(Debug, Clone, PartialEq)]
pub enum WebError {
    /// webinspectord could not be reached.
    Unavailable(String),
    /// Reached, but Safari has no inspectable page.
    NoPage(String),
}

impl std::fmt::Display for WebError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(why) => write!(f, "Web Inspector unavailable: {why}"),
            Self::NoPage(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for WebError {}

/// The requests' way in; kept across sessions.
#[derive(Clone, Default)]
pub(crate) struct Source(Arc<Mutex<Option<mpsc::Sender<Job>>>>);

impl Source {
    pub(crate) fn submit(&self, request: Request) -> Result<Pending<Outcome>> {
        let state = self.0.lock().unwrap();
        let tx = state.as_ref().context("no active phone session")?;
        let (reply, rx) = oneshot::channel();
        tx.try_send(Job { request, reply, requested: Instant::now() })
            .map_err(|_| anyhow!("the Web Inspector is busy with other commands"))?;
        Ok(Pending::new(rx))
    }
}

pub(crate) struct Job {
    request: Request,
    reply: oneshot::Sender<Result<Outcome>>,
    requested: Instant,
}

/// The actor of one phone session.
pub(crate) struct Session {
    source: Source,
    task: tokio::task::JoinHandle<()>,
    stop: Option<oneshot::Sender<()>>,
}

impl Session {
    pub(crate) fn start(source: &Source, services: Services) -> Self {
        let (tx, rx) = mpsc::channel(4);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(Inspector::new(services).run(rx, stopped));
        *source.0.lock().unwrap() = Some(tx);
        Self { source: source.clone(), task, stop: Some(stop) }
    }

    pub(crate) async fn stop(&mut self) {
        self.source.0.lock().unwrap().take();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut self.task).await;
        self.task.abort();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.source.0.lock().unwrap().take();
        self.task.abort();
    }
}

/// `com.apple.webinspector.shim.remote` over RSD.
struct Shim(Idevice);

impl RsdService for Shim {
    fn rsd_service_name() -> std::borrow::Cow<'static, str> {
        "com.apple.webinspector.shim.remote".into()
    }
    async fn from_stream(stream: Box<dyn ReadWrite>) -> Result<Self, IdeviceError> {
        let mut device = Idevice::new(stream, LABEL);
        device.rsd_checkin().await?;
        Ok(Self(device))
    }
}

/// `com.apple.webinspector` through lockdown (USB).
struct Lockdown(Idevice);

impl IdeviceService for Lockdown {
    fn service_name() -> std::borrow::Cow<'static, str> {
        "com.apple.webinspector".into()
    }
    async fn from_stream(device: Idevice) -> Result<Self, IdeviceError> {
        Ok(Self(device))
    }
}

/// The connection to webinspectord.
struct Link {
    wr: WriteHalf<Box<dyn ReadWrite>>,
    rx: mpsc::UnboundedReceiver<Result<Dictionary>>,
    reader: tokio::task::JoinHandle<()>,
    /// Our WIRConnectionIdentifierKey.
    conn: String,
    state: rpc::State,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// A page: Safari's app identifier and its page id.
type Key = (String, u64);

enum Event {
    Stop,
    Job(Option<Job>),
    Message(Option<Result<Dictionary>>),
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

async fn next_message(link: &mut Option<Link>) -> Option<Result<Dictionary>> {
    match link {
        Some(l) => l.rx.recv().await,
        None => std::future::pending().await,
    }
}

/// A Runtime result's value: by value, else its description.
fn value_of(result: &Json) -> Json {
    if let Some(v) = result.get("value") {
        return v.clone();
    }
    match result["type"].as_str() {
        Some("undefined") | None => Json::Null,
        _ => result.get("description").cloned().unwrap_or(Json::Null),
    }
}

fn thrown(result: &Json) -> String {
    result["description"].as_str().or_else(|| result["value"].as_str()).unwrap_or("an exception").to_string()
}

struct Inspector {
    services: Services,
    link: Option<Link>,
    pages: HashMap<Key, PageSession>,
    /// The page the last command used.
    current: Option<Key>,
    /// Page data to send once a message is handled.
    outbox: Vec<Dictionary>,
}

impl Inspector {
    fn new(services: Services) -> Self {
        Self { services, link: None, pages: HashMap::new(), current: None, outbox: Vec::new() }
    }

    async fn run(mut self, mut rx: mpsc::Receiver<Job>, mut stopped: oneshot::Receiver<()>) {
        loop {
            let event = tokio::select! {
                biased;
                _ = &mut stopped => Event::Stop,
                job = rx.recv() => Event::Job(job),
                message = next_message(&mut self.link) => Event::Message(message),
            };
            match event {
                Event::Stop | Event::Job(None) => break,
                Event::Job(Some(job)) => self.job(job).await,
                Event::Message(Some(Ok(message))) => {
                    self.handle(message);
                    let _ = self.flush().await;
                }
                Event::Message(_) => self.lost(),
            }
        }
        self.close().await;
    }

    async fn job(&mut self, job: Job) {
        let Job { request, mut reply, requested } = job;
        if reply.is_closed() {
            return;
        }
        let op = request.op.name();
        // The setup guide checks every few seconds while it is open: only
        // its failures are worth the log.
        let quiet = request.op == Op::Status;
        if !quiet {
            tracing::info!(op, queued_ms = requested.elapsed().as_millis() as u64, "web inspector request");
        }
        let deadline = requested + request.op.limit();
        let result = tokio::select! {
            biased;
            _ = reply.closed() => {
                tracing::info!(op, "web inspector request cancelled");
                return;
            }
            r = tokio::time::timeout_at(deadline, self.execute(&request)) => {
                r.unwrap_or_else(|_| Err(anyhow!("the web command timed out")))
            }
        };
        let elapsed_ms = requested.elapsed().as_millis() as u64;
        match &result {
            Ok(_) if quiet => tracing::debug!(op, elapsed_ms, "web inspector request done"),
            Ok(_) => tracing::info!(op, elapsed_ms, "web inspector request done"),
            Err(e) => {
                tracing::info!(op, elapsed_ms, "web inspector request failed");
                tracing::debug!("web inspector: {e:#}");
            }
        }
        let _ = reply.send(result);
    }

    async fn execute(&mut self, r: &Request) -> Result<Outcome> {
        for p in self.pages.values_mut() {
            p.clear_replies();
        }
        let tab = r.tab.as_deref();
        match &r.op {
            Op::Tabs => self.tabs().await,
            Op::Status => self.status().await,
            Op::Open { url, new_tab } => self.open(url, *new_tab).await,
            Op::Confirm { url } => self.confirm(url).await,
            op => {
                let key = self.choose(tab).await?;
                self.on_page(&key, op).await
            }
        }
    }

    async fn on_page(&mut self, key: &Key, op: &Op) -> Result<Outcome> {
        match op {
            Op::Snapshot { interactive, full } => {
                let snap = self.helper(key, json!({ "op": "snapshot", "interactive": interactive, "full": full }), false).await?;
                let nodes = ops::nodes(&snap)?;
                let text = ops::snapshot_text(&snap, &nodes);
                let data = json!({
                    "url": snap["url"], "title": snap["title"], "viewport": snap["viewport"], "coordinates": "css",
                    "nodes": snap["nodes"], "truncated": snap["truncated"],
                });
                Ok(Outcome::new(text, data))
            }
            Op::Click { target } => {
                let navigations = self.pages.get(key).map_or(0, |p| p.navigations);
                let r = self.helper(key, json!({ "op": "click", "target": target }), true).await?;
                // A link starts loading; say so if it did.
                self.idle(Duration::from_millis(400)).await;
                let navigated = self.pages.get(key).is_some_and(|p| p.navigations > navigations);
                let element = r["element"].as_str().unwrap_or("element");
                let mut message = format!("clicked {element}");
                if let Some(c) = r["covered"].as_str() {
                    message.push_str(&format!(" (it was under {c}; the click went to it directly)"));
                }
                if navigated {
                    message.push_str("; the page is navigating");
                }
                Ok(Outcome::new(message, json!({ "element": element, "rect": r["rect"], "covered": r["covered"], "navigated": navigated })))
            }
            Op::Locate { target } => self.locate(key, target).await,
            Op::Fill { target, text } => {
                let r = self.helper(key, json!({ "op": "fill", "target": target, "text": text }), true).await?;
                let element = r["element"].as_str().unwrap_or("field");
                let n = text.chars().count();
                Ok(Outcome::new(format!("filled {element} with {n} characters"), json!({ "element": element, "value": r["value"] })))
            }
            Op::Get { what, target } => {
                let v = self.helper(key, json!({ "op": "get", "what": what.name(), "target": target }), false).await?;
                Ok(Outcome::new(ops::value_text(&v), json!({ "what": what.name(), "value": v })))
            }
            Op::Is { check, target, value } => {
                let pass = self.helper(key, json!({ "op": "check", "check": check.name(), "target": target, "value": value }), false)
                    .await?
                    .as_bool()
                    .unwrap_or(false);
                let what = match (check, value) {
                    (Check::Text, Some(v)) => format!("contains {}", js_str(v)),
                    _ => format!("is {}", check.name()),
                };
                let message = if pass { format!("{target} {what}") } else { format!("{target} does not hold: {what}") };
                Ok(Outcome { pass, ..Outcome::new(message, json!({ "check": check.name(), "target": target, "pass": pass })) })
            }
            Op::Find { by, query, name, action } => self.find(key, *by, query, name.as_deref(), action).await,
            Op::Wait { until, timeout } => self.wait(key, until, *timeout).await,
            Op::Logs { since, clear } => {
                // A page just attached replays its console: let it arrive.
                self.idle(Duration::from_millis(250)).await;
                let p = self.pages.get_mut(key).context("the page went away")?;
                let entries: Vec<_> = p.logs_since(since.unwrap_or(0)).cloned().collect();
                let last = p.console.back().map_or(since.unwrap_or(0), |e| e.seq);
                if *clear {
                    p.clear_logs();
                }
                let mut text: Vec<String> = entries.iter().map(ops::log_line).collect();
                if text.is_empty() {
                    text.push("no console messages".into());
                }
                let data = json!({ "url": p.url, "entries": entries.iter().map(ops::log_json).collect::<Vec<_>>(), "last": last });
                Ok(Outcome::new(text.join("\n"), data))
            }
            Op::Network { limit } => {
                self.idle(Duration::from_millis(150)).await;
                let p = self.pages.get(key).context("the page went away")?;
                let skip = p.network.len().saturating_sub(*limit);
                let entries: Vec<_> = p.network.iter().skip(skip).collect();
                let mut text: Vec<String> = entries.iter().map(|e| ops::net_line(e)).collect();
                if text.is_empty() {
                    text.push("no requests seen yet (they are recorded from the first web command on this page)".into());
                }
                let data = json!({ "url": p.url, "entries": entries.iter().map(|e| ops::net_json(e)).collect::<Vec<_>>() });
                Ok(Outcome::new(text.join("\n"), data))
            }
            Op::Eval { js } => {
                let v = self.user_eval(key, js).await?;
                Ok(Outcome::new(ops::value_text(&v), json!({ "value": v })))
            }
            Op::Shot { full } => self.page_shot(key, *full).await,
            Op::Tabs | Op::Status | Op::Open { .. } | Op::Confirm { .. } => unreachable!("not a page command"),
        }
    }

    // ---- the connection ----

    fn state(&self) -> Result<&rpc::State> {
        self.link.as_ref().map(|l| &l.state).context("the Web Inspector connection closed")
    }

    async fn connect(&mut self) -> Result<Link> {
        let started = Instant::now();
        let services = self.services.clone();
        let shim = tokio::time::timeout(SHIM_TIME, async {
            let mut lease = services.acquire().await?;
            let service = lease.tunnel().connect_rsd::<Shim>().await?;
            lease.keep();
            Ok::<_, anyhow::Error>(service.0)
        })
        .await
        .unwrap_or_else(|_| Err(anyhow!("timed out")));
        let (device, route) = match shim {
            Ok(device) => (device, "RSD shim"),
            Err(e) if self.services.usb().is_some() => {
                tracing::info!("web inspector: the RSD shim failed ({e:#}); trying lockdown over USB");
                let service: Lockdown = self
                    .services
                    .connect_lockdown()
                    .await
                    .map_err(|e2| WebError::Unavailable(format!("RSD shim: {e:#}; lockdown: {e2:#}")))?;
                (service.0, "USB lockdown")
            }
            Err(e) => return Err(WebError::Unavailable(format!("couldn't reach the Web Inspector service: {e:#}")).into()),
        };
        let socket = device.get_socket().context("the Web Inspector service has no socket")?;
        let (mut rd, wr) = tokio::io::split(socket);
        let (tx, rx) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            let mut frames = rpc::Frames::default();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match rd.read(&mut buf).await {
                    Ok(0) => {
                        let _ = tx.send(Err(anyhow!("closed")));
                        return;
                    }
                    Ok(n) => n,
                    Err(e) => {
                        let _ = tx.send(Err(e.into()));
                        return;
                    }
                };
                match frames.push(&buf[..n]) {
                    Ok(messages) => {
                        for m in messages {
                            if tx.send(Ok(m)).is_err() {
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
            }
        });
        tracing::info!(route, elapsed_ms = started.elapsed().as_millis() as u64, "web inspector connected");
        Ok(Link { wr, rx, reader, conn: uuid(), state: rpc::State::default() })
    }

    async fn ensure_link(&mut self) -> Result<()> {
        if self.link.is_some() {
            return Ok(());
        }
        let link = self.connect().await?;
        self.link = Some(link);
        let unavailable = |why: String| anyhow::Error::from(WebError::Unavailable(why));
        self.send("_rpc_reportIdentifier:", Dictionary::new()).await.map_err(|e| unavailable(format!("{e:#}")))?;
        let deadline = Instant::now() + HANDSHAKE_TIME;
        while !self.state()?.reported {
            match self.pump(deadline).await {
                Ok(true) => {}
                Ok(false) => {
                    self.lost();
                    return Err(unavailable(format!("webinspectord did not answer; {HINT}")));
                }
                Err(e) => return Err(unavailable(format!("{e:#}"))),
            }
        }
        self.send("_rpc_getConnectedApplications:", Dictionary::new()).await?;
        Ok(())
    }

    /// The connection is gone: pages need attaching again.
    fn lost(&mut self) {
        if self.link.take().is_some() {
            tracing::info!("web inspector connection closed");
        }
        for p in self.pages.values_mut() {
            p.detached();
        }
        self.outbox.clear();
    }

    async fn send(&mut self, selector: &str, args: Dictionary) -> Result<()> {
        let link = self.link.as_mut().context("the Web Inspector connection closed")?;
        let bytes = rpc::message(selector, args, &link.conn)?;
        tracing::debug!(selector, "web inspector send");
        let wrote = tokio::time::timeout(WRITE_TIME, async {
            link.wr.write_all(&bytes).await?;
            link.wr.flush().await
        })
        .await;
        if !matches!(wrote, Ok(Ok(()))) {
            self.lost();
            bail!("the Web Inspector connection closed");
        }
        Ok(())
    }

    async fn flush(&mut self) -> Result<()> {
        for args in std::mem::take(&mut self.outbox) {
            self.send("_rpc_forwardSocketData:", args).await?;
        }
        Ok(())
    }

    /// One message (false: none by `deadline`).
    async fn pump(&mut self, deadline: Instant) -> Result<bool> {
        let link = self.link.as_mut().context("the Web Inspector connection closed")?;
        match tokio::time::timeout_at(deadline, link.rx.recv()).await {
            Err(_) => Ok(false),
            Ok(Some(Ok(message))) => {
                self.handle(message);
                self.flush().await?;
                Ok(true)
            }
            Ok(_) => {
                self.lost();
                bail!("the Web Inspector connection closed")
            }
        }
    }

    /// Let messages come in for a while.
    async fn idle(&mut self, time: Duration) {
        let until = Instant::now() + time;
        while let Ok(true) = self.pump(until).await {}
    }

    fn handle(&mut self, message: Dictionary) {
        let Some(link) = self.link.as_mut() else { return };
        let incoming = rpc::parse(&message);
        match &incoming {
            rpc::Incoming::Other(selector) => tracing::debug!(selector = %selector, "web inspector: not handled"),
            rpc::Incoming::AppGone(app) => self.pages.retain(|k, _| &k.0 != app),
            rpc::Incoming::Listing { app, pages } if !pages.is_empty() => {
                let ids: HashSet<u64> = pages.iter().map(|p| p.id).collect();
                self.pages.retain(|k, _| &k.0 != app || ids.contains(&k.1));
            }
            _ => {}
        }
        let Some((dest, text)) = link.state.apply(incoming) else { return };
        let Some(p) = self.pages.values_mut().find(|p| p.sender == dest) else { return };
        p.receive(&text);
        // New targets (the first, or one a navigation made) get the domains
        // that fill the buffers.
        for target in std::mem::take(&mut p.fresh_targets) {
            for domain in page::DOMAINS {
                let text = p.command_ignored(domain, json!({}), Some(&target));
                self.outbox.push(rpc::socket_data(&p.app, p.page, &p.sender, &text));
            }
        }
    }

    async fn close(&mut self) {
        let attached: Vec<_> = self.pages.values().filter(|p| p.attached).map(|p| (p.app.clone(), p.page, p.sender.clone())).collect();
        for (app, page, sender) in attached {
            let _ = tokio::time::timeout(Duration::from_millis(300), self.send("_rpc_forwardDidClose:", rpc::did_close(&app, page, &sender))).await;
        }
        self.link = None;
    }

    // ---- apps and pages ----

    /// Safari's app id, waiting up to `wait` for it to show up.
    async fn safari(&mut self, wait: Duration) -> Result<String> {
        self.ensure_link().await?;
        let deadline = Instant::now() + wait;
        loop {
            if let Some(app) = self.state()?.safari() {
                return Ok(app.id.clone());
            }
            if !self.pump(deadline).await? {
                return Err(WebError::NoPage(format!("no inspectable Safari page (Safari is not running); {HINT}")).into());
            }
        }
    }

    /// Safari's web pages now.
    async fn listing(&mut self, app: &str) -> Result<Vec<PageInfo>> {
        let before = self.state()?.listing_count;
        self.send("_rpc_forwardGetListing:", rpc::get_listing(app)).await?;
        let deadline = Instant::now() + LISTING_TIME;
        while self.state()?.listing_count == before {
            if !self.pump(deadline).await? {
                break;
            }
        }
        Ok(self.state()?.listings.get(app).map(|l| l.iter().filter(|p| p.is_web()).cloned().collect()).unwrap_or_default())
    }

    /// Pages, with a second look if Safari reports none at first.
    async fn pages(&mut self, app: &str, patience: Duration) -> Result<Vec<PageInfo>> {
        let deadline = Instant::now() + patience;
        loop {
            let pages = self.listing(app).await?;
            if !pages.is_empty() || Instant::now() >= deadline {
                return Ok(pages);
            }
            self.idle(Duration::from_millis(300)).await;
        }
    }

    /// The page to work on.
    async fn choose(&mut self, tab: Option<&str>) -> Result<Key> {
        let app = self.safari(Duration::from_secs(1)).await?;
        let pages = self.pages(&app, Duration::from_millis(800)).await?;
        if pages.is_empty() {
            return Err(WebError::NoPage(format!("no inspectable Safari page; {HINT}")).into());
        }
        let page = match tab {
            Some(t) => pick_tab(&pages, t)?,
            None => self.in_front(&app, &pages).await?,
        };
        let key = self.attach(&app, &page).await?;
        self.current = Some(key.clone());
        Ok(key)
    }

    /// The tab Safari shows: the one whose document is visible; else the
    /// one used last; else the newest.
    async fn in_front(&mut self, app: &str, pages: &[PageInfo]) -> Result<PageInfo> {
        if pages.len() == 1 {
            return Ok(pages[0].clone());
        }
        let mut order: Vec<PageInfo> = pages.to_vec();
        order.sort_by_key(|p| std::cmp::Reverse(p.id));
        if let Some((_, id)) = self.current.clone().filter(|(a, _)| a == app)
            && let Some(i) = order.iter().position(|p| p.id == id)
        {
            let p = order.remove(i);
            order.insert(0, p);
        }
        for p in &order {
            let Ok(key) = self.attach(app, p).await else { continue };
            if let Ok(v) = self.eval(&key, "document.visibilityState", false, PROBE_TIME).await
                && v == "visible"
            {
                return Ok(p.clone());
            }
        }
        Ok(order[0].clone())
    }

    async fn attach(&mut self, app: &str, info: &PageInfo) -> Result<Key> {
        let key = (app.to_string(), info.id);
        if let Some(p) = self.pages.get_mut(&key)
            && p.attached
        {
            if !info.url.is_empty() {
                p.url = info.url.clone();
            }
            p.title = info.title.clone();
            return Ok(key);
        }
        let sender = uuid();
        match self.pages.get_mut(&key) {
            Some(p) => p.reattach(sender.clone()),
            None => {
                self.pages.insert(key.clone(), PageSession::new(app, info.id, sender.clone()));
            }
        }
        if let Some(p) = self.pages.get_mut(&key) {
            p.url = info.url.clone();
            p.title = info.title.clone();
        }
        self.send("_rpc_forwardSocketSetup:", rpc::socket_setup(app, info.id, &sender)).await?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.pages.get(&key).is_some_and(|p| p.wrapped) {
            if !self.pump(deadline).await? {
                break;
            }
        }
        let p = self.pages.get_mut(&key).context("the page went away")?;
        p.attached = true;
        if !p.wrapped {
            // An old WebKit without targets: talk to the page directly.
            for domain in page::DOMAINS {
                let text = p.command_ignored(domain, json!({}), None);
                self.outbox.push(rpc::socket_data(&p.app, p.page, &p.sender, &text));
            }
        }
        self.flush().await?;
        tracing::debug!(wrapped = self.pages.get(&key).is_some_and(|p| p.wrapped), "web inspector: attached to a Safari page");
        Ok(key)
    }

    // ---- protocol commands ----

    async fn call(&mut self, key: &Key, method: &str, params: Json, limit: Duration) -> Result<Json> {
        let deadline = Instant::now() + limit;
        // Between a navigation's old and new target there is none.
        loop {
            let p = self.pages.get(key).context("the page went away")?;
            if !p.attached {
                bail!("the page is not attached (the connection was lost); try again");
            }
            if !p.wrapped || p.target.is_some() {
                break;
            }
            if !self.pump(deadline).await? {
                bail!("the page is between two documents (navigating?)");
            }
        }
        let p = self.pages.get_mut(key).context("the page went away")?;
        let (id, text) = p.command(method, params, None);
        let args = rpc::socket_data(&p.app, p.page, &p.sender, &text);
        tracing::debug!(method, "web inspector page command");
        self.send("_rpc_forwardSocketData:", args).await?;
        loop {
            if let Some(answer) = self.pages.get_mut(key).and_then(|p| p.take_reply(id)) {
                return answer.map_err(|e| anyhow!("{method}: {e}"));
            }
            if !self.pump(deadline).await? {
                if let Some(p) = self.pages.get_mut(key) {
                    p.forget(id);
                }
                bail!("the page did not answer {method} in {:.1} s", limit.as_secs_f64());
            }
        }
    }

    /// An expression's value (by value).
    async fn eval(&mut self, key: &Key, expression: &str, gesture: bool, limit: Duration) -> Result<Json> {
        let params = json!({ "expression": expression, "returnByValue": true, "emulateUserGesture": gesture, "objectGroup": "lumipane" });
        let r = self.call(key, "Runtime.evaluate", params, limit).await?;
        if r["wasThrown"] == true {
            bail!("JavaScript error: {}", thrown(&r["result"]));
        }
        Ok(value_of(&r["result"]))
    }

    async fn helper(&mut self, key: &Key, args: Json, gesture: bool) -> Result<Json> {
        helper_result(self.eval(key, &helper_call(&args), gesture, CALL_TIME).await?)
    }

    /// `eval`: promises are awaited, objects come back by value.
    async fn user_eval(&mut self, key: &Key, js: &str) -> Result<Json> {
        const GROUP: &str = "lumipane-eval";
        let params = json!({ "expression": js, "returnByValue": false, "emulateUserGesture": true, "objectGroup": GROUP });
        let r = self.call(key, "Runtime.evaluate", params, CALL_TIME).await?;
        if r["wasThrown"] == true {
            bail!("JavaScript error: {}", thrown(&r["result"]));
        }
        let res = &r["result"];
        let value = match res["objectId"].as_str() {
            // WebKit marks promises by class, not subtype.
            Some(id) if res["subtype"] == "promise" || res["className"] == "Promise" => {
                let a = self.call(key, "Runtime.awaitPromise", json!({ "promiseObjectId": id, "returnByValue": true }), CALL_TIME).await?;
                if a["wasThrown"] == true {
                    bail!("the promise was rejected: {}", thrown(&a["result"]));
                }
                value_of(&a["result"])
            }
            Some(id) => {
                let params = json!({ "objectId": id, "functionDeclaration": "function(){return this}", "returnByValue": true });
                match self.call(key, "Runtime.callFunctionOn", params, CALL_TIME).await {
                    Ok(a) if a["wasThrown"] != true && a["result"].get("value").is_some() => a["result"]["value"].clone(),
                    _ => value_of(res),
                }
            }
            None => value_of(res),
        };
        if let Some(p) = self.pages.get_mut(key) {
            let text = p.command_ignored("Runtime.releaseObjectGroup", json!({ "objectGroup": GROUP }), None);
            self.outbox.push(rpc::socket_data(&p.app, p.page, &p.sender, &text));
            let _ = self.flush().await;
        }
        Ok(value)
    }

    // ---- commands ----

    async fn tabs(&mut self) -> Result<Outcome> {
        let app = self.safari(Duration::from_secs(1)).await?;
        let pages = self.pages(&app, Duration::from_millis(500)).await?;
        let current = self.current.as_ref().filter(|(a, _)| *a == app).map(|k| k.1);
        let lines: Vec<String> = pages
            .iter()
            .map(|p| {
                let mark = if Some(p.id) == current { "*" } else { " " };
                format!("{mark}{} {} {}", p.id, js_str(&p.title), p.url)
            })
            .collect();
        let data = json!({ "tabs": pages.iter().map(|p| json!({ "id": p.id, "title": p.title, "url": p.url, "current": Some(p.id) == current })).collect::<Vec<_>>() });
        let message = if lines.is_empty() { format!("Safari has no inspectable pages; {HINT}") } else { lines.join("\n") };
        Ok(Outcome::new(message, data))
    }

    /// Is the Web Inspector on (webinspectord answers), is Safari there,
    /// is Remote Automation on. Connects if need be (as any web command
    /// would), then reads the state the connection keeps current; attaches
    /// to nothing.
    async fn status(&mut self) -> Result<Outcome> {
        self.ensure_link().await?;
        // The app list and the current state follow the handshake.
        let deadline = Instant::now() + STATUS_TIME;
        while !(self.state()?.apps_reported && self.state()?.automation.is_some()) {
            if !self.pump(deadline).await? {
                break;
            }
        }
        let state = self.state()?;
        let safari = state.safari().is_some();
        let automation = state.automation.unwrap_or_default();
        let auto = match automation {
            rpc::Automation::Available => "on",
            rpc::Automation::NotAvailable => "off",
            rpc::Automation::Unknown => "unknown",
        };
        let message = format!(
            "Web Inspector on; Safari {}; Remote Automation {auto}",
            if safari { "inspectable" } else { "not running" }
        );
        let data = json!({ "webInspector": true, "safari": safari, "remoteAutomation": auto });
        Ok(Outcome { inspection: Some(Inspection { safari, automation }), ..Outcome::new(message, data) })
    }

    /// Bring Safari to the front (CoreDevice app service).
    async fn launch_safari(&mut self) -> Result<()> {
        let mut lease = self.services.acquire().await?;
        apps::launch(lease.tunnel(), rpc::SAFARI).await.context("bring Safari to the front")?;
        lease.keep();
        Ok(())
    }

    async fn open(&mut self, url: &str, new_tab: bool) -> Result<Outcome> {
        // Reach the inspector first: without it the caller takes the
        // clipboard route (which launches Safari itself).
        self.ensure_link().await?;
        self.launch_safari().await?;
        let app = self.safari(Duration::from_secs(6)).await?;
        let pages = self.pages(&app, Duration::from_secs(4)).await?;
        if pages.is_empty() {
            return Err(WebError::NoPage("Safari has no web page open".into()).into());
        }
        let page = self.in_front(&app, &pages).await?;
        let key = self.attach(&app, &page).await?;
        self.current = Some(key.clone());
        if new_tab { self.open_tab(&app, &key, url, &pages).await } else { self.navigate(&key, url).await }
    }

    /// Load `url` in this page; done once the new document is there.
    async fn navigate(&mut self, key: &Key, url: &str) -> Result<Outcome> {
        let token = uuid();
        let mark = format!("(function(){{window.__lumipane_nav={};return location.href}})()", js_str(&token));
        let before = ops::value_text(&self.eval(key, &mark, false, CALL_TIME).await?);
        let seen = self.pages.get(key).and_then(|p| p.network.back()).map_or(0, |e| e.seq);
        if ops::fragment_only(&before, url) {
            self.eval(key, &format!("location.href={}", js_str(url)), true, CALL_TIME).await?;
            let href = ops::value_text(&self.eval(key, "location.href", false, CALL_TIME).await?);
            return Ok(Outcome::new(format!("opened {href}"), json!({ "url": url, "finalUrl": href, "via": "webinspector" })));
        }
        if let Err(e) = self.call(key, "Page.navigate", json!({ "url": url }), Duration::from_secs(5)).await {
            tracing::debug!("web inspector: Page.navigate failed ({e:#}); setting location instead");
            let _ = self.eval(key, &format!("location.href={}", js_str(url)), true, Duration::from_secs(3)).await;
        }
        let check = format!("[window.__lumipane_nav==={},location.href,document.readyState,document.title]", js_str(&token));
        let deadline = Instant::now() + OPEN_TIME;
        let mut committed: Option<(String, String, String)> = None;
        loop {
            if let Some(p) = self.pages.get(key)
                && let Some(e) = p.network.iter().rev().take_while(|e| e.seq > seen).find(|e| {
                    e.kind == "Document" && matches!(e.state, page::NetState::Failed) && ops::same_page(url, &e.url)
                })
            {
                bail!("Safari could not load {url}: {}", if e.error.is_empty() { "the request failed" } else { &e.error });
            }
            if let Ok(Json::Array(v)) = self.eval(key, &check, false, Duration::from_secs(2)).await
                && v.len() == 4
                && v[0] == false
            {
                let text = |i: usize| ops::value_text(&v[i]);
                let loading = v[2] == "loading";
                committed = Some((text(1), text(2), text(3)));
                if !loading {
                    break;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            self.idle(Duration::from_millis(250)).await;
        }
        let (href, state, title) = committed.with_context(|| format!("Safari did not load {url} in {} s", OPEN_TIME.as_secs()))?;
        let loading = if state == "loading" { " (still loading)" } else { "" };
        let named = if title.is_empty() { String::new() } else { format!(" ({})", ops::short(&title, 80)) };
        Ok(Outcome::new(
            format!("opened {href}{named}{loading}"),
            json!({ "url": url, "finalUrl": href, "title": title, "readyState": state, "via": "webinspector" }),
        ))
    }

    /// `window.open` from the page in front: Safari makes a new tab.
    async fn open_tab(&mut self, app: &str, key: &Key, url: &str, before: &[PageInfo]) -> Result<Outcome> {
        let known: HashSet<u64> = before.iter().map(|p| p.id).collect();
        self.eval(key, &format!("(window.open({},'_blank','noopener'),true)", js_str(url)), true, CALL_TIME).await?;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            self.idle(Duration::from_millis(400)).await;
            let pages = self.listing(app).await?;
            let mut fresh: Vec<&PageInfo> = pages.iter().filter(|p| !known.contains(&p.id)).collect();
            fresh.sort_by_key(|p| !ops::same_page(url, &p.url));
            let Some(page) = fresh.first().map(|p| (*p).clone()) else { continue };
            let key = self.attach(app, &page).await?;
            self.current = Some(key.clone());
            // Let the new tab's document arrive.
            while Instant::now() < deadline {
                if let Ok(Json::Array(v)) = self.eval(&key, "[location.href,document.readyState,document.title]", false, Duration::from_secs(2)).await
                    && v.len() == 3
                {
                    let href = ops::value_text(&v[0]);
                    if href != "about:blank" && !href.is_empty() && v[1] != "loading" {
                        let title = ops::value_text(&v[2]);
                        return Ok(Outcome::new(
                            format!("opened {href} in a new Safari tab ({})", ops::short(&title, 80)),
                            json!({ "url": url, "finalUrl": href, "title": title, "tab": page.id, "via": "webinspector" }),
                        ));
                    }
                }
                self.idle(Duration::from_millis(250)).await;
            }
            bail!("the new Safari tab did not finish loading {url}");
        }
        bail!("Safari did not open a new tab (blocked as a pop-up?)")
    }

    /// After the clipboard route: is Safari showing `url`?
    async fn confirm(&mut self, url: &str) -> Result<Outcome> {
        let app = self.safari(Duration::from_secs(3)).await?;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let pages = self.listing(&app).await?;
            if let Some(p) = pages.iter().find(|p| ops::same_page(url, &p.url)).cloned() {
                if let Ok(key) = self.attach(&app, &p).await {
                    self.current = Some(key);
                }
                return Ok(Outcome::new(format!("opened {}", p.url), json!({ "url": url, "finalUrl": p.url, "via": "clipboard" })));
            }
            if Instant::now() >= deadline {
                bail!(
                    "Safari does not show {url}; if the iPhone asks whether Safari may paste, tap Allow Paste \
                     (or Settings > Apps > Safari > Paste from Other Apps > Allow) and try again"
                );
            }
            self.idle(Duration::from_millis(500)).await;
        }
    }

    async fn find(&mut self, key: &Key, by: FindBy, query: &str, name: Option<&str>, action: &FindAction) -> Result<Outcome> {
        let (action_name, text) = match action {
            FindAction::List => ("list", None),
            FindAction::Click => ("click", None),
            FindAction::Fill(t) => ("fill", Some(t.as_str())),
        };
        let args = json!({ "op": "find", "by": by.name(), "query": query, "name": name, "action": action_name, "text": text, "limit": 10 });
        let r = self.helper(key, args, !matches!(action, FindAction::List)).await?;
        let count = r["count"].as_u64().unwrap_or(0);
        if count == 0 {
            bail!("nothing on the page matches {} {}", by.name(), js_str(query));
        }
        let snap = json!({ "nodes": r["matches"] });
        let nodes = ops::nodes(&snap)?;
        let mut lines: Vec<String> = Vec::new();
        if let Some(a) = r["action"].as_object() {
            let element = a.get("element").and_then(Json::as_str).unwrap_or("element");
            lines.push(match action {
                FindAction::Fill(t) => format!("filled {element} with {} characters", t.chars().count()),
                _ => format!("clicked {element}"),
            });
        }
        lines.push(format!("{count} match{}", if count == 1 { "" } else { "es" }));
        for n in &nodes {
            let mut line = format!("@{} [{}] {}", n.reference, n.role, js_str(&n.name));
            for e in &n.extras {
                line.push(' ');
                line.push_str(e);
            }
            let [x, y, w, h] = n.rect;
            line.push_str(&format!(" ({x},{y} {w}x{h})"));
            lines.push(line);
        }
        if !matches!(action, FindAction::List) {
            self.idle(Duration::from_millis(300)).await;
        }
        Ok(Outcome::new(lines.join("\n"), json!({ "count": count, "matches": r["matches"], "action": r["action"] })))
    }

    async fn wait(&mut self, key: &Key, until: &Until, timeout: Duration) -> Result<Outcome> {
        let started = Instant::now();
        let (probe, what) = match until {
            Until::Text(t) => (
                format!("!!(document.body&&document.body.innerText.toLowerCase().includes({}))", js_str(&t.to_lowercase())),
                format!("text {}", js_str(t)),
            ),
            Until::Visible(t) => (helper_call(&json!({ "op": "check", "check": "visible", "target": t })), t.clone()),
            Until::Absent(t) => (helper_call(&json!({ "op": "check", "check": "hidden", "target": t })), format!("{t} to go away")),
        };
        let helper = !matches!(until, Until::Text(_));
        loop {
            match self.eval(key, &probe, false, Duration::from_secs(3)).await {
                Ok(v) => {
                    let hit = if helper { helper_result(v)?.as_bool().unwrap_or(false) } else { v == true };
                    if hit {
                        let ms = started.elapsed().as_millis() as u64;
                        return Ok(Outcome::new(format!("found {what} after {ms} ms"), json!({ "waitedMs": ms })));
                    }
                }
                // A navigation in between: ask again.
                Err(e) => tracing::debug!("web inspector: wait probe: {e:#}"),
            }
            if started.elapsed() >= timeout {
                bail!("timed out after {} ms waiting for {what}", timeout.as_millis());
            }
            self.idle(Duration::from_millis(200)).await;
        }
    }

    /// The page's picture, its metrics, the CSS size taken, and whether a
    /// long page was cut (the PNG stays under ~24 megapixels).
    async fn page_png(&mut self, key: &Key, full: bool) -> Result<(Vec<u8>, Json, (f64, f64), bool)> {
        let m = self.helper(key, json!({ "op": "metrics" }), false).await?;
        let n = |k: &str| m[k].as_f64().unwrap_or(0.0).round().max(1.0);
        let (system, w, h, cut) = if full {
            let dpr = m["dpr"].as_f64().filter(|d| *d > 0.0).unwrap_or(1.0);
            let (w, h) = (n("scrollWidth"), n("scrollHeight"));
            let most = (24_000_000.0 / (w * dpr * dpr)).floor().max(1.0);
            ("Page", w, h.min(most), h > most)
        } else {
            ("Viewport", n("innerWidth"), n("innerHeight"), false)
        };
        let params = json!({ "x": 0, "y": 0, "width": w, "height": h, "coordinateSystem": system });
        let r = self.call(key, "Page.snapshotRect", params, Duration::from_secs(15)).await?;
        let url = r["dataURL"].as_str().context("Safari sent no picture")?;
        Ok((ops::data_url(url)?, m, (w, h), cut))
    }

    async fn page_shot(&mut self, key: &Key, full: bool) -> Result<Outcome> {
        let (png, m, (w, h), cut) = self.page_png(key, full).await?;
        let picture = screenshot::validate(png).await.context("the page picture")?;
        let what = match (full, cut) {
            (false, _) => "the page's viewport".to_string(),
            (true, false) => "the whole page".to_string(),
            (true, true) => format!("the page's first {h} css px (of {}; the picture's size limit)", m["scrollHeight"]),
        };
        let data = json!({ "width": picture.width, "height": picture.height, "url": m["url"], "full": full, "cut": cut,
            "css": { "width": w, "height": h } });
        Ok(Outcome {
            png: Some(picture.png),
            ..Outcome::new(format!("{what}, {}x{} px", picture.width, picture.height), data)
        })
    }

    /// Where an element is on the phone's screen: scrolled into view, then
    /// the page's picture is found in a phone screenshot.
    async fn locate(&mut self, key: &Key, target: &str) -> Result<Outcome> {
        let loc = self.helper(key, json!({ "op": "locate", "target": target }), false).await?;
        let m = &loc["metrics"];
        let zoom = m["viewport"]["scale"].as_f64().unwrap_or(1.0);
        if (zoom - 1.0).abs() > 0.02 {
            bail!("the page is zoomed ({zoom:.2}x); --real needs it at 100% (or leave out --real)");
        }
        let inner = m["innerWidth"].as_f64().filter(|w| *w > 0.0).context("the page has no width")?;
        // Let the scroll settle before both pictures.
        self.idle(Duration::from_millis(350)).await;
        let (page_png, ..) = self.page_png(key, false).await?;
        let phone = {
            let mut lease = self.services.acquire().await?;
            let shot = screenshot::capture(lease.tunnel()).await.context("phone screenshot")?;
            lease.keep();
            shot
        };
        let (phone_png, phone_width) = (phone.png, phone.width as f64);
        let fit = tokio::task::spawn_blocking(move || calibrate::fit_png(&phone_png, &page_png))
            .await
            .context("matching the page to the screen")?
            .context("couldn't place the page on the screen")?;
        let per_css = phone_width / inner;
        let (cx, cy) = (loc["x"].as_f64().unwrap_or(0.0), loc["y"].as_f64().unwrap_or(0.0));
        let (x, y) = (cx * per_css, fit.offset + cy * per_css);
        let element = loc["element"].as_str().unwrap_or("element").to_string();
        let mut message = format!("tapped {element}");
        if let Some(c) = loc["covered"].as_str() {
            message.push_str(&format!(" (under {c}: the tap lands on that)"));
        }
        let data = json!({ "element": element, "rect": loc["rect"], "covered": loc["covered"], "screenPixels": { "x": x, "y": y },
            "webViewTop": fit.offset, "matchError": fit.error });
        Ok(Outcome { tap: Some((x, y)), ..Outcome::new(message, data) })
    }
}

/// `--tab`: a page id, or part of a page's address or title.
fn pick_tab(pages: &[PageInfo], tab: &str) -> Result<PageInfo> {
    if let Ok(id) = tab.parse::<u64>()
        && let Some(p) = pages.iter().find(|p| p.id == id)
    {
        return Ok(p.clone());
    }
    let t = tab.to_lowercase();
    pages
        .iter()
        .find(|p| p.url.to_lowercase().contains(&t) || p.title.to_lowercase().contains(&t))
        .cloned()
        .with_context(|| {
            let list: Vec<String> = pages.iter().map(|p| format!("{} {}", p.id, js_str(&p.title))).collect();
            format!("no Safari tab matches {}; tabs: {}", js_str(tab), list.join(", "))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: u64, title: &str, url: &str) -> PageInfo {
        PageInfo { id, kind: "WIRTypeWebPage".into(), title: title.into(), url: url.into() }
    }

    #[test]
    fn tabs_are_picked_by_id_address_or_title() {
        let pages = [info(1, "Example Domain", "https://example.com/"), info(4, "Wikipedia", "https://www.wikipedia.org/")];
        assert_eq!(pick_tab(&pages, "4").unwrap().id, 4);
        assert_eq!(pick_tab(&pages, "EXAMPLE").unwrap().id, 1);
        assert_eq!(pick_tab(&pages, "wikipedia.org").unwrap().id, 4);
        let e = pick_tab(&pages, "nothing").unwrap_err().to_string();
        assert!(e.contains("no Safari tab matches") && e.contains("4 \"Wikipedia\""), "{e}");
    }

    #[test]
    fn runtime_results_become_values() {
        assert_eq!(value_of(&json!({ "type": "string", "value": "x" })), json!("x"));
        assert_eq!(value_of(&json!({ "type": "undefined" })), Json::Null);
        assert_eq!(value_of(&json!({ "type": "object", "subtype": "node", "description": "body" })), json!("body"));
        assert_eq!(thrown(&json!({ "description": "ReferenceError: x" })), "ReferenceError: x");
    }

    #[test]
    fn errors_say_what_to_do() {
        let e = anyhow::Error::from(WebError::NoPage(format!("no inspectable Safari page; {HINT}")));
        assert!(e.to_string().contains("Settings > Apps > Safari > Advanced > Web Inspector"));
        assert!(matches!(e.downcast_ref::<WebError>(), Some(WebError::NoPage(_))));
        assert_eq!(WebError::Unavailable("x".into()).to_string(), "Web Inspector unavailable: x");
    }

    #[test]
    fn requests_outside_a_session_are_refused() {
        let source = Source::default();
        let r = source.submit(Request { op: Op::Tabs, tab: None });
        assert!(r.is_err());
    }
}
