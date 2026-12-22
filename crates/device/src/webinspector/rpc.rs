//! webinspectord's RPC layer: 4-byte big-endian length + binary plist
//! frames carrying `{__selector, __argument}` dictionaries, and the state
//! they report (inspectable apps and their pages).
//!
//! Proven on iOS 27 over lockdown (`com.apple.webinspector`, TLS) and the
//! RSD shim (`com.apple.webinspector.shim.remote`, RSDCheckin, no TLS):
//! `_rpc_reportIdentifier:` is answered with `_rpc_reportCurrentState:` and
//! `_rpc_reportConnectedApplicationList:`; `_rpc_forwardGetListing:` with
//! `_rpc_applicationSentListing:`; page traffic comes back as
//! `_rpc_applicationSentData:`.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use plist::{Dictionary, Value};

/// Safari's bundle identifier.
pub const SAFARI: &str = "com.apple.mobilesafari";
/// Frames larger than this are refused (a page screenshot is a few MB).
pub const MAX_FRAME: usize = 128 * 1024 * 1024;

/// One frame: length, then the binary plist.
pub fn frame(value: &Value) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    value.to_writer_binary(&mut body)?;
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// A selector message, stamped with our connection identifier, framed;
/// followed by the blank frame webinspectord expects after each message
/// (as Safari's own frontend sends; without it some replies stall).
pub fn message(selector: &str, mut args: Dictionary, connection: &str) -> Result<Vec<u8>> {
    args.insert("WIRConnectionIdentifierKey".into(), connection.into());
    let mut msg = Dictionary::new();
    msg.insert("__selector".into(), selector.into());
    msg.insert("__argument".into(), Value::Dictionary(args));
    let mut out = frame(&Value::Dictionary(msg))?;
    out.extend(frame(&Value::String(" ".into()))?);
    Ok(out)
}

/// Collects bytes into whole frames.
#[derive(Default)]
pub struct Frames(Vec<u8>);

impl Frames {
    /// Add what arrived; the dictionaries it completes. Non-dictionary
    /// frames (blank keep-alives) are skipped.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Dictionary>> {
        self.0.extend_from_slice(bytes);
        let mut out = Vec::new();
        loop {
            if self.0.len() < 4 {
                return Ok(out);
            }
            let len = u32::from_be_bytes(self.0[..4].try_into().unwrap()) as usize;
            if len > MAX_FRAME {
                bail!("webinspector frame of {len} bytes refused");
            }
            if self.0.len() < 4 + len {
                return Ok(out);
            }
            let value: Value = plist::from_bytes(&self.0[4..4 + len])?;
            self.0.drain(..4 + len);
            if let Value::Dictionary(d) = value {
                out.push(d);
            }
        }
    }
}

/// An inspectable app (a process with web content).
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub id: String,
    pub bundle: String,
    pub name: String,
    /// WIRIsApplicationActiveKey: 2 seen for Safari in front.
    pub active: i64,
}

/// One inspectable page of an app.
#[derive(Debug, Clone, PartialEq)]
pub struct PageInfo {
    pub id: u64,
    pub kind: String,
    pub title: String,
    pub url: String,
}

impl PageInfo {
    /// A web page (not a JSContext or an automation session).
    pub fn is_web(&self) -> bool {
        matches!(self.kind.as_str(), "WIRTypeWebPage" | "WIRTypeWeb" | "WIRTypePage")
    }
}

/// What a message from webinspectord says.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    /// `_rpc_reportCurrentState:`, with Remote Automation's availability.
    State(Automation),
    Apps(Vec<App>),
    AppUp(App),
    AppGone(String),
    Listing { app: String, pages: Vec<PageInfo> },
    /// Page protocol text for our sender `dest`.
    Data { dest: String, text: String },
    Other(String),
}

fn string(d: &Dictionary, key: &str) -> String {
    d.get(key).and_then(Value::as_string).unwrap_or("").to_string()
}

fn app(d: &Dictionary) -> Option<App> {
    let id = d.get("WIRApplicationIdentifierKey").and_then(Value::as_string)?.to_string();
    let active = match d.get("WIRIsApplicationActiveKey") {
        Some(Value::Integer(i)) => i.as_signed().unwrap_or(0),
        Some(Value::Boolean(b)) => *b as i64,
        _ => 0,
    };
    Some(App { id, bundle: string(d, "WIRApplicationBundleIdentifierKey"), name: string(d, "WIRApplicationNameKey"), active })
}

fn pages(listing: &Dictionary) -> Vec<PageInfo> {
    let mut out: Vec<PageInfo> = listing
        .values()
        .filter_map(|p| {
            let p = p.as_dictionary()?;
            Some(PageInfo {
                id: p.get("WIRPageIdentifierKey")?.as_unsigned_integer()?,
                kind: string(p, "WIRTypeKey"),
                title: string(p, "WIRTitleKey"),
                url: string(p, "WIRURLKey"),
            })
        })
        .collect();
    out.sort_by_key(|p| p.id);
    out
}

/// Read a message.
pub fn parse(msg: &Dictionary) -> Incoming {
    let selector = msg.get("__selector").and_then(Value::as_string).unwrap_or("");
    let empty = Dictionary::new();
    let arg = msg.get("__argument").and_then(Value::as_dictionary).unwrap_or(&empty);
    match selector {
        "_rpc_reportCurrentState:" => {
            Incoming::State(Automation::parse(arg.get("WIRAutomationAvailabilityKey").and_then(Value::as_string)))
        }
        "_rpc_reportConnectedApplicationList:" => Incoming::Apps(
            arg.get("WIRApplicationDictionaryKey")
                .and_then(Value::as_dictionary)
                .map(|d| d.values().filter_map(|v| v.as_dictionary().and_then(app)).collect())
                .unwrap_or_default(),
        ),
        "_rpc_applicationConnected:" | "_rpc_applicationUpdated:" => match app(arg) {
            Some(a) => Incoming::AppUp(a),
            None => Incoming::Other(selector.into()),
        },
        "_rpc_applicationDisconnected:" => Incoming::AppGone(string(arg, "WIRApplicationIdentifierKey")),
        "_rpc_applicationSentListing:" => Incoming::Listing {
            app: string(arg, "WIRApplicationIdentifierKey"),
            pages: arg.get("WIRListingKey").and_then(Value::as_dictionary).map(pages).unwrap_or_default(),
        },
        "_rpc_applicationSentData:" => {
            let text = match arg.get("WIRMessageDataKey") {
                Some(Value::Data(d)) => String::from_utf8_lossy(d).into_owned(),
                Some(Value::String(s)) => s.clone(),
                _ => return Incoming::Other(selector.into()),
            };
            Incoming::Data { dest: string(arg, "WIRDestinationKey"), text }
        }
        other => Incoming::Other(other.into()),
    }
}

/// Remote Automation (Settings > Apps > Safari > Advanced), as
/// `WIRAutomationAvailabilityKey` reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Automation {
    Available,
    NotAvailable,
    #[default]
    Unknown,
}

impl Automation {
    fn parse(value: Option<&str>) -> Self {
        match value {
            Some("WIRAutomationAvailabilityAvailable") => Self::Available,
            Some("WIRAutomationAvailabilityNotAvailable") => Self::NotAvailable,
            _ => Self::Unknown,
        }
    }
}

/// Apps and listings as last reported.
#[derive(Default)]
pub struct State {
    pub apps: BTreeMap<String, App>,
    pub listings: BTreeMap<String, Vec<PageInfo>>,
    /// Bumped by every listing, to wait for a fresh one.
    pub listing_count: u64,
    /// Any report at all (the service talks).
    pub reported: bool,
    /// The app list came (an empty one too).
    pub apps_reported: bool,
    /// From the last `_rpc_reportCurrentState:` (None: none yet).
    pub automation: Option<Automation>,
}

impl State {
    /// Update from a message; page data is returned for routing.
    pub fn apply(&mut self, incoming: Incoming) -> Option<(String, String)> {
        match incoming {
            Incoming::State(automation) => {
                self.reported = true;
                self.automation = Some(automation);
            }
            Incoming::Apps(apps) => {
                self.reported = true;
                self.apps_reported = true;
                self.apps = apps.into_iter().map(|a| (a.id.clone(), a)).collect();
            }
            Incoming::AppUp(a) => {
                self.apps.insert(a.id.clone(), a);
            }
            Incoming::AppGone(id) => {
                self.apps.remove(&id);
                self.listings.remove(&id);
            }
            Incoming::Listing { app, pages } => {
                self.listings.insert(app, pages);
                self.listing_count += 1;
            }
            Incoming::Data { dest, text } => return Some((dest, text)),
            Incoming::Other(_) => {}
        }
        None
    }

    /// Safari's app identifier, if it is inspectable now.
    pub fn safari(&self) -> Option<&App> {
        self.apps.values().filter(|a| a.bundle == SAFARI).max_by_key(|a| a.active)
    }
}

/// `_rpc_forwardGetListing:` arguments.
pub fn get_listing(app: &str) -> Dictionary {
    Dictionary::from_iter([("WIRApplicationIdentifierKey".to_string(), Value::from(app))])
}

/// `_rpc_requestApplicationLaunch:` arguments.
pub fn launch(bundle: &str) -> Dictionary {
    Dictionary::from_iter([("WIRApplicationBundleIdentifierKey".to_string(), Value::from(bundle))])
}

/// `_rpc_forwardSocketSetup:` arguments: attach `sender` to a page.
pub fn socket_setup(app: &str, page: u64, sender: &str) -> Dictionary {
    Dictionary::from_iter([
        ("WIRApplicationIdentifierKey".to_string(), Value::from(app)),
        ("WIRPageIdentifierKey".to_string(), Value::Integer(page.into())),
        ("WIRSenderKey".to_string(), Value::from(sender)),
        ("WIRMessageDataTypeChunkSupportedKey".to_string(), Value::Integer(0.into())),
        ("WIRAutomaticallyPause".to_string(), Value::Boolean(false)),
    ])
}

/// `_rpc_forwardSocketData:` arguments: protocol text for a page.
pub fn socket_data(app: &str, page: u64, sender: &str, text: &str) -> Dictionary {
    Dictionary::from_iter([
        ("WIRApplicationIdentifierKey".to_string(), Value::from(app)),
        ("WIRPageIdentifierKey".to_string(), Value::Integer(page.into())),
        ("WIRSessionIdentifierKey".to_string(), Value::from(sender)),
        ("WIRSenderKey".to_string(), Value::from(sender)),
        ("WIRSocketDataKey".to_string(), Value::Data(text.as_bytes().to_vec())),
    ])
}

/// `_rpc_forwardDidClose:` arguments: detach.
pub fn did_close(app: &str, page: u64, sender: &str) -> Dictionary {
    Dictionary::from_iter([
        ("WIRApplicationIdentifierKey".to_string(), Value::from(app)),
        ("WIRPageIdentifierKey".to_string(), Value::Integer(page.into())),
        ("WIRSenderKey".to_string(), Value::from(sender)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(pairs: &[(&str, Value)]) -> Dictionary {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    fn msg(selector: &str, arg: Dictionary) -> Dictionary {
        dict(&[("__selector", selector.into()), ("__argument", Value::Dictionary(arg))])
    }

    #[test]
    fn messages_are_framed_with_a_blank_frame_after() {
        let bytes = message("_rpc_reportIdentifier:", Dictionary::new(), "CONN").unwrap();
        let mut frames = Frames::default();
        // Fed a byte at a time, the same frames come out.
        let mut got = Vec::new();
        for b in &bytes {
            got.extend(frames.push(std::slice::from_ref(b)).unwrap());
        }
        assert_eq!(got.len(), 1, "the blank string frame is skipped");
        assert_eq!(got[0].get("__selector").and_then(Value::as_string), Some("_rpc_reportIdentifier:"));
        let arg = got[0].get("__argument").and_then(Value::as_dictionary).unwrap();
        assert_eq!(arg.get("WIRConnectionIdentifierKey").and_then(Value::as_string), Some("CONN"));
        // Two frames: the message and " ".
        let first = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let blank: Value = plist::from_bytes(&bytes[4 + first + 4..]).unwrap();
        assert_eq!(blank, Value::String(" ".into()));
    }

    #[test]
    fn oversized_frames_are_refused() {
        let mut frames = Frames::default();
        assert!(frames.push(&(MAX_FRAME as u32 + 1).to_be_bytes()).is_err());
    }

    #[test]
    fn app_lists_and_listings_are_read() {
        let safari = dict(&[
            ("WIRApplicationIdentifierKey", "PID:5880".into()),
            ("WIRApplicationBundleIdentifierKey", SAFARI.into()),
            ("WIRApplicationNameKey", "Safari".into()),
            ("WIRIsApplicationActiveKey", Value::Integer(2.into())),
        ]);
        let other = dict(&[
            ("WIRApplicationIdentifierKey", "PID:284".into()),
            ("WIRApplicationBundleIdentifierKey", "com.apple.textunderstandingd".into()),
        ]);
        let list = msg(
            "_rpc_reportConnectedApplicationList:",
            dict(&[(
                "WIRApplicationDictionaryKey",
                Value::Dictionary(dict(&[("PID:5880", Value::Dictionary(safari)), ("PID:284", Value::Dictionary(other))])),
            )]),
        );
        let mut state = State::default();
        assert_eq!(state.apply(parse(&list)), None);
        assert!(state.reported);
        assert_eq!(state.safari().unwrap().id, "PID:5880");
        assert_eq!(state.safari().unwrap().active, 2);
        let page = |id: u64, kind: &str, url: &str| {
            Value::Dictionary(dict(&[
                ("WIRPageIdentifierKey", Value::Integer(id.into())),
                ("WIRTypeKey", kind.into()),
                ("WIRTitleKey", "T".into()),
                ("WIRURLKey", url.into()),
            ]))
        };
        let listing = msg(
            "_rpc_applicationSentListing:",
            dict(&[
                ("WIRApplicationIdentifierKey", "PID:5880".into()),
                (
                    "WIRListingKey",
                    Value::Dictionary(dict(&[
                        ("3", page(3, "WIRTypeWebPage", "https://b/")),
                        ("1", page(1, "WIRTypeWebPage", "https://a/")),
                        ("7", page(7, "WIRTypeJavaScript", "")),
                    ])),
                ),
            ]),
        );
        state.apply(parse(&listing));
        let pages = &state.listings["PID:5880"];
        assert_eq!(pages.iter().map(|p| p.id).collect::<Vec<_>>(), [1, 3, 7]);
        assert!(pages[0].is_web() && !pages[2].is_web());
        assert_eq!(state.listing_count, 1);
        state.apply(parse(&msg("_rpc_applicationDisconnected:", dict(&[("WIRApplicationIdentifierKey", "PID:5880".into())]))));
        assert!(state.safari().is_none() && state.listings.is_empty());
    }

    #[test]
    fn current_state_reports_remote_automation() {
        let report = |v: Option<&str>| {
            let arg = v.map_or_else(Dictionary::new, |v| dict(&[("WIRAutomationAvailabilityKey", v.into())]));
            msg("_rpc_reportCurrentState:", arg)
        };
        let mut state = State::default();
        assert_eq!(state.automation, None);
        state.apply(parse(&report(Some("WIRAutomationAvailabilityAvailable"))));
        assert!(state.reported && !state.apps_reported);
        assert_eq!(state.automation, Some(Automation::Available));
        state.apply(parse(&report(Some("WIRAutomationAvailabilityNotAvailable"))));
        assert_eq!(state.automation, Some(Automation::NotAvailable));
        state.apply(parse(&report(Some("WIRAutomationAvailabilityUnknown"))));
        assert_eq!(state.automation, Some(Automation::Unknown));
        state.apply(parse(&report(None)));
        assert_eq!(state.automation, Some(Automation::Unknown));
        state.apply(parse(&msg("_rpc_reportConnectedApplicationList:", Dictionary::new())));
        assert!(state.apps_reported && state.safari().is_none());
    }

    #[test]
    fn page_data_is_routed_by_destination() {
        let data = msg(
            "_rpc_applicationSentData:",
            dict(&[("WIRDestinationKey", "SENDER".into()), ("WIRMessageDataKey", Value::Data(b"{\"id\":1}".to_vec()))]),
        );
        let mut state = State::default();
        assert_eq!(state.apply(parse(&data)), Some(("SENDER".into(), "{\"id\":1}".into())));
        assert_eq!(parse(&msg("_rpc_reportConnectedDriverList:", Dictionary::new())), Incoming::Other("_rpc_reportConnectedDriverList:".into()));
    }

    #[test]
    fn socket_arguments_name_the_page_and_sender() {
        let d = socket_data("PID:1", 4, "S", "{}");
        assert_eq!(d.get("WIRPageIdentifierKey").and_then(Value::as_unsigned_integer), Some(4));
        assert_eq!(d.get("WIRSocketDataKey"), Some(&Value::Data(b"{}".to_vec())));
        assert_eq!(d.get("WIRSessionIdentifierKey").and_then(Value::as_string), Some("S"));
        let s = socket_setup("PID:1", 4, "S");
        assert_eq!(s.get("WIRAutomaticallyPause"), Some(&Value::Boolean(false)));
    }
}
