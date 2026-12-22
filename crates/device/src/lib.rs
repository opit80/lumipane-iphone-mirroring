//! Phone connection: usbmuxd (TCP_NODELAY), CoreDeviceProxy tunnel,
//! Developer Disk Image, displayservice media session, RTCP feedback, HID
//! execution, and reconnect. Everything runs on one dedicated network thread.

#[cfg(windows)]
pub mod amds;
#[cfg(windows)]
pub mod apple_service;
pub mod apps;
pub mod clipboard;
pub mod conn;
pub mod docs;
pub mod ddi;
pub mod feedback;
pub mod hid;
pub mod media;
pub mod orientation;
pub mod pairing;
pub mod paths;
pub mod phones;
pub mod session;
pub mod screenshot;
mod services;
mod service_transport;
mod setup;
mod usb_extras;
#[cfg(target_os = "linux")]
mod usb_linux;
pub mod webinspector;
pub mod wifi;

pub use feedback::RctlMode;
pub use session::{
    DeviceEvent, DeviceHandle, DeviceInfo, InputSender, KeyframeRequester, MediaSink, NEEDS_27, Options, Transport, USER_DISCONNECT,
    start,
};
