<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo/logo-dark.svg">
    <img src="docs/assets/logo/logo-light.svg" alt="Lumipane" width="340">
  </picture>
</p>

<h1 align="center">iPhone mirroring and control for Windows</h1>

<p align="center">
  Lumipane shows your iPhone or iPad in a window on your Windows PC, with sound,<br>
  and lets you control it with your mouse and keyboard over USB or Wi-Fi.<br>
  Scripts and AI agents can drive it from a terminal.
</p>

<p align="center"><b>English</b> · <a href="README.tr.md">Türkçe</a></p>

<p align="center">
  <img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-A3274B?style=flat-square&labelColor=17151F">
  <img alt="iOS and iPadOS 27 or later" src="https://img.shields.io/badge/iOS%20%7C%20iPadOS-27%2B-A3274B?style=flat-square&labelColor=17151F">
  <img alt="Connects over USB or Wi-Fi" src="https://img.shields.io/badge/connection-USB%20%7C%20Wi--Fi-A3274B?style=flat-square&labelColor=17151F">
  <img alt="The sound plays on your PC" src="https://img.shields.io/badge/sound-on%20your%20PC-A3274B?style=flat-square&labelColor=17151F">
  <img alt="Terminal commands with JSON output" src="https://img.shields.io/badge/terminal-----json-A3274B?style=flat-square&labelColor=17151F">
  <img alt="No jailbreak needed" src="https://img.shields.io/badge/jailbreak-not%20needed-A3274B?style=flat-square&labelColor=17151F">
  <img alt="Built with Rust" src="https://img.shields.io/badge/built%20with-Rust-A3274B?style=flat-square&labelColor=17151F">
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-A3274B?style=flat-square&labelColor=17151F"></a>
</p>

<p align="center">
  <img src="docs/assets/demo.gif" alt="The Lumipane window on Windows: terminal commands work out 12 × 34 = 408 in the iPhone's Calculator, next to the AI agents guide" width="620">
</p>

<p align="center">
  <img src="docs/assets/state-live.png" alt="The iPhone's screen, live" width="23%">
  <img src="docs/assets/state-tap.png" alt="A key held down on the iPhone" width="23%">
  <img src="docs/assets/state-recording.png" alt="The bar while recording" width="23%">
  <img src="docs/assets/state-agents.png" alt="The guide says the iPhone is ready for AI agents" width="23%">
</p>
<p align="center"><sub>Real captures from an iPhone 17 Pro over Wi-Fi: <b>live</b> · <b>touch</b> · <b>recording</b> · <b>ready for agents</b></sub></p>

No Mac, no jailbreak, no account, and no app to install on the phone.

**[Get started](#get-started)** · [Terminal](#from-the-terminal) · [Privacy](#privacy) · [Guides](#guides)

## What it does

- **See and hear it.** The screen and sound play on your PC, in a window drawn
  like your iPhone's own model.
- **Control it.** Click to tap, drag to swipe, type on your keyboard.
  <kbd>Ctrl</kbd> works like ⌘.
- **Go wireless.** Connect by cable once, then unplug: it carries on over Wi-Fi.
- **Share things.** One clipboard, and files by drag and drop, both ways.
- **Capture it.** Screenshots with a small editor, and recordings with sound.
- **Extend your desk.** An iPad can become a second monitor for the PC.

## Get started

You need:

- a 64-bit PC with Windows 11, or Windows 10 (1809 or later)
- an iPhone or iPad with **iOS / iPadOS 27 or later** and a passcode
- [Apple Devices](https://apps.microsoft.com/detail/9np83lwlpz9k), free from the
  Microsoft Store, for the USB driver
- a cable for the first connection

**1. Install it.** Download **Lumipane-Setup** from the
[latest release](https://github.com/opit80/lumipane-iphone-mirroring/releases/latest)
and run it; no administrator rights needed. The **portable** zip there runs from any
folder. Lumipane isn't code-signed, so Windows may warn the first time: choose
*More info › Run anyway*.

**2. Connect.** Plug in the iPhone, unlock it and tap **Trust**. Then turn on
*Settings › Privacy & Security › Developer Mode*. Lumipane's welcome screen
ticks off each step as it happens.

Stuck? See [Getting started](docs/wiki/Getting-Started.md) and
[Troubleshooting](docs/wiki/Troubleshooting.md). To build it yourself, see
[Building from source](docs/wiki/Building-from-Source.md).

## From the terminal

While the window is open, `Lumipane.exe` also takes commands. They work in any
app on the phone:

```powershell
cd "$env:LOCALAPPDATA\Programs\Lumipane"   # or the portable folder
.\Lumipane.exe screenshot shot.png
.\Lumipane.exe tap 200 430
.\Lumipane.exe type "hello from the PC"
```

In Safari they can read a page and act on its elements, so you can test a site
on real iOS Safari from Windows:

```powershell
# the dev server must accept connections from the network, not only localhost
.\Lumipane.exe open http://localhost:3000
.\Lumipane.exe snapshot -i   # buttons, links and fields, as @e1, @e2...
.\Lumipane.exe click @e3
.\Lumipane.exe logs          # the page's console
```

Add `--json` for output that agents can parse. Safari commands need Web Inspector
switched on; the `setup` command shows how. The rest is in
[Terminal and AI agents](docs/wiki/Terminal-and-AI-Agents.md).

## Privacy

Your screen, input, files and clipboard go only between your PC and your iPhone.
There are no servers and no telemetry.

Lumipane goes online for two things. To set up Apple's developer services on a
phone, it downloads Apple's disk image from GitHub and asks Apple to approve it,
which sends the phone's chip identifiers. And once a day it asks GitHub whether
there is a new version; it never updates without asking you. See
[what is sent, and how to turn it off](docs/wiki/Privacy-and-Security.md).

## Good to know

- Lumipane isn't code-signed, so Windows' Smart App Control may
  [block it](docs/wiki/Troubleshooting.md#connecting).
- It mirrors one device at a time.
- As a second monitor, the iPad takes the PC's mouse and keyboard, not touch, and
  its picture isn't encrypted on your network.
- Tested on an iPhone 17 Pro with Windows 11. Mirrorly, which it grew out of, was
  tested on an iPhone 11 and an iPad (10th generation).
- The [Linux port](docs/wiki/Linux.md) is experimental and hasn't been rebuilt or
  tested since the latest changes.

## Guides

**Use it:**
[Mouse, keyboard and panel](docs/wiki/Using-Lumipane.md) ·
[Files and clipboard](docs/wiki/Files-and-Clipboard.md) ·
[Screenshots and recordings](docs/wiki/Screenshots-and-Recordings.md) ·
[iPad as a display](docs/wiki/iPad-as-a-Display.md) ·
[USB and Wi-Fi](docs/wiki/USB-and-Wi-Fi.md) ·
[FAQ](docs/wiki/FAQ.md)

**Work on it:**
[Building from source](docs/wiki/Building-from-Source.md) ·
[Architecture](docs/wiki/Architecture.md) ·
[Latency](docs/LATENCY.md) ·
[Feasibility](docs/FEASIBILITY.md) ·
[Releases and CI](docs/wiki/Releases-and-CI.md)

Something wrong? [Open an issue](../../issues).

## Credits and license

Lumipane grew out of [Mirrorly](https://github.com/AnasSAV/mirrorly) 2.0.2 by
AnasSAV: the connection, video and input core comes from there. It is developed
separately, so please report its problems here. It also builds on
[idevice](https://github.com/jkcoxson/idevice),
[pymobiledevice3](https://github.com/doronz88/pymobiledevice3),
[FFmpeg](https://ffmpeg.org) and
[Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver).

[MIT license](LICENSE). FFmpeg is used under the LGPL v3, and the Virtual Display
Driver under the MIT license.

<sub>Not affiliated with or endorsed by Apple Inc. iPhone, iPad, iOS, Safari, Mac
and Xcode are trademarks of Apple Inc.</sub>
