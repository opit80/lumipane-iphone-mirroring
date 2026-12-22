# Building from source

Lumipane is written in Rust. This page is for Windows 10 or 11, x64; the
experimental Linux port has [its own page](Linux.md).

```powershell
git clone https://github.com/opit80/lumipane-iphone-mirroring
cd lumipane-iphone-mirroring
```

## Tools

| Tool | Install | Why |
|---|---|---|
| Rust stable (MSVC) | `winget install Rustlang.Rustup` | The compiler |
| Visual Studio 2022 Build Tools, C++ workload | `winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"` | Linker, and the headers bindgen reads |
| LLVM | `winget install LLVM.LLVM` | libclang, for bindgen (the path is in `.cargo/config.toml`) |
| FFmpeg 9.0, **LGPL shared** dev build | `powershell -ExecutionPolicy Bypass -File packaging\get-ffmpeg.ps1`: downloads the exact BtbN build pinned in `packaging/ffmpeg.txt`, checks its SHA-256, and puts `bin/`, `include/`, `lib/` in `third_party/ffmpeg` | HEVC decoding, H.264 encoding. Never a GPL build. |

## Build and run

`build.cmd` loads the MSVC environment, closes a running
Lumipane and builds the release version; with `run` it opens it
afterwards:

```powershell
.\build.cmd run
```

The FFmpeg bindings are generated at build time and need that environment, so
to call cargo yourself, use a *Developer* prompt or `vcvars64.bat`:

```powershell
cmd /c "\"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat\" && cargo build --release"
target\release\Lumipane.exe --console
```

The build copies FFmpeg's DLLs next to the executable. Release builds keep
debug info (`[profile.release] debug = 1`) for profiling.

## Check before a pull request

The same as CI (see [Releases and CI](Releases-and-CI.md)):

```powershell
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Anything touching the device, video or input needs a run with a real iPhone
or iPad too: the unit tests cover parsing, layout and maths, not the phone.

> **Smart App Control** (Windows 11) sometimes blocks a freshly built test
> program ("An Application Control policy has blocked this file", and cargo
> reports *never executed*). Run the tests again; it's not a test failure.

## Options and diagnostics

| Option | Effect |
|---|---|
| `--console` | Log to a console window instead of the log file |
| `--overlay` | Start with the latency overlay (<kbd>F10</kbd> toggles it) |
| `--timings-csv FILE` | One line of stage timestamps per presented frame |
| `--vsync` | Present with vsync (slower; for comparison) |
| `--no-wifi` | USB only: no Wi-Fi pairing or fallback |
| `--no-auto-ddi` | Don't install the Developer Disk Image automatically |
| `--rctl pmd3\|idevice\|off` | RTCP rate-control report layout |
| `<command> [args] [--json]` | Drive the **running** Lumipane: see [Terminal and AI agents](Terminal-and-AI-Agents.md) |
| `--open-url URL`, `--screenshot FILE` | Same as `open URL` and `screenshot FILE` (hidden aliases; `--json` works with them) |

| Environment | Effect |
|---|---|
| `MIRROR_USB_EXTRAS=all\|none\|<list>` | USB diagnostics; default `all`. A comma-separated list enables only `orientation,clipboard,panel,battery,apps,audio_route,wifi_pair`. `wifi_pair` checks existing Wi-Fi keys over USB and renews them after a confirmed identity rejection (or pairs if missing); temporary failures preserve the record. `--no-wifi` disables pairing. Restart/reconnect to apply; Wi-Fi sessions are unaffected. |
| `RUST_LOG` | Log filter, e.g. `info,display=debug` |
| `MIRROR_TOUCH=uhs\|indigo` | Which input service carries touches |
| `MIRROR_NAGLE=1` | Leave Nagle's algorithm on (comparison) |
| `MIRROR_DXGI_TRACE=1` | Trace presentation timing |
| `MIRROR_SQUARE=1` | No rounded window corners |
| `MIRROR_SHOT_EDITOR=0` | Screenshots still copy to the Windows clipboard and save to Pictures › Lumipane; skip the editor |
| `MIRROR_THEME=light\|dark` | Use this theme instead of following Windows |
| `MIRROR_DISPLAY_SYSMEM=1` | iPad display: encode from system memory (comparison) |
| `MIRROR_BITRATE=6\|12\|20\|40` | Experimental screen-video offer cap in integer Mbit/s, clamped to 1–100; default 6 (unset/invalid keeps the original offer). Applies to USB and Wi-Fi; use `--no-wifi` for USB comparisons. Restart to apply; the phone may choose a lower rate. Check `media offer: bitrate cap` / `media answer:` logs, panel/F10 bitrate and F9 latency. |
| `MIRROR_UPDATE=0` | Don't look for a new version once a day (*Check for updates now* in the settings menu still works) |
| `MIRROR_AUDIO=0` | Start with the iPhone's sound muted (<kbd>F8</kbd> unmutes; recordings still get it) |
| `MIRROR_AUDIO_BUFFER_MS=40..250` | Starting audio buffer, default 120; it grows on dropouts (Wi-Fi drops out below ~120) |
| `MIRROR_BODY_COLOR=<name>\|#rrggbb` | Colour of the drawn iPhone body ("natural", "Midnight Green", ...), when the phone's own isn't picked up |

<kbd>F9</kbd> runs a latency probe: ten timed taps where the mouse points,
results in the overlay and the log.

## The logo and colours

The logo's source is `docs/assets/logo/*.svg`, one version for light backgrounds
and one for dark. `node packaging/make-icons.mjs` renders them in a browser into
everything built from them: the app icon, the installer's pictures, the pictures
in the app and the iPad's Home Screen icon.

The app's colours are in `crates/app/src/theme.rs`, the iPad page's at the top
of `crates/display/src/viewer.html`. `make-icons.mjs` also draws the README's
banner and GitHub's link preview; `docs/assets/architecture.svg` is drawn by hand.

## Probes

`spike/` holds the measurement and protocol probes Lumipane was built from
(`s0`…`s10`), each a small binary, e.g.:

```powershell
cargo run --release -p spike --bin s9_display -- serve     # the iPad display on its own
cargo run --release -p spike --bin s10_mp4 -- in.hevc out.mp4 90 1640 2360
```

[FEASIBILITY.md](https://github.com/opit80/lumipane-iphone-mirroring/blob/main/docs/FEASIBILITY.md)
records what each verified.
