# Screenshots and recordings

| Press | Or on the bar | You get |
|---|---|---|
| <kbd>F6</kbd> | the camera button | A full-resolution PNG in **Pictures › Lumipane**, copied to the clipboard and opened in the editor |
| <kbd>F7</kbd> | the record button | A recording in **Videos › Lumipane**; press again to finish |

While recording, the record button is a red stop button and the window's
title ends in *· Recording*. A message says where the file went and how long
it is.

Files are named by the time they were taken (`Lumipane 2026-10-20
07.21.57.mp4`). Screenshots prefer the phone's own capture, keeping its
resolution and orientation. If that fails or times out after five seconds,
Lumipane uses the decoded video frame with the view's rotation.

The separate editor offers crop with resizable edges, pen, line, arrow,
rectangle and translucent highlight, six colours and four stroke widths.
Each completed edit updates the clipboard and the **same PNG**. Ctrl+Z / Ctrl+Y
undo / redo; Ctrl+C copies, Ctrl+S saves an additional PNG, Enter copies and
closes, Esc closes. Set `MIRROR_SHOT_EDITOR=0` to only copy and save. Screenshot
copies are not sent back to the iPhone by the clipboard bridge. See
[Using Lumipane](Using-Lumipane.md#screenshots) for the full editor shortcuts and
device checks.

Recordings are turned the way you have the view turned (<kbd>F12</kbd>), so a
landscape game records in landscape. Set the rotation before you start
recording; turning it during a recording doesn't change the file.

## How recordings work

A recording is **the phone's own video stream**, written to an MP4 file as it
arrives. The picture is never decoded and encoded again, so recording:

- costs next to nothing, and doesn't slow the mirror down;
- keeps exactly the quality the phone sent;
- has the phone's own frame timing: smooth playback, the right length.

The file is HEVC (H.265) video in MP4, like the iPhone's own videos. Windows'
Media Player and Photos play it with the HEVC Video Extensions.

The iPhone's **sound** goes in as AAC, even while it is muted on the PC
(<kbd>F8</kbd>). A recording ends by itself, and is saved, if the phone disconnects or you quit Lumipane.

## Details, for the curious

- The phone pads its picture for the encoder (an iPad's 1640 × 2360 screen
  arrives as 1648 × 2384) without saying so in the stream. Lumipane rewrites
  the stream's sequence header (SPS) with the crop, which every player
  honours.
- The stream's timestamps run on a clock that isn't the usual 90 kHz (about
  24 kHz, and not documented); Lumipane measures its rate over the recording
  against the PC's clock.
- The view's rotation is stored as the track's display matrix.

The writer is a small purpose-made one (`crates/video/src/mp4.rs`), which
saves shipping FFmpeg's 22 MB container library.
