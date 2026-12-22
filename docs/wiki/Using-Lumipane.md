# Using Lumipane

## Mouse

| Do this | To |
|---|---|
| **Click** / **drag** on the screen | Tap / swipe |
| **Mouse wheel** | Scroll |
| **Drag up from the very bottom edge** | Go Home; pause before letting go for the App Switcher. Works in landscape too. |
| **Drag down from the top edge** | Notification Center (left) or Control Center (right) |
| **Right-click** | Go Home |
| **Ctrl + wheel**, or the **green button** | Make the window bigger or smaller |

## The bar

Point at the window and a bar slides in above the phone's screen. It never
covers the top edge, so Notification Center and Control Center stay
reachable.

| Button | Does |
|---|---|
| Red / yellow / green | Close, minimise, change size |
| Copied-files chip | What you copied on the iPhone: drag it out to Windows (see [Files and clipboard](Files-and-Clipboard.md)) |
| Monitor *(iPads only)* | Use the iPad as a display (see [iPad as a display](iPad-as-a-Display.md)) |
| Record / Camera | Record the screen, take a screenshot (see [Screenshots and recordings](Screenshots-and-Recordings.md)) |
| Link | Disconnect, or connect again |
| Speaker | Mute the iPhone's sound on this PC, or turn it back on |
| Rotate | Turn the view for landscape apps |
| App Switcher, Home | As the phone's own gestures |
| Gear | Settings: which app on the phone keeps the documents you drop (also on a right-click of the bar) |

Rest the pointer on a button to see its name and shortcut.

Drag the bar's empty space to move the window. On a small window the bar
leaves out the buttons it has no room for.

Lumipane is light or dark to match Windows (*Settings › Personalization ›
Colors › Choose your mode*, the app mode), and changes as soon as Windows does.
On an iPad display, the page before you start follows the iPad's own setting.

## Keyboard

Typing goes straight to the iPhone, like a Bluetooth keyboard. Ctrl stands in
for ⌘.
The number pad types numbers with Num Lock on, and with it off moves the cursor
as it does on Windows (arrows, Home, End, Page Up and Down, Delete).

| Keys | Action |
|---|---|
| <kbd>Ctrl</kbd> <kbd>C</kbd> / <kbd>V</kbd> / <kbd>X</kbd> / <kbd>A</kbd> / <kbd>Z</kbd> | Copy, paste, cut, select all, undo |
| <kbd>Ctrl</kbd> <kbd>1</kbd> · <kbd>F1</kbd> | Home |
| <kbd>Ctrl</kbd> <kbd>2</kbd> · <kbd>F2</kbd> | App Switcher |
| <kbd>Ctrl</kbd> <kbd>3</kbd> | Spotlight |
| <kbd>F3</kbd> | Lock (side button) |
| <kbd>F4</kbd> / <kbd>F5</kbd> | Volume down / up |
| <kbd>F6</kbd> | Capture, copy and edit a screenshot |
| <kbd>F7</kbd> | Start / stop recording |
| <kbd>F8</kbd> | Mute / unmute the iPhone's sound on this PC (recordings keep it) |
| <kbd>F10</kbd> | Latency overlay |
| <kbd>Ctrl</kbd> <kbd>F10</kbd> | Information panel |
| <kbd>F11</kbd> | Full screen |
| <kbd>F12</kbd> / <kbd>Shift</kbd> <kbd>F12</kbd> | Turn the view for landscape apps |
| <kbd>Ctrl</kbd> <kbd>F12</kbd> | Auto-rotate on / off |

The iPhone always sends its screen upright. When it reports which way it is
turned, the view follows; otherwise turn it yourself with <kbd>F12</kbd> or the
Rotate button. Turning it by hand pauses auto-rotate until the next
connection, or until <kbd>Ctrl</kbd> <kbd>F12</kbd>.

## Screenshots

Press <kbd>F6</kbd> or the bar's **camera** button. Lumipane requests a PNG
directly from the iPhone, copies it to the Windows clipboard and saves it in
**Pictures › Lumipane**. If the phone capture fails or times out after five
seconds, Lumipane uses the latest decoded video frame instead. Direct captures
keep the phone's own resolution and orientation; the fallback follows the
mirror's rotation. No window borders or toolbar are captured.

The screenshot editor opens separately, so mirroring keeps running. Its dark
toolbar offers **Crop, Pen, Line, Arrow, Box and Highlight**, six colours and
four stroke widths (in original image pixels). The highlighter is translucent.
The preview fits the monitor; copying and saving retain full image resolution.

The whole image is selected initially. With **Crop**, drag a new area or resize
the selection from its edges or corner handles. Cropping keeps annotations
editable and can be undone. Every completed drag, undo and redo automatically
copies the cropped, annotated result and updates the **same PNG** in Pictures.
Closing leaves the latest result on the clipboard and in that file. **Save as**
creates an additional PNG; automatic updates continue to the original file.

| Editor shortcut | Action |
|---|---|
| <kbd>1</kbd>–<kbd>6</kbd> | Crop, Pen, Line, Arrow, Box, Highlight |
| <kbd>[</kbd> / <kbd>]</kbd> | Previous / next stroke width |
| <kbd>Ctrl</kbd> <kbd>Z</kbd> / <kbd>Ctrl</kbd> <kbd>Y</kbd> | Undo / redo |
| <kbd>Ctrl</kbd> <kbd>C</kbd> | Copy the current result again |
| <kbd>Ctrl</kbd> <kbd>S</kbd> | Save as PNG |
| <kbd>Enter</kbd> | Copy and close |
| <kbd>Esc</kbd> | Close, keeping completed edits |

Both PNG and CF_DIB clipboard formats are provided for Windows apps. Lumipane
marks its screenshot copies so the clipboard bridge does **not** send these
large images back to the iPhone. Other Windows copies still transfer normally.
Set `MIRROR_SHOT_EDITOR=0` before starting Lumipane to copy and save without
opening the editor. Text annotations are not currently offered.

For a device check, capture a portrait and landscape screen, paste into Paint,
then crop and draw in each tool. Paste again after releasing the mouse and
after undo/redo; check that the saved PNG matches. Try Enter, Esc and Save as,
and repeat with `MIRROR_SHOT_EDITOR=0`. While editing, check that the mirror
keeps moving. In `%LOCALAPPDATA%\Lumipane\logs\Lumipane.log` (or `--console`),
look for `screenshot source=phone`, or `screenshot source=video fallback` after
an API failure, and `screenshot edit published; clipboard bridge suppressed`.
An ordinary PC text copy should still reach the phone; screenshot copies should
not. Failure to access the clipboard or save folder is shown in the editor.

## Information panel

The handle beside the phone's right edge (shown with the bar) or
<kbd>Ctrl</kbd> <kbd>F10</kbd> slides out a panel: live numbers (frame rate,
bitrate, video and sound delay, lost packets, battery), the USB /
Wi-Fi switch, Dim screen / Restore (about 50 %: the old level can't be read)
and the sound and auto-rotate switches. With no room on the right it opens to
the left.

**AI agents** (beside the close button) turns the panel into a setup guide
for letting an AI agent on this PC use the iPhone (Safari's Web Inspector,
Remote Automation, Allow Paste, staying unlocked), with each step's state
checked live and commands to try. **Done** returns to the panel. Details in
[Terminal and AI agents](Terminal-and-AI-Agents.md#the-ai-agents-guide).

**APPS** opens up to eight favorite apps on the connected iPhone with one
click. **Edit** replaces the panel contents with an alphabetical list of
installed user apps and common Apple apps. Click a star to add or remove a
favorite; new favorites are appended in selection order. Type to filter by
name or bundle ID, use **Backspace** to edit the search, and use the mouse
wheel to scroll. **Done** or **Esc** returns to the information panel.
While the editor has keyboard focus, typing stays in the search instead of
going to the phone. **Ctrl+F10** can close the panel from the editor too.

Favorites are stored as an ordered JSON array of bundle IDs in
`%LOCALAPPDATA%\Lumipane\favorites.json`. The first-run defaults are Safari,
Settings, Photos and Camera. A missing or invalid file uses those defaults;
an empty array keeps the section empty. Apps missing from the connected
iPhone are hidden without removing their saved IDs (they still count toward
the eight-favorite limit). In **Edit**, those saved entries are marked
**not installed** so their stars can still be removed. App controls are
disabled while disconnected.
Icons load lazily into memory with an initial-letter placeholder; app requests
use the separate service tunnel and never wait inside panel drawing.

To check on a phone, open the panel with **Ctrl+F10**, click a favorite and
check that it opens on the iPhone. In **Edit**, search for an installed app,
scroll, change a star and return with **Esc**; typing should reach the phone
again. Restart Lumipane to check persistence, then disconnect and reconnect
to check disabled controls and refreshed apps. Try a favorite after removing
its app from the phone: it should disappear after reconnecting while its ID
stays in the file. No environment variable is required. In
`%LOCALAPPDATA%\Lumipane\logs` (or with `--console`), look for
`panel app list finished`, `panel favorites changed` and
`panel app launch finished` with `success=true`. A failed launch shows
`Couldn't open X`. Check that the video keeps moving while the list and icons
load.

## Disconnect and switch iPhones

The **link button** on the bar disconnects: Lumipane lets go of the iPhone (its camera
and microphone are free again) and stays disconnected, even while it is
plugged in or on the same Wi-Fi, until you connect again.

While disconnected, the window lists every iPhone and iPad Lumipane knows:

| You see | Means |
|---|---|
| 🟢 **Plugged in** | Connected by cable: click it to mirror over USB |
| **Wi-Fi, when nearby** | Connected to this PC before: click it to find it on your network |
| **Forget** | Remove its Wi-Fi pairing (plug it in again to use it) |

To use **another iPhone**, disconnect, plug it in and click it; the first
time it needs Trust and Developer Mode like the first. With two plugged in at
once, Lumipane asks which one to mirror.

Only one Lumipane runs at a time: starting it again brings the open window
forward.
