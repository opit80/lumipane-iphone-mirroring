# Files and clipboard

Everything here goes through the iPhone's own clipboard (iOS's pasteboard
service), so it works with any app, in both directions, while Lumipane is
connected.

## iPhone → Windows: copy, then drag

1. On the iPhone, **copy** what you want:
   - **Photos:** open a photo › **Share** › **Copy Photo**. For several, tap
     **Select**, pick them, then **Share › Copy Photos**.
   - **Files:** touch and hold a file in Files › **Copy**.
2. Lumipane fetches it at once, at full quality, and says
   *"Photo copied · drag it from the bar"*. It's also on the Windows
   clipboard: **Ctrl+V** into Explorer, a chat or an email works too, and a
   photo pastes as a picture into Paint, Word and the like.
3. Point at the window and **drag the chip** on the bar onto the
   desktop, into a folder, or into any app that takes files.

Files keep their names (`Invoice.pdf` stays `Invoice.pdf`); photos are named
by date and time. Fetched files stay in `%LOCALAPPDATA%\Lumipane\clipboard`
until you copy something else.

## Windows → iPhone: drop on the window

Drag files from Explorer and drop them on the mirrored screen.

| You drop | What happens on the iPhone |
|---|---|
| **Photos and videos** | Pasted into the app you have open (a chat, a note, an email), as if you pressed ⌘V there. Open the place you want them first. |
| **Documents** (PDF, Word, text, …) | Saved with their names in **Files › On My iPhone › *app* › Lumipane**, and put on the clipboard too, so you can paste them into a chat. |

iOS doesn't let other programs write to the top level of *On My iPhone*, so
documents go into a **Lumipane** folder inside an app that shares files with
the PC. Choose which app with the **gear** on the bar (or a right-click on
the bar): it lists the apps on the phone that can keep files, and
*Automatic* picks VLC or Chrome when installed. In Files, touch and hold
that folder and choose **Favorite** to find it in the sidebar.

Up to 200 MB per drop. Folders aren't sent; drop the files in them. To paste a
photo into a folder in Files, click an empty spot in that folder first.

Files from the iPhone are marked as coming from another computer, as
downloads are, so Windows and Office are as careful with them. A name
Windows would run when opened (`.exe`, `.lnk`, `.url` and the like) gets
`.txt` added, and invisible characters that could disguise a name are
removed. One copy on the iPhone can bring at most 100 items and 2 GB.

## One clipboard

| You copy | On | Then |
|---|---|---|
| Text or a picture | Windows | Paste on the iPhone: **Ctrl+V** in Lumipane, or touch and hold › **Paste** |
| Files (in Explorer) | Windows | **Ctrl+V** in Lumipane: photos are pasted, documents saved by name |
| Text | iPhone | **Ctrl+V** anywhere on the PC |
| Photos or files | iPhone | **Ctrl+V** on the PC (and the chip on the bar) |

The newest copy wins: copy on the iPhone after the PC, and Ctrl+V in
Lumipane pastes the iPhone's copy.

**Privacy.** Anything a password manager marks as private on the PC, or
keeps out of Windows' clipboard history or cloud clipboard, is never
sent to the iPhone, and text that comes from the iPhone is kept out of
Windows' clipboard history and cloud clipboard. On the iPhone the paste
suggestion reads *"Paste from dtpasteboardd"*: that is the iOS service
Lumipane hands the copy to, and iOS doesn't let it be renamed.
