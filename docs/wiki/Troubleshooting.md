# Troubleshooting

Lumipane's window says what it is waiting for (*Unlock your iPhone*, *Turn
on Developer Mode*, …). Start there; the tables below cover the rest.

## Connecting

| Problem | Try |
|---|---|
| "Update to iOS 27" / "Update to iPadOS 27" | Apple's screen sharing service needs iOS / iPadOS 27: *Settings › General › Software Update*. |
| "Apple Devices is required" | Install [Apple Devices](https://apps.microsoft.com/detail/9np83lwlpz9k) from the Microsoft Store, then plug the iPhone in again. |
| "Open Apple Devices" | Apple Devices is installed, but its USB service isn't running (its entry is off in *Task Manager › Startup apps*). Lumipane tries to start it; if that fails, open Apple Devices once or turn the startup entry back on. |
| "Smart App Control blocked an app" | Windows blocks unsigned apps it doesn't know yet, and Lumipane isn't signed. Smart App Control can't make an exception for one app: the only way for now is to turn it off (*Windows Security › App & browser control › Smart App Control*), which on many Windows versions can't be undone without resetting Windows. |
| Stuck on "Trust this computer" | Unlock the iPhone, tap **Trust**, enter the passcode. |
| No Developer Mode switch in Settings | Keep Lumipane open with the iPhone plugged in: Lumipane asks iOS to show it. Then *Settings › Privacy & Security › Developer Mode*. |
| Lumipane connects to the wrong iPhone | Disconnect (the link button on the bar), then click the right one in the list. |
| Not found over Wi-Fi | Same network? Network profile **Private**? VPN off? Connect by USB once. See [USB and Wi-Fi](USB-and-Wi-Fi.md). |

## The picture

| Problem | Try |
|---|---|
| Black screen, or "iPhone is busy" | Close the Camera, or any app using the camera or microphone. |
| The camera says it's in use | Click the link button on the bar to disconnect: Lumipane then releases it. |
| Choppy over Wi-Fi | Move closer to the router, use 5 GHz, turn Wi-Fi power saving off. |
| A landscape app shows sideways | Turn the view with <kbd>F12</kbd>: the iPhone always sends its screen upright. |

## Files and clipboard

| Problem | Try |
|---|---|
| Nothing appears after copying on the iPhone | Copy it again with the iPhone unlocked and Lumipane connected. |
| Ctrl+V on the iPhone pastes the wrong thing | The newest copy wins: copy it again on the side you want. |
| A dropped photo didn't paste | Open the place you want it first (a chat, a note), then drop again. |
| A document went "somewhere" | *Files › On My iPhone › (an app) › Lumipane*: see [Files and clipboard](Files-and-Clipboard.md). |

## Screenshots, recordings, iPad display

| Problem | Try |
|---|---|
| A recording won't play | It's HEVC: Windows plays it with the HEVC Video Extensions (Microsoft Store). |
| "Nothing to capture yet" | Wait until the phone's screen shows in the window. |
| The iPad display | See its own [problems table](iPad-as-a-Display.md). |

## Logs

The log is at `%LOCALAPPDATA%\Lumipane\logs\Lumipane.log` (paste that into
File Explorer's address bar). It starts afresh each time Lumipane starts. The
iPad display's one-time setup writes `display-setup.log` next to it.

To watch the log live, start Lumipane with `Lumipane.exe --console`.

Still stuck? [Open an issue](https://github.com/opit80/lumipane-iphone-mirroring/issues/new/choose)
with the log: the form asks for what helps. The log contains no passwords,
but does contain your device's name.

## Starting over

- **Forget an iPhone's Wi-Fi pairing:** disconnect, click **Forget** next to it.
- **The first-run welcome screen again:** delete
  `%LOCALAPPDATA%\Lumipane\onboarded`.
- **Everything Lumipane keeps** (pairings, logs, fetched clipboard files,
  the iPad display's address and position) is in `%LOCALAPPDATA%\Lumipane`.
