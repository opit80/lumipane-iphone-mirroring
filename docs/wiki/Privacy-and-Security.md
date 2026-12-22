# Privacy and security

Video, sound, input, files and the clipboard go directly between the PC and the
iPhone, over USB or your own network. Lumipane has no servers, accounts,
analytics or update checks.

## The one time Lumipane goes online

iOS needs Apple's Developer Disk Image on the phone before it offers screen
sharing. When it's missing (the first connection, and often after the phone
restarts), Lumipane does what Xcode does:

- downloads the image's files from the
  [DeveloperDiskImage](https://github.com/doronz88/DeveloperDiskImage)
  repository on GitHub, once, into `%LOCALAPPDATA%\Lumipane\ddi-cryptex`;
- asks Apple's signing server (`gs.apple.com`) to approve the image for this
  phone. The request carries the phone's chip identifiers (including its ECID)
  and a one-time number, like Xcode's, and is sent over HTTP.

Nothing else is sent: not your screen, files or anything about you. To turn
this off, start Lumipane with `--no-auto-ddi`; a phone then works only if the
image is already on it.

## The connection to the iPhone

Lumipane uses the developer services iOS provides for Xcode (screen, input,
clipboard, files), and only after you tap *Trust* on the iPhone. Over Wi-Fi the
connection is encrypted (TLS), and the iPhone has to prove it is the one paired
with this PC: it signs with the key it gave when paired over USB, so nothing
else on the network can stand in for it. Nothing on the iPhone is modified or
jailbroken.

## Clipboard and files

Copies go only between your PC and your iPhone, while connected. Content a
password manager marks as private on the PC is never sent, and text from the
iPhone is kept out of Windows' clipboard history and cloud clipboard. How files
from the iPhone are marked and named safely is in
[Files and clipboard](Files-and-Clipboard.md).

## Commands from a terminal

[Commands](Terminal-and-AI-Agents.md) reach the open Lumipane window through a
local pipe that only your own Windows user can open; other computers are
refused. Any program you run can therefore use the connected iPhone while
Lumipane is open.

## iPad display

Served on your own network only, at an address with a secret part, and only
while you use it; the firewall rule covers private and domain networks. The
picture is **not encrypted** on the network. See
[iPad as a display](iPad-as-a-Display.md#privacy).

## The program itself

Every line is in the repository, under the MIT license. Lumipane isn't
code-signed: see [Troubleshooting](Troubleshooting.md) for Smart App Control.
