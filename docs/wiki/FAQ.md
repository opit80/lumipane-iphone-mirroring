# FAQ

**Do I need a Mac, a jailbreak or a paid Apple account?**
No. Lumipane talks to the iPhone the way Xcode does, through services built
into iOS. You only need Developer Mode on.

**Is Developer Mode safe to leave on?**
It lets development tools connect to your iPhone, and only *after* it trusts
your PC. It doesn't weaken the passcode or install anything. You can turn it
off whenever you like (*Settings › Privacy & Security*); Lumipane then stops
working until it's back on.

**Does anything leave my PC or phone?**
Your screen, input, files and clipboard don't: they go directly between the
PC and the phone, over USB or your own network. Lumipane has no servers,
accounts or analytics. It goes online for two things. One is setting up
Apple's developer services on a phone, the first time and often after it
restarts: like Xcode, Lumipane downloads Apple's Developer Disk Image from
the [DeveloperDiskImage](https://github.com/doronz88/DeveloperDiskImage)
repository on GitHub (once), and asks Apple's signing server
(`gs.apple.com`) to approve it for the phone, which sends the phone's chip
identifiers (including its ECID) over HTTP. Start Lumipane with
`--no-auto-ddi` to turn that off. The other is asking GitHub, once a day,
whether there is a new version; it sends nothing about you, and you can turn
it off in the settings menu. More in [Privacy and security](Privacy-and-Security.md).

**How do I update?**
Lumipane asks you when there is a new version, and updates itself if you say so.
To look right away, right-click the bar (or click the gear) and choose *Check
for updates now*. With the portable zip, download the new one and replace the
folder. Your pairings and settings stay.

**Which iPhones and iPads work?**
Any on **iOS / iPadOS 27 or later**: Apple's screen sharing and control
service refuses older versions. Tested on an iPhone 11 and an iPad (10th
generation) with Windows 11; reports about other models are welcome.

**Does it work with an iPad?**
Yes, in portrait and landscape. Turn the view with <kbd>F12</kbd> to match the
iPad; the Home and App Switcher swipes come from the bottom of what you see.
Keyboard, clipboard and drag and drop work as on an iPhone.

**Is there sound?**
Yes: the iPhone's sound plays on the PC's default output, and recordings
include it. <kbd>F8</kbd> or the speaker button on the bar mutes it on the PC.

**Why doesn't the window turn by itself when an app goes landscape?**
The iPhone always sends its screen upright. Lumipane asks it which way it is
turned and follows; when it doesn't answer, use <kbd>F12</kbd> or the rotate
button.

**Why does a tap take about 90 ms to show?**
That time is the iPhone itself: noticing the touch, drawing the app,
encoding the video. Lumipane's own part is about 1 ms (measured with Mirrorly 2.0.2, before
Lumipane added sound and the phone body, and not repeated since). See
[LATENCY.md](https://github.com/opit80/lumipane-iphone-mirroring/blob/main/docs/LATENCY.md).

**Can I touch the iPad when it's a display?**
No: it's used with the PC's mouse and keyboard, like any other monitor.
Windows silently ignores touch from other apps while an administrator
window is in front, which made it unreliable.

**Can two iPhones be mirrored at once?**
No, one at a time. Disconnect and pick another in the list to switch.

**Why isn't Lumipane signed? SmartScreen warns, and Smart App Control blocks it.**
The project has no code signing certificate. The source is all here to build
yourself (see [Building from source](Building-from-Source.md)).
