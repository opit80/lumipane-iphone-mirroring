# Linux

> **Experimental.** The Linux port has not been rebuilt or tested since the
> latest changes to Lumipane.

Lumipane mirrors and controls an iPhone on Linux using X11/XWayland, wgpu and
FFmpeg. Vulkan is the default renderer; the device and input protocols are
shared with Windows. Native Wayland windows are not supported: a Wayland session
must provide XWayland and a usable `DISPLAY`.

## Tools

| Tool | Why |
|---|---|
| Rust stable, Cargo and a C compiler | Build the `app` package |
| FFmpeg 9 development libraries and pkg-config | HEVC/AAC decoding and generated bindings; `libavcodec >=63`, `libavutil >=61` |
| Clang / libclang | bindgen; `/usr/lib` is a common Linux location |
| ALSA development libraries | CPAL audio output; optional `pipewire-alsa` routes ALSA to PipeWire |
| X11 or XWayland, Vulkan loader and a GPU Vulkan driver | Window creation and default rendering |
| System fonts / fontconfig | Status pages, toolbar, panel and editor text |
| usbmuxd | USB communication; not required to compile or reconnect over already-paired Wi-Fi |
| Desktop portal with a FileChooser backend, or kdialog / zenity | Screenshot editor Save as; portal first, then kdialog, then zenity |

The Arch package declares runtime dependencies on `glibc`, `gcc-libs`, `ffmpeg`,
`libavcodec.so=63-64`, `libavutil.so=61-64`, `usbmuxd`, `vulkan-icd-loader`,
`libx11`, `libxcb`, `libxi`, `libxrandr`, `libxcursor`, `libxkbcommon`,
`libxkbcommon-x11`, `fontconfig` and `alsa-lib`. Build dependencies are `cargo`,
`clang`, `pkgconf` and `desktop-file-utils`. XWayland, a GPU driver and fonts are
still needed for the relevant desktop even though PKGBUILD lists them as
optional packages. libimobiledevice supplies optional `idevice_id` and
`idevicepair` diagnostics; Lumipane does not link directly to it or libplist.

## Build, run and install

From the repository root:

```sh
./derle.sh --help
./derle.sh
./derle.sh --calistir --console
```

The script builds only `app` in release mode. It checks Rust/Cargo, a C compiler,
pkg-config, FFmpeg and ALSA development files, libclang and the Vulkan loader.
Missing dependencies produce package suggestions for Arch/CachyOS,
Debian/Ubuntu or Fedora; the script does not install packages. Older FFmpeg
packages do not meet its version checks. Cargo can fetch missing crates unless
`LUMIPANE_OFFLINE=1` is set. System Rust/Cargo and a configured rustup toolchain
are both supported.

The executable is `target/release/Lumipane`, or
`$CARGO_TARGET_DIR/release/Lumipane`. The script adds `$HOME/.cargo/bin` to PATH,
finds libclang in common native SDK locations and gets the FFmpeg prefix from
pkg-config. Nonempty `LIBCLANG_PATH` and `FFMPEG_DIR` overrides are preserved.
These exports override the shared Cargo configuration's Windows SDK defaults.

Install or update for the current user, without sudo:

```sh
LUMIPANE_OFFLINE=1 ./derle.sh --kur
```

The default prefix is `~/.local`; set `LUMIPANE_PREFIX` to override it. The
installer writes `bin/lumipane`, `share/applications/Lumipane.desktop` and
48, 64, 128 and 256 px icons under `share/icons/hicolor/`. The desktop entry uses
an escaped absolute executable path, so `~/.local/bin` need not be on PATH.
`StartupWMClass=Lumipane` matches the X11 window class. Available desktop-entry
validation and desktop/icon cache tools are run automatically.

Install a trusted, already-built local executable without Cargo or SDK checks:

```sh
LUMIPANE_BINARY="$PWD/target/release/Lumipane" ./derle.sh --kur
```

`LUMIPANE_BINARY` is accepted only with `--kur`; a build failure does not select
it automatically. The installer records relative paths and SHA-256 checksums in
`<prefix>/share/lumipane/install-manifest.tsv`. Updates refuse to overwrite
untracked or modified files. Removal deletes only unchanged tracked files;
modified files and their manifest entries remain. Without a manifest, nothing
is removed. Move legacy, untracked installation files aside before installing.

```sh
./derle.sh --kaldir
```

Use the same prefix for installation and removal. Neither operation stops a
running instance; executable replacement is atomic, and the new binary takes
effect after restarting. Application data is preserved. The prefix controls
installation files, independently of the XDG application data directory below.
The script reports missing usbmuxd or udev activation rules but never modifies
services or rules. A `static` usbmuxd systemd unit is normal: udev generally
starts it when a phone is attached. See `packaging/linux/USB.md` for diagnostics.

### Arch package

`packaging/linux/PKGBUILD` consumes an archive of this local checkout, including
uncommitted files, and does not fetch upstream. Keep the archive version in sync
with `pkgver` (currently `0.6.0`):

```sh
package_dir="$(mktemp -d)"
cp packaging/linux/PKGBUILD "$package_dir/"
tar --exclude=./.git --exclude=./target --exclude=./third_party \
    -czf "$package_dir/lumipane-0.6.0.tar.gz" .
(cd "$package_dir" && makepkg -si)
```

The package builds with `cargo build --release --locked --offline -p app`.
Populate the build user's Cargo cache beforehand; a clean chroot needs its own
cache. Installation is under `/usr`, with pacman managing removal and desktop
caches. The declared FFmpeg SONAME dependencies pin the FFmpeg 9 ABI; the build
script's minimum-version checks alone do not guarantee a future ABI works.

## Options and diagnostics

Use `target/release/Lumipane --help` (or installed `lumipane --help`) for CLI
help. Pass application arguments after `./derle.sh --calistir`.

| Option | Effect |
|---|---|
| `--doctor` | Print a read-only Linux prerequisite report and exit, without opening an app window or phone session |
| `--console` | Log to the terminal instead of the release log file |
| `--overlay` | Start with the latency overlay; <kbd>F10</kbd> toggles it |
| `--timings-csv FILE` | Write stage timestamps per presented frame; no scanout columns |
| `--vsync` | Present with vsync instead of the default no-vsync mode |
| `--no-wifi` | USB only; disable Wi-Fi pairing and fallback |
| `--no-auto-ddi` | Do not install the Developer Disk Image automatically |
| `--rctl pmd3\|idevice\|off` | RTCP rate-control layout; default `pmd3` |

The hidden `--setup-display WxH` option belongs to the Windows iPad setup flow;
it does not enable a Linux second display.

`--doctor` checks USB, pairing-record readability, LAN/mDNS/firewall state,
FFmpeg and hardware devices, wgpu adapters, X11, audio and the desktop portal.
Probes share a 2.6-second budget. Exit code 1 means at least one error; warnings
alone return 0. Run it in the normal desktop session. Hardware-device creation
does not establish working HEVC hardware decoding, audio enumeration does not
establish audible playback, and readable pairing files do not prove trust.

### Environment

| Environment | Effect |
|---|---|
| `RUST_LOG` | Log filter, e.g. `info,device::usb_linux=debug` |
| `USBMUXD_SOCKET_ADDRESS` | Override `UNIX:/var/run/usbmuxd`; accepts `UNIX:/path`, `host:port` or `[IPv6]:port` |
| `MIRROR_DECODE=sw` | Force software HEVC decoding |
| `MIRROR_DECODE=vulkan` | Opt into shared-device Vulkan Video decoding; see below. Other values use the default CUDA → VAAPI → software path |
| `MIRROR_LINUX_RENDERER=auto\|vulkan\|gl` | `auto` uses Vulkan. `gl` (alias `egl`) tries OpenGL/EGL, falling back to Vulkan if initialization fails |
| `MIRROR_LINUX_ALPHA=auto\|premultiplied\|postmultiplied\|inherit\|opaque` | Surface alpha override; an explicitly requested unsupported mode fails initialization |
| `MIRROR_LINUX_EDGES=auto\|layered\|shape` | `auto` and `layered` try cached ARGB edges for an opaque surface; `shape` disables the extra edge window |
| `MIRROR_SCALER=bilinear` | Use the legacy bilinear video scaler; otherwise area scaling |
| `MIRROR_SHARP_SIZES=0` | Disable rational-ratio sharp size presets and use percentage sizing |
| `MIRROR_BODY_COLOR=<name>\|#rrggbb` | Override the drawn phone body's colour |
| `MIRROR_TOUCH=uhs\|indigo` | Override touch transport; default UHS on USB, Indigo on Wi-Fi |
| `MIRROR_NAGLE=1` | Leave Nagle enabled on the TCP usbmuxd connection. Any defined value, including `0`, has this effect; unset to restore NODELAY. Does not affect Unix sockets |
| `MIRROR_BITRATE=<integer>` | Session-start screen-video offer cap in Mbit/s, clamped to 1–100; unset/invalid keeps the original 6 Mbit/s offer. Applies to USB and Wi-Fi; phone may choose a lower rate |
| `MIRROR_AUDIO=0` | Start local playback muted; <kbd>F8</kbd> toggles it. Audio decoding and the recording feed continue |
| `MIRROR_AUDIO_BUFFER_MS=<integer>` | Initial jitter buffer, clamped to 40–250 ms; default 120 ms; grows on source underruns, shrinks back toward the initial value after stable playback, resets on a new stream |
| `MIRROR_SHOT_EDITOR=0` | Skip the screenshot editor; clipboard copy and PNG saving still run |
| `MIRROR_USB_EXTRAS=all\|none\|<list>` | USB diagnostics: default `all`; list entries are `orientation,clipboard,panel,battery,apps,audio_route,wifi_pair`. Invalid values warn and use `none`; Wi-Fi is unaffected |
| `MIRROR_AUDIO_ROUTE=both\|speaker-uid\|named-mac\|mac-speaker\|features:<u64>` | Experimental endpoint hints, default `both`; feature mask accepts decimal or `0x` hex. Needs a new session; does not guarantee silencing the phone speaker |
| `MIRROR_DEBUG_DEVICE_API=1` | Extra device API diagnostics |

`MIRROR_DXGI_TRACE`, `MIRROR_SQUARE` and `MIRROR_DISPLAY_SYSMEM` are Windows-only
and do not control Linux rendering. `MIRROR_BENCH_*`, `MIRROR_TEST_*`, preview
and smoke variables are test controls, not application options; relevant ones
are listed in the validation section. `LUMIPANE_PREFIX`, `LUMIPANE_OFFLINE`,
`LUMIPANE_BINARY`, `CARGO_TARGET_DIR`, `LIBCLANG_PATH` and `FFMPEG_DIR` belong to
the build/install workflow above.

## USB, Wi-Fi and local files

Install usbmuxd and let the service or udev start it. Connect the iPhone by USB,
unlock it and tap Trust. iOS 27 or later and Developer Mode are required for
mirroring. Initial USB setup attempts Wi-Fi pairing; subsequent Wi-Fi
connections can work without the cable or usbmuxd. Once paired, automatic
selection tries Wi-Fi first (discovery 4 s, tunnel at most 15 s) and falls back
to USB; a cable attached during a Wi-Fi session does not take over, use the
panel's USB button. Keep the phone unlocked and
on the same LAN. Linux discovery uses its own mDNS stack: allow UDP 5353 on the
active LAN/firewall zone and check Avahi's `disallow-other-stacks=no` if another
mDNS stack is blocked. Discovery filters common VPN/container interfaces and
retains IPv6 link-local interface scopes.

```sh
USBMUXD_SOCKET_ADDRESS=UNIX:/path/to/usbmuxd ./derle.sh --calistir --console
USBMUXD_SOCKET_ADDRESS=127.0.0.1:27015 ./derle.sh --calistir --console
```

Application data uses an **absolute** `$XDG_DATA_HOME/Lumipane`, otherwise
`~/.local/share/Lumipane`. With no HOME, the fallback is
`<temporary-directory>/.local/share/Lumipane`. A legacy sibling `iphone-mirror`
is migrated when `Lumipane` does not yet exist. Paths within this directory:

| Path | Contents |
|---|---|
| `logs/Lumipane.log` | Release log, recreated at startup; `--console` logs to the terminal instead |
| `pairing/` | Lumipane's USB pairing fallback records; separate from Wi-Fi RemotePairing |
| `wifi/` | Wi-Fi RemotePairing identities (`*.rppairing`) and cached device info (`*.info`) |
| `usb-validated/` | Previously validated original usbmuxd identities for missing-record recovery |
| `ddi-cryptex/` | Cached Developer Disk Image files |
| `favorites.json`, `onboarded` | App favourites and first-run marker |
| `clipboard/` | Received clipboard files |
| `instance.lock`, `instance.sock` | Single-instance ownership and activation IPC |

A second launch forwards activation to the running instance instead of opening
another mirror; actual focus activation depends on the window manager.
Screenshots go to the XDG Pictures directory's `Lumipane/` subdirectory, falling
back to `~/Pictures/Lumipane`; recordings similarly use XDG Videos or
`~/Videos/Lumipane`. These media directories are independent of `XDG_DATA_HOME`.

### USB after Wi-Fi

If switching back to USB fails, unlock the phone, reconnect the cable and tap
Trust if prompted. Explicit USB selection waits up to about 20 seconds for
inventory detection; the full setup can take longer. A failed switch can return
to Wi-Fi and shows a USB recovery hint.

Linux serializes lockdown control sessions and attempts StopSession followed
by asynchronous TLS shutdown, bounded to one second each. The Wi-Fi panel does
not open USB lockdown sessions just to read battery data; USB battery readings
remain available.

After a successful USB TLS session and device-detail queries, Lumipane caches
the original ReadPairRecord bytes, including unknown plist fields, in
`usb-validated/<normalized-UDID>.plist`. The envelope retains the original UDID
spelling and record bytes. It contains private keys: the cache directory must
be owned by the current user with mode 0700 and files use 0600. Loading refuses
cache-file symlinks; the cache directory must be a real directory rather than a
symlink. An unsafe or unwritable cache is skipped without blocking a working
USB session.

For a chosen USB UDID, Lumipane checks the record before enumeration, since
usbmuxd preflight can withhold the device entry. Recovery is also attempted after
failed USB device details. Only confirmed absence, a safe previously validated
cache for the same device and a matching daemon BUID permit restoration. It
checks absence again, sends the unchanged bytes via usbmuxd SavePairRecord, and
retries once. Present, malformed or inaccessible records are not overwritten.
There is no new Pair request or direct `/var/lib/lockdown` write. usbmuxd has no
atomic compare-and-save operation; avoid concurrent pairing tools during a
switch. Restoring a known identity does not prove the phone still trusts it.

If recovery is unavailable or rejected, fully quit Lumipane, unlock the phone
and reconnect USB. Check detection before repairing trust (commands are in the
validation section). As a final trust recovery step, run
`idevicepair -u <UDID> pair`, tap Trust, then validate before reopening Lumipane.
Do not start by deleting system lockdown or Lumipane Wi-Fi pairing records.

#### USB attach latency (F6)

Previously Lumipane used only `ListDevices`: automatic Wi-Fi-to-USB selection
slept two seconds before each check, explicit USB selection retried every second,
and session failure added another one-second delay. Linux now shares one
process-lifetime `usbmuxd Listen` connection on a dedicated thread. idevice
0.1.68 already implements its plist handshake and Attached/Detached stream; no
dependency or manifest change is needed. Inventory remains authoritative for
target matching, USB-only filtering and multiple-phone ambiguity.

An event wakes automatic selection and explicit setup immediately and interrupts
the session retry delay once. Healthy connection selection waits for events
instead of polling. Daemon loss, rejected Listen and inventory transport errors
retain polling fallback. The phone picker still reconciles cached Wi-Fi metadata
every two seconds, and events wake it early. Wi-Fi sessions, explicit or
automatic, stay on Wi-Fi when a cable is attached. U2's original credential recovery and
the 120-second explicit USB setup limit are preserved.

Production wait inventory below uses paths relative to `crates/device/src/`.
Timeouts are upper bounds, not unconditional sleeps; nested budgets do not add
up to a predicted connection time. Test-only delays are excluded.

| File:line | Duration | Purpose / F6 behavior |
|---|---|---|
| `session.rs:442`, `usb_linux/hotplug.rs:14` | 1 s retry | Failed-session backoff; a new matching Attached event interrupts it, including one received during session teardown. |
| `phones.rs:15`, `phones.rs:49` | 2 s reconciliation | Picker inventory plus on-disk Wi-Fi metadata; Attached/Detached wake it immediately. |
| `phones.rs:93` | 2 s timeout | Unknown phone's lockdown connect; subsequent name/version reads do not have their own timeout. This picker lookup does not gate the separate session watcher. |
| `linux/conn.rs:99` | 20 s total | Explicit USB enumeration/Trust window; preserved, also enforced by F6's outer deadline. |
| `linux/conn.rs:100` | 1 s poll | U2 enumeration retry; suspended while Listen is healthy, retained for daemon/Listen failure. |
| `linux/conn.rs:101`, `conn.rs:115`, `usb_linux/hotplug.rs:11` | 3 s timeout per inventory | Bound a stalled ListDevices exchange. Automatic event inventory is bounded too. |
| `conn.rs:124` | 200 ms, at most twice | Original three-attempt setup; Windows only, because Linux retry takes its cfg-selected path. |
| `usb_linux/hotplug.rs:11` | 3 s connect + 3 s handshake maximum | Bound establishing the separate Listen connection; not on the media socket. |
| `usb_linux/hotplug.rs:12` | 250 ms → 500 ms → 1 s → 2 s → 4 s | Retry a missing/restarting daemon's Listen connection; cap 4 s, reset to 250 ms by attach/detach events. |
| `usb_linux/hotplug.rs:15` | 2 s fallback | Automatic inventory after Listen/transport failure, or ambiguous automatic selection; events interrupt the wait. |
| `usb_linux/hotplug.rs:16` | 20 s total | Bound event-driven explicit inventory, including fallback; does not reset on new events. |
| `usb_linux.rs:384` | 3 s timeout | `before_inventory`: check/restore a missing validated record for a chosen USB device, before inventory. No fixed sleep. |
| `usb_linux.rs:411` | 3 s timeout | `with_recovery`: restore only after a failed device-details attempt; at most one restore and one repeat attempt, sharing the pre-inventory restore budget. |
| `usb_linux.rs:29`, `usb_linux.rs:87`, `usb_linux.rs:95` | 1 s each | StopSession then TLS close_notify, only while the operations remain pending; drain serializes later lockdown sessions behind this cleanup. |
| `linux/session.rs:69`, `session.rs:487` | 120 s total | Explicit USB setup, including trust, tunnel and media; intentionally retained. |
| `linux/session.rs:71` | 45 s / 64 s total | Explicit Wi-Fi setup; automatic selection adds the bounded Wi-Fi-first attempt (4 s + 15 s) so the USB fallback keeps 45 s. |
| `linux/session.rs:155` | 8 s per attempt | USB device details; recovery can repeat this once, rather than sleeping. |
| `linux/pairing.rs:8` | 1 s timeout | Daemon BUID diagnostic before the details lockdown session. |
| `session.rs:735` | 8 s timeout | First-time Wi-Fi pairing over USB only when no Wi-Fi record exists. |
| `conn.rs:283` | 8 s timeout | Lockdown + CoreDeviceProxy, with clean session teardown. |
| `conn.rs:301`, `conn.rs:307` | 5 s each | RSD TCP and RSD handshake. |
| `media.rs:70`, `media.rs:71` | 5 s each | Displayservice TCP and RemoteXPC. |
| `media.rs:74`, `media.rs:75` | 2 s each | Audio and video UDP binding. |
| `media.rs:81`, `media.rs:113` | 8 s each | Audio and video startmediastream replies; USB may retry media once on a fresh tunnel after timeout/transport failure. |
| `session.rs:666`, `session.rs:152` | `Options::hid_settle`, app supplies 500 ms | iOS input-surface readiness delay. Retained: an attachment event does not prove HID readiness. |
| `session.rs:517` | 10 s timeout | HID setup, including the settle delay. |
| `session.rs:645` | 1 s timeout | Stop old media streams before closing the old tunnel; can contribute to Wi-Fi-to-USB teardown time. |
| `session.rs:856` | 5 s timeout | Video receive liveness, separate from the concurrent USB event watcher. |
| `linux/services.rs:9` | 3 s timeout | Auxiliary USB lockdown service setup. |
| `session.rs` `WIFI_DISCOVERY` | 4 s discovery | Wi-Fi discovery; in automatic selection it runs before USB once paired. |
| `session.rs` `WIFI_FIRST_TUNNEL` | 15 s timeout | Automatic Wi-Fi-first tunnel; on timeout USB is tried. Explicit Wi-Fi is bounded only by the 45 s total. |
| `wifi/linux.rs:242` | ≤100 ms receive slice | mDNS monitor/error checks; a received answer wakes it immediately. |
| `wifi/linux.rs:274` | ≤250 ms after first answer | Collect addresses on other links/families without extending the original discovery deadline. |
| `wifi/linux.rs:336` | 0 / 200 / 400 … ≤1000 ms | Stagger candidate Wi-Fi connects; avoids one blackholed route blocking other families. Kept because it does not gate USB detection. |
| `wifi/linux.rs:19`, `wifi/linux.rs:312`, `wifi/linux.rs:343` | 5 s timeout | Per-candidate and overall Wi-Fi TCP race, overlapping rather than additive. |
| `wifi/linux.rs:296` | 30 s idle + 3 probes × 5 s | Kernel keepalive for idle Wi-Fi; USB detection does not wait for it. |
| `linux/session.rs:24` | ≤2 ms polling, caller's total deadline | Thread join during application shutdown only; does not gate cable selection. |
| `setup.rs:44` | Caller-supplied timeout | Every setup step logs its start, completion/failure and `elapsed_ms`; no built-in sleep. |

The fake daemon test sends actual usbmuxd plist packets through two connections:
Listen/Attached and ListDevices/Connect to lockdown port 62078. With attachment
10 ms after the old timer starts, two sandbox duplex runs measured
**1990.692 / 1988.518 ms before** and **0.442 / 0.336 ms after** (2026-10-29).
The old branch reproduces the former
two-second polling loop; the new branch uses the production event wait. This
measures notification-to-connect-request scheduling, not physical insertion,
TLS, media startup, decoding or display latency. The 500 ms after-test threshold
allows scheduler variation; the measured sub-millisecond value is not an SLA.

UNIX socket bind is denied with EPERM in the sandbox. The identical two-connection
test over UNIX sockets is therefore opt-in; it needs no phone or system daemon:

```sh
export PATH="$HOME/.cargo/bin:$PATH" LIBCLANG_PATH=/usr/lib FFMPEG_DIR=/usr
export CARGO_TARGET_DIR=target/isci-f6
cargo test --offline -p device usb_linux::hotplug -- --nocapture
cargo test --offline -p device fake_mux_unix_attached_to_connect_latency -- --ignored --nocapture
```

F6 validation: `cargo clippy --offline -p device --all-targets -- -D warnings`
passed. Plain `cargo test --offline -p device` encountered the existing
`services::tests::wifi_lanes_open_separate_remote_pairing_connections` TCP bind
EPERM at `services.rs:318`; that file was left unchanged. With only that test
filtered out, the final suite passed **124 tests**, with **6 ignored**:

- `usb_linux::hotplug::tests::fake_mux_unix_attached_to_connect_latency`
- `usb_linux::tests::usb_wifi_usb_roundtrip_preserves_pair_record`
- `usb_linux::tests::restore_missing_record_from_validated_cache_without_pairing`
- `wifi::linux::tests::linux_tcp_socket_options`
- `wifi::linux::tests::mdns_scan_and_interface_inventory`
- `wifi::linux::tests::mdns_shared_port_and_multicast_loopback`

```sh
cargo test --offline -p device -- --skip services::tests::wifi_lanes_open_separate_remote_pairing_connections
```

For a real measurement, build the app from this checkout and run in the normal
desktop session. Keep existing pairing records and use an unlocked phone:

```sh
# Terminal 1: daemon timestamps, in UTC.
journalctl -u usbmuxd --since '2 minutes ago' -f -o short-iso-precise --utc | tee /tmp/lumipane-f6-usbmuxd.log
# Terminal 2: replace the executable path if using a different target directory.
RUST_LOG=info,device::usb_linux=debug target/release/Lumipane --console 2>&1 | tee /tmp/lumipane-f6-app.log
```

1. Connect USB once, verify mirroring, then switch to Wi-Fi and detach the cable.
   Select automatic transport before the timed reattachment: explicit Wi-Fi is
   intentionally pinned. Wait 35 seconds and reattach without changing transport.
2. Record daemon attach/detection time, `USB Attached received`,
   `USB attachment selected; connection attempt ready`,
   `USB attachment -> media ready` and
   `USB attachment -> first video RTP marker`. The latter two contain monotonic
   `elapsed_ms` from receipt of Attached. Use the connection-step logs to split
   remaining time into teardown, inventory, device details, tunnel and media.
   The first marker is a receive milestone, not proof of decoded/visible pixels.
   Use a camera covering cable insertion and the screen for visible-frame timing.
3. Repeat at least five times and report each run plus median and maximum.
   Repeat with explicit USB selection during Wi-Fi and cable removal/reattachment,
   and confirm video, touch, keyboard and battery readings. For explicit USB with
   an already-attached cable there may be no new Attached event: compare the
   `connection setup requested` timestamp and setup-step durations instead.
4. Include daemon-to-app delay separately: udev startup, usbmuxd preflight and
   Trust can happen before Attached and are not included in the app's elapsed_ms.
   Listen also replays existing devices on subscription/reconnect; treat those
   timestamps as notification receipt, not physical cable insertion.

`rg 'USB Attached|USB attachment|connection setup|connection step' /tmp/lumipane-f6-app.log`
extracts the relevant app milestones. If the daemon does not log individual
attachments at its current verbosity, journal timestamps cannot establish the
physical insertion instant; keep the camera observation separately.

## Windowing, decoding and audio

The event loop forces winit's X11 backend in both X11 and Wayland sessions.
Auxiliary windows need explicit positioning. The main window requests an ARGB
visual; automatic surface alpha preference is PreMultiplied, PostMultiplied,
Inherit, then Opaque, using advertised modes.

On an opaque surface, the phone's solid core uses X Shape and a cached,
click-through ARGB window supplies antialiased edges and the soft shadow. This
requires an X11 compositor; it does not copy video or repaint the rim each video
frame. The cache updates when phone geometry changes. If ARGB edges fail or
`MIRROR_LINUX_EDGES=shape` is set, the fallback is a hard X Shape silhouette with
clipped shadow. If X Shape fails, the fallback is an opaque rectangle. Startup
logs report the backend, adapter, visual, alpha and present modes.

By default, FFmpeg tries CUDA then VAAPI hardware devices supported by its HEVC
decoder, then software. Once a hardware device is chosen, decoder-open or runtime
decode failure falls back to software. There is no CUDA/VAAPI selection override.
Hardware frames are downloaded with `av_hwframe_transfer_data`, retained as
NV12 planes and uploaded to wgpu. Software YUV420P is converted to NV12 with a
pooled UV buffer. Unchanged frames are not uploaded again on redraw. This default
path still includes GPU download and upload.

`MIRROR_DECODE=vulkan` opts into FFmpeg Vulkan Video on wgpu's logical Vulkan
device. FFmpeg uses graphics queue 0 and wgpu queue 1. Retained NV12 images are
imported and sampled without downloading/uploading video planes; screenshot and
recording readback remains explicit. The path requires Vulkan 1.3, HEVC Video
extensions, two graphics queues in family 0, timeline semaphores,
synchronization2 and sampler YCbCr conversion. Initialization, decode or import
errors disable interop and fall back to CUDA/VAAPI/software plus CPU upload;
runtime fallback requests a keyframe. Device-loss handling attempts to recreate
the renderer with a regular wgpu device. Keep interop opt-in until the strict GPU
comparison, benchmarks and live-phone recovery checks below pass on the target.

Both paths request low-delay decoding with one thread and no frame threading.
Video range, colour matrix and chroma siting are retained. Decoded output is
limited to 8-bit 4:2:0 video; unsupported formats report an error.

Phone audio is AAC-ELD, 48 kHz stereo, decoded by FFmpeg and played through
CPAL/ALSA. The audio worker blocks until the first packet before opening the AAC
decoder and output device; it retains that packet for the initial jitter-buffer
fill. Starting muted does not bypass this initialization. Output failures trigger
reopening after a one-second recovery interval; recording receives packets
independently of local playback. Validate audible output and device recovery on
the actual desktop.

## Performance / benchmarks

A local idle desktop measurement reported about **0.5% of one CPU core** and
**242 MB RSS**. About **164 MB** was NVIDIA driver file mappings, with about
**70 MB private dirty** memory. These are observations from the tested NVIDIA
setup, not a memory budget or a guarantee for other drivers and workloads.

Optionally exclude lavapipe through the Vulkan loader before starting Lumipane:

```sh
VK_LOADER_DRIVERS_DISABLE='*lvp*' ./derle.sh --calistir --console
```

This is an external loader setting, not a Lumipane option. The measured
lavapipe + libLLVM file mappings were about 28 MB; excluding them can avoid that
mapping overhead. Use it only with another working Vulkan driver: it also
removes the software Vulkan fallback.

Linux overlay/log scanout and tap-to-screen timings are labelled **ESTIMATE**.
An independent X11 Present connection observes a following MSC/UST after Present
returns and maps it to the app clock. If UST is unusable it timestamps a later
MSC notification's receipt; if notification/MSC is unavailable after 100 ms it
falls back to one monitor refresh after Present (60 Hz if unknown). These do not
identify the Vulkan frame or establish that pixels were visible. GPU backlog,
VRR, XWayland composition and notification scheduling can shift visibility.
The CSV contains Present-return timestamps, not these scanout estimates. See
[LATENCY.md](../LATENCY.md) for camera-based glass-to-glass measurement.

Local release measurements on RTX 5070 Ti, 2026-10-29, used a 1290 × 2796,
60 fps libx265 stream, 30 warmup frames and 150 measured decode frames:

| Path / stage | p50 (µs/frame) | p95 (µs/frame) | p99 (µs/frame) |
|---|---:|---:|---:|
| CUDA, retained planes: send+receive | 818 | — | — |
| CUDA, retained planes: download/retain | 347 | — | — |
| CUDA, retained planes: plane preparation | 0.16 | — | — |
| CUDA, retained planes: decode → CPU picture total | 1184 | 1321 | 1456 |
| CUDA, legacy copies: plane copy | 230 | — | — |
| CUDA, legacy copies: decode → CPU picture total | 1667 | 1842 | — |
| wgpu NV12 upload, Vulkan/NVIDIA: enqueue | 269 | — | — |
| wgpu NV12 upload, Vulkan/NVIDIA: write+submit+GPU complete | 347 | 401 | — |

The first frame took **39.6 ms** during decoder/device startup and is excluded
from steady-state results. These are local stage timings, not phone-to-display
latency. `send+receive` is CPU API wall time, not pure GPU decode time;
`download/retain` can wait for deferred GPU work. Total includes these stages and
other decode-call overhead, while keeping the previous picture alive as the app
does. `legacy` reproduces the former copies inside the test, not an old binary.

Upload runs separately with synthetic 1290 × 2796 NV12, a 1344-byte stride, 30
warmup and 180 measured frames. Enqueue covers both `write_texture` calls.
Write+submit+GPU complete waits serially per frame as a diagnostic upper bound;
the app does not wait on the CPU this way. Neither measures scanout, and the
decode and upload percentiles cannot be added as an end-to-end measurement.

These separate decode/upload stages do not establish an end-to-end benefit
for Vulkan interop. Repeat alternating A/B runs at least three times on an idle
machine and compare p50/p95/p99, validation errors and live-phone behaviour.

## Validation on a real desktop and phone

Run the commands below from the repository root in the normal desktop session.
Set the native build environment first (adjust SDK paths for the distribution):

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export LIBCLANG_PATH=/usr/lib
export FFMPEG_DIR="$(pkg-config --variable=prefix libavcodec)"
```

The examples use the default `target` directory; a consistent `CARGO_TARGET_DIR`
may be used throughout. Replace `DISPLAY=:0` with the desktop's actual display
if different. A headless/sandbox pass cannot establish window placement,
compositing, GPU interop, phone input or audio/video behaviour.

### Build and desktop smoke tests

```sh
bash -n derle.sh
# Optional packaging checks, when the tools are installed:
shellcheck derle.sh
desktop-file-validate packaging/linux/Lumipane.desktop
(cd packaging/linux && makepkg --printsrcinfo)
namcap packaging/linux/PKGBUILD

cargo clippy --offline --workspace --all-targets -- -D warnings
cargo test --offline --workspace
# Builds both the app and the unit-test harness needed for CPU preview images:
cargo test --offline --release -p app --no-run
DISPLAY=:0 cargo test --offline --release -p app --test linux_smoke -- --ignored --nocapture --test-threads=1
DISPLAY=:0 target/release/Lumipane --doctor
```

The smoke suite launches the real binary with isolated XDG directories and no
phone. It checks window identity/geometry, welcome pixels, panel toggling,
WM close, SIGTERM, second-instance behaviour and idle CPU/RSS. Its current idle
limits (under 5% of one core, under 512 MiB peak RSS and under 32 MiB growth over
15 seconds) are test thresholds, not the measurements above.

### X11, input, clipboard and capture

Close clipboard managers if they interfere. These tests open windows, can take
over CLIPBOARD or change focus. Run on an otherwise idle desktop with an X11
window manager/compositor. Each command uses a separate process and serial tests:

```sh
DISPLAY=:0 cargo test --offline --release -p app x11_ -- --ignored --nocapture --test-threads=1
DISPLAY=:0 cargo test --offline --release -p app real_x_ -- --ignored --nocapture --test-threads=1
DISPLAY=:0 cargo test --offline --release -p app managed_argb_window_draws_receives_input_and_shuts_down -- --ignored --nocapture --test-threads=1
DISPLAY=:0 cargo test --offline --release -p app shutdown_joins_a_real_editor -- --ignored --nocapture --test-threads=1
cargo test --offline --release -p app portal_private_bus_handles_early_response_cancel_failure_and_shutdown -- --ignored --nocapture --test-threads=1
```

The `x11_` filter includes clipboard direct/INCR transfers, bar/panel focus,
XDND, cached edges, activation and Present timing. The Turkish-layout check
prints SKIP without its layout variable; explicitly repeat it with Turkish Q
(or F) in the first desktop layout slot:

```sh
DISPLAY=:0 MIRROR_TEST_X11_LAYOUT=q cargo test --offline --release -p app x11_turkish_layout_matches_core_mapping -- --ignored --nocapture --test-threads=1
```

For KWin launcher-token activation, run
`kwin_second_instance_forwards_startup_id_and_activates` with a fresh
launcher-provided `DESKTOP_STARTUP_ID` or `XDG_ACTIVATION_TOKEN`; a terminal launch
without a token does not exercise that case. X11 Present tests can skip vblank
assertions on an inactive display; that does not validate active scanout.

### GPU rendering, Vulkan interop and benchmarks

These commands require a working GPU/driver. The shared-device tests require
Vulkan Video HEVC support, not merely a Vulkan software adapter. Keep separate
Cargo invocations for tests that create X11 event loops:

```sh
cargo test --offline --release -p app vulkan_composites_nv12_and_premultiplied_ui -- --ignored --nocapture
cargo test --offline --release -p app gl_composites_nv12_and_premultiplied_ui -- --ignored --nocapture
cargo test --offline --release -p video vulkan_decode_staging_matches_cpu_nv12 -- --ignored --nocapture
cargo test --offline --release -p video vulkan_external_device_keeps_owner_until_last_frame -- --ignored --nocapture
MIRROR_DECODE=sw cargo test --offline --release -p app vulkan_decode_import_render_matches_cpu -- --ignored --nocapture
```

The last command keeps the reference decoder in software while the strict
Vulkan decoder must return GPU frames. It checks imported shader output against
the CPU reference and exercises runtime fallback. A software Vulkan offscreen
pass alone does not validate real surface transparency or HEVC hardware decode.

Generate a no-B-frame Annex B sample with AUD delimiters using an FFmpeg build
with `libx265`; keep the generated file outside the checkout:

```sh
ffmpeg -hide_banner -loglevel error \
  -f lavfi -i testsrc2=size=1290x2796:rate=60 -frames:v 180 \
  -c:v libx265 -preset ultrafast -tune zerolatency -pix_fmt yuv420p \
  -x265-params 'bframes=0:keyint=30:min-keyint=30:scenecut=0:slices=1:repeat-headers=1:aud=1:pools=2:frame-threads=1:log-level=error' \
  -y /tmp/lumipane-decode.hevc

MIRROR_BENCH_HEVC=/tmp/lumipane-decode.hevc MIRROR_BENCH_EXPECT=cuda \
  cargo test --offline --release -p video benchmark_hevc_pipeline -- --ignored --nocapture
MIRROR_BENCH_HEVC=/tmp/lumipane-decode.hevc MIRROR_BENCH_EXPECT=cuda MIRROR_BENCH_COPY=legacy \
  cargo test --offline --release -p video benchmark_hevc_pipeline -- --ignored --nocapture
MIRROR_BENCH_ADAPTER=NVIDIA \
  cargo test --offline --release -p app benchmark_nv12_upload -- --ignored --nocapture
DISPLAY=:0 MIRROR_BENCH_ADAPTER=NVIDIA MIRROR_BENCH_HEVC=/tmp/lumipane-decode.hevc \
  cargo test --offline --release -p app benchmark_vulkan_decode_to_present -- --ignored --nocapture
```

`benchmark_hevc_pipeline` prints SKIP without `MIRROR_BENCH_HEVC`; supplied-file
read/parse/decode errors fail. It expects 8-bit 4:2:0 Annex B, no B-frames and
one immediate output per access unit, not MP4. `MIRROR_BENCH_WARMUP` defaults to
30. `MIRROR_BENCH_EXPECT=cuda|vaapi|sw` asserts every output's actual path; it
does not select CUDA or VAAPI. `MIRROR_BENCH_EXPECT=vulkan` instead selects a
standalone strict Vulkan decoder for this benchmark. For software A/B, use
`MIRROR_DECODE=sw MIRROR_BENCH_EXPECT=sw` on both commands.
`MIRROR_BENCH_COPY=legacy` reproduces the former plane copies in the current test.
`MIRROR_BENCH_ADAPTER` asserts a case-insensitive adapter-name substring rather
than selecting a GPU; change or omit `NVIDIA` on other systems.

The Vulkan decode-to-present benchmark alternates Vulkan and CPU paths with
30 warmup and 180 measured frames each. It reports Present return and serialized
GPU completion, neither scanout nor glass-to-glass latency.

### Wi-Fi, USB and audio

The first three tests need real Linux sockets/interfaces and mDNS multicast
permissions, but no phone. Run the multicast-sharing check with avahi-daemon
active; these are explicit opt-in checks because sandboxes can deny sockets:

```sh
cargo test --offline --release -p device linux_tcp_socket_options -- --ignored --nocapture
cargo test --offline --release -p device mdns_scan_and_interface_inventory -- --ignored --nocapture
cargo test --offline --release -p device mdns_shared_port_and_multicast_loopback -- --ignored --nocapture
cargo test --offline --release -p video cpal_default_output_smoke -- --ignored --nocapture
```

The audio test plays a short quiet tone through the default ALSA/PipeWire output.
For USB checks, replace `<UDID>` with the trusted phone's identifier:

```sh
idevice_id -l
idevicepair -u <UDID> validate
journalctl -u usbmuxd --since '10 minutes ago'
export MIRROR_TEST_UDID='<UDID>'
cargo test --offline --release -p device usb_linux::tests::usb_wifi_usb_roundtrip_preserves_pair_record -- --ignored --nocapture
```

The roundtrip test needs an attached, trusted iPhone with existing Lumipane
Wi-Fi pairing. Run the recovery-only probe **only when the daemon record is
already missing and a validated cache exists**; it does not delete records:

```sh
cargo test --offline --release -p device usb_linux::tests::restore_missing_record_from_validated_cache_without_pairing -- --ignored --nocapture
```

For the full UI/media path, keep the phone unlocked and use two terminals:

```sh
journalctl -u usbmuxd --since '2 minutes ago' -f -o short-iso-precise --utc
# In the other terminal:
RUST_LOG=info,device::usb_linux=debug target/release/Lumipane --console
```

1. Connect by USB, switch to Wi-Fi, wait 35 seconds, then return to USB. Repeat
   three times and repeat with cable removal/reattachment during Wi-Fi. Verify
   video, touch, keyboard and USB battery data; validate trust after closing
   Lumipane. If recovery occurs, look for `USB validated record restored ...
   retrying once` and correlate UTC app/daemon timestamps.
2. Check live Wi-Fi discovery/reconnection, IPv4 and scoped IPv6 where available,
   clipboard text/images/files, XDND, rotation, touch coordinates, fractional
   scaling, panel controls and window placement. Brightness dim/restore is
   approximate HID input, not a measured or restored exact brightness value.
3. With default decoding and then `MIRROR_DECODE=vulkan`, test rotation, resize,
   UI-only redraw, screenshots/editor Save as, MP4 playback, disconnect/reconnect
   and fallback/device-loss recovery. Check logs for actual decode/alpha paths
   and synchronization/validation errors. Use the same window size and transport
   for A/B timings, with the overlay off and `--timings-csv` enabled.
4. Confirm audible first-packet startup, mute/unmute, recording audio, A/V sync,
   and unplug/reselect the default output to check recovery.
5. Close via the window manager and test SIGTERM, SIGINT and SIGHUP during idle
   and active mirroring. Confirm process exit, phone release and a successful
   relaunch. The smoke suite covers idle SIGTERM only.

## Shutdown and current limits

SIGTERM, SIGINT and SIGHUP request the normal Linux shutdown path after signal
handlers have been installed. Presentation/decode workers and auxiliary windows
are cleaned up before their native owners are released, with bounded worker
waits to avoid hanging forever on a stalled driver. A second handled signal
forces immediate exit: SIGINT → 130, SIGTERM → 143, SIGHUP → 129 (the code follows
the **second** signal). This emergency exit bypasses remaining cleanup.

- The hover bar, information panel, clipboard bridge, XDND, screenshot editor,
  recording UI/MP4 writer and CPAL/ALSA output are implemented; live-device
  verification still depends on the target desktop and phone.
- The tray is a stub, and the iPad second-display flow is disabled on Linux.
- Native Wayland and full IME text input in auxiliary windows are unavailable.
  Their core X11 translator supports common layouts and built-in dead-key/Compose
  sequences, but not arbitrary XKB types, eight-level layouts or custom Compose
  rules. Phone typing uses physical HID keys and the phone's keyboard layout.
- Opaque-surface soft edges require the extra ARGB rim and a compositor; shape-only
  fallback clips the shadow. Optional OpenGL/EGL does not enable Vulkan Video.
- Vulkan interop remains opt-in; default hardware decoding still downloads to
  CPU memory. Linux scanout values remain estimates rather than DXGI-style
  frame-specific feedback.
