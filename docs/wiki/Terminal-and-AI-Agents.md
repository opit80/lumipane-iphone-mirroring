# Terminal and AI agents

With Lumipane's window open and an iPhone connected, `Lumipane.exe <command>`
drives that phone from a terminal, a script or an AI agent:

```powershell
Lumipane.exe screenshot shot.png
Lumipane.exe tap 200 430
Lumipane.exe type "hello from the PC"

Lumipane.exe open http://localhost:3000
Lumipane.exe snapshot -i
Lumipane.exe click @e3
```

A command prints its answer (one line; snapshots, logs and lists several) and
exits: 0 ok, 1 failed, 2 Lumipane is not running. It never opens a window or
touches the log. `help` lists the commands. Only programs running as the same
Windows user can send them, not other users or other computers.

`Lumipane.exe` is in `target\release` after a build: run the commands there
(PowerShell wants `.\Lumipane.exe`), or give its full path.

## The phone

Commands follow Callstack's agent-device CLI, so an agent's iOS habits work on
the real iPhone. Positions are **points**: screen pixels ÷ scale, origin at
the top-left of the screen as shown (rotation included); `screenshot` and
`devices` report the scale. Plain output is `ok ...` / `error: ...`; `--json`
prints `{"success":true,"data":{...}}` or
`{"success":false,"error":{"code":"...","message":"..."}}`. Windows only.

| Command | Effect |
|---|---|
| `open <url> [--new-tab]` | Safari comes to the front and loads it (http/https) in the tab in front (or a new tab) through the Web Inspector; answered once the new page is there (`opened <final url> (<title>)`). Without an inspectable page it goes through the clipboard and the address bar; then it is checked, or (no Web Inspector at all) only reported as `sent ...`: if iOS asks whether Safari may paste, tap Allow Paste. `localhost`, `127.0.0.1`, `::1`, `0.0.0.0` become this PC's network address; refused when nothing listens on the port, or only on localhost |
| `open <bundle id>` | Brings the app forward, e.g. `com.apple.mobilesafari` |
| `screenshot [path]`, `screenshot --out <path>` | Saves a PNG (default `%TEMP%\lumipane-screenshot-<time>.png`); answers path, pixels, scale and points |
| `press`/`tap`/`click <x> <y>` | Tap |
| `longpress <x> <y> [ms]` | Touch and hold (default 800 ms; also `--duration-ms`) |
| `swipe <x1> <y1> <x2> <y2> [--duration-ms <ms>]` | Swipe (default 300 ms) |
| `scroll <up\|down\|left\|right> [amount]` | A swipe through the middle, `amount` of the screen (default 0.5) |
| `type <text>` | Text into the focused field, pasted through the iPhone's clipboard (its keyboard layout can't garble it; the clipboard is overwritten) |
| `fill <x> <y> <text>` | Tap, then type |
| `home`, `app-switcher`, `key <name>` | Home; App Switcher; keys `enter`, `escape`, `backspace`, `tab`, `space`, `delete`, arrows, `cmd+a`..`cmd+z` |
| `devices`, `device status` | The connected phone: name, UDID, `usb`/`wifi`, size in points and pixels, scale, orientation |
| `clipboard write <text>` | Puts text on the iPhone's clipboard |
| `setup` | Shows the **AI agents** guide beside the mirror (below) and answers each step's state: `done`, `needed`, `unknown`, `optional`, `tip` (`--json`: `steps[]` with `id`, `state`, `note`, `path`) |
| `wait <ms>` | Waits (Lumipane not needed) |
| `help` | The command list (Lumipane not needed) |
| `back`, `keyboard dismiss`, `clipboard read`, `alert ...` | `error:` not available / not supported, exit 1 |

## Web pages in Safari

On the iPhone, turn on *Settings › Apps › Safari › Advanced › Web Inspector*;
`Lumipane.exe setup` shows the way. Lumipane reaches webinspectord through its own
session tunnel (`com.apple.webinspector.shim.remote` over RSD; over USB,
lockdown's `com.apple.webinspector` if that fails), so it works over Wi-Fi
too. It attaches on the first web command and stays attached: console
messages and requests keep collecting. Commands work on the Safari tab in
front (`--tab <id|part of address or title>` picks another; `tabs` lists
them). An element is `@e3` (a ref from the last `snapshot` or `find`; refs
end with the next snapshot or a navigation), `text=Sign in`,
`role=button Sign in`, `label=Email`, or a CSS selector. Rectangles are CSS
pixels from the viewport's top left (at 100% zoom 1 CSS px = 1 point; the
web view starts below Safari's top edge, so add its offset for screen points).

| Command | Effect |
|---|---|
| `tabs` | Safari's pages: id, title, address (`*` the one used last) |
| `snapshot [-i] [--full]` | The page as a tree: `@e1 [link] "Name" value=.. checked (x,y wxh)`. `-i` interactive elements only; `--full` the whole page, not only what is on screen. Password values are masked |
| `click`/`press`/`tap <element> [--real]` | Scrolls it into view and clicks it with JavaScript (pointer, mouse and click events). `--real` taps the phone's screen there instead (HID): the page's picture is found in a phone screenshot to place it; portrait, 100% zoom |
| `fill <element> <text>` | Focus, set the value (React-safe native setter), `input` and `change` events; selects pick an option by value or text |
| `get text\|attrs\|value <element>`, `get url\|title` | Text (an input's value), attributes and state, raw value; the page's address or title |
| `is visible\|hidden\|exists\|absent\|editable\|checked\|focused <element>`, `is text <element> <text>` | Exit 0 if it holds, 1 if not |
| `find [text\|label\|role\|selector] <query> [click \| fill <text>]` | Up to 10 matches, best first, with new refs; acts on the first |
| `wait text <text> [ms]`, `wait <element> [ms]`, `wait absent <element> [ms]` | Until the page shows the text, the element is visible, or it is gone (default 10000 ms; also `--timeout`) |
| `logs [--since <n>] [--clear]` | Console messages (errors and exceptions with source:line), numbered; `--since` only newer ones |
| `network log [--limit <n>]` | Recent requests (default 50): method, status, address, type, finished/failed/canceled. Recorded from the first web command on the page |
| `eval <javascript>` | The value as JSON (promises are awaited) |
| `screenshot --page [--full] [path]` | The page's own picture (viewport, or the whole page), not the phone's screen |

No inspectable page: `error: no inspectable Safari page; is Web Inspector on? ...`.

## The AI agents guide

The information panel's **AI agents** button (the
handle beside the phone, or <kbd>Ctrl</kbd>+<kbd>F10</kbd>) turns the card into
a setup guide for new users: connected with Developer Mode on; Settings › Apps ›
Safari › Advanced › **Web Inspector**; **Remote Automation** on the same page
(optional, for WebDriver-style tools); **Allow Paste** (`type`, and `open`
without the Web Inspector, paste through the iPhone's clipboard; some apps,
not necessarily Safari, also have Settings › Apps › the app › Paste from Other
Apps); **keep the iPhone unlocked**; and two commands to try, each with Copy
(it copies them with Lumipane's full path). The first three are checked live
while the guide is open (every 4 s, one check at a time, and **Check now**):
webinspectord answering means Web Inspector is on (no answer: off), and its
`WIRAutomationAvailabilityKey` tells Remote Automation. The check connects to
webinspectord like a web command would and then only reads the state that
connection keeps; nothing is checked while the guide is closed or at
connection time. The first time an agent's web command finds the Web Inspector
off, the guide opens by itself once, with a toast (remembered by
`%LOCALAPPDATA%\Lumipane\agent-guide-shown`; delete it to see that again).
`setup` opens it from a terminal. Mirroring keeps running throughout. Windows
only (the Linux panel has no guide).
