# Using RBXport on Linux

[Documentation](../README.md) · [FAQ](faq.md) · [Library location](../reference/library-location.md) · [USB export](usb-export.md)

You do not need rekordbox, a Windows or macOS virtual machine, or a copied
`master.db` to use RBXport on Linux. RBXport can make its own, empty library
the first time it starts, and export it to a USB stick.

Evidence markers follow the repository convention: **[OBS]** is something
read in the code or docs named beside it (or observed, where said),
**[ASSUME]** is an inference, and **[UNKNOWN]** was not checked. Nothing here
has been tried with a physical stick or player on Linux.

## First start: no library yet

1. [OBS `crates/rbl-db/src/lib.rs` `default_library_dir`] On Linux, as on
   macOS, the default library folder is `~/Library/Pioneer/rekordbox` (so the
   database is `~/Library/Pioneer/rekordbox/master.db`). It is not directly in
   your home folder, and it is not under `~/.config`.
2. [OBS `crates/rbl-db/src/locate.rs`] If nothing names another library and
   that `master.db` does not exist, the start-up check reports "no library
   here, one may be made". It does not look for rekordbox.
3. [OBS `src/views/library/NewLibraryDialog.tsx`] The window then shows **No
   rekordbox Library** with the text "rekordbox isn't installed and there is no
   rekordbox database. Would you like to create a new database?", the path it
   would use, and the buttons **Create** and **Quit**. This is the expected
   first-run question on a machine without rekordbox, not an error.
4. [OBS `crates/rbl-db/src/new_library.rs`] **Create** makes the folders
   `share/PIONEER/Artwork` and `share/PIONEER/USBANLZ` and an empty
   `master.db` in that folder. The database is built beside its final name
   and moved into place only when complete, and an existing `master.db` is
   never replaced.
5. [OBS `src-tauri/src/lib.rs` `spawn_library_load`] The library is loaded on a
   background thread, so the window is not blocked while it is read.

After you choose **Create**, the dialog stays open while the library loads.
It closes when the empty collection is ready. If creation fails, the dialog
shows an error. If the database is created but cannot be opened, RBXport
closes the dialog and shows a library load error.

[OBS] A first-run AppImage test in Fedora 44 userspace started with an empty
home directory, created and displayed an empty collection, then reopened it
on the next launch. The test used Xvfb and AppImage extract-and-run mode.

If the app or desktop freezes, report the RBXport version, Fedora version,
desktop session (Wayland or X11), and whether the freeze happened before or
after selecting **Create**. If you can reproduce it from a terminal, include
any error output. The cause of the desktop freeze in
[issue #848](https://github.com/chrisle/rbxport/issues/848) remains [UNKNOWN].

## "GTK could not open a display"

[OBS `src-tauri/src/gtk_startup.rs`] When GTK cannot connect to a desktop
display, RBXport exits before opening a window and prints a line beginning
`rbxport could not start: GTK could not open a display.` to the terminal and
its log. The line says whether `DISPLAY`, `WAYLAND_DISPLAY`, `GDK_BACKEND`
and `XDG_SESSION_TYPE` were set, and what to change. Common causes:

- Starting it outside a desktop session: from a text console, over SSH
  without X forwarding, or as a system service.
- Starting it with `sudo` or as another user, which usually cannot use your
  session's display. Run it as your own user.
- `GDK_BACKEND` naming a backend your session does not have, such as `x11` in
  a Wayland session without XWayland.

[OBS `src-tauri/src/appimage_wayland.rs`] The AppImage's GTK hook sets
`GDK_BACKEND=x11` on every start. In a Wayland session with no XWayland (no
`DISPLAY`), the AppImage restarts itself once with `GDK_BACKEND=wayland`,
because x11 cannot work there. [UNKNOWN] Starting on such a session has not
been tested on a physical machine.

## WebKitGTK 2.52 can crash when the app quits

[OBS] Upstream WebKit bugs 305909 and 315577 describe an EGL/GBM heap
corruption race at process exit. It is fixed on WebKit main and backported to
the 2.54 series; 2.52.6 is affected. It happens as the window closes, not while
you work. RBXport's log shows the version on every start (`webview version=`)
and warns when it is a 2.52 release.

- **deb**: uses your distribution's WebKitGTK. Update `libwebkit2gtk-4.1-0` to
  2.54 or newer when your distribution ships it.
- **AppImage**: bundles the WebKitGTK of the machine that built it, so updating
  your system's copy changes nothing; a build made against 2.54 or newer is
  needed. Use the deb if your host has 2.54+.
- **Nix**: both Nix packages use nixpkgs' pinned `webkitgtk_4_1`, not your
  host's library. The default package strips the AppImage's bundled WebKitGTK
  and runs it against that pinned copy; the source package uses it directly.
  The pinned version has not been verified [UNKNOWN]. Neither Nix package is
  a remedy, and neither is known to have the same exposure as the unmodified
  AppImage; check the pinned version before relying on either.
- Do not set `WEBKIT_*` environment variables to avoid it; upstream does not
  support that as a fix.

## Copying `master.db` from another computer is optional

[OBS] The flow above needs no file from rekordbox. If you already have a
rekordbox library on Windows or macOS you may choose to use it, but this is
never required to export a stick, and how best to move one to Linux has not
been tested [UNKNOWN]. RBXport opens the library named by `masterDbDirectory`
in `rekordbox3.settings`, else the default folder
([Library location](../reference/library-location.md)). Do not copy a library
that rekordbox is still using; RBXport refuses to change a library while
rekordbox is running.

## Import music and make playlists

- [OBS `src-tauri/src/menu.rs`] **Import** (Ctrl+O) adds audio files and
  **Import Folder…** (Ctrl+Shift+O) adds every audio file under a folder.
- [OBS `crates/rbl-db/src/import.rs`] The extensions imported are mp3, m4a,
  aac, flac, wav, aiff, aif, ogg and opus.
- [OBS `src/lib/contextMenus.ts`] Right-click the collection to **Create New
  Playlist**, **Create New Intelligent Playlist** or **Create New Folder**.
  Tracks are added to a playlist with the Add To Playlist command
  ([OBS `src-tauri/src/lib.rs` registers `add_tracks_to_playlist`]).
- Whether Auto Analysis runs on imported tracks follows the Preferences
  setting ([OBS `src/app/App.tsx` `runImport`]).

## Export to a rekordbox-compatible USB stick

1. Format the stick yourself. [OBS `crates/rbl-devices/src/format.rs`]
   RBXport's own formatter exists only on macOS; on Linux the call reports
   that formatting is not supported. FAT32 is the format its code describes as
   readable on macOS, Windows, Linux and CDJs; exFAT and HFS+ are also handled
   by the export planner ([OBS `crates/rbl-export/src/plan.rs`,
   `docs/reference/usb-export-pipeline.md`]).
2. Mount it. [OBS `crates/rbl-devices/src/lib.rs`] A volume is offered as an
   export target when it is reported removable or is mounted under `/media/`,
   `/run/media/` or `/mnt/`. Desktop auto-mounting normally uses the first
   two [ASSUME]. A stick mounted elsewhere, such as under your home folder,
   is not offered unless it reports itself as removable.
3. Right-click a playlist or folder, choose **Export Playlist** or **Export
   Folder**, then the stick; or use **Sync Manager** to make the stick hold
   exactly the ticked playlists ([OBS `docs/user/usb-export.md`]).
4. [OBS `crates/rbl-export/src/lib.rs`] Your rekordbox My Settings files
   (`MYSETTING.DAT`, etc.) are copied to the stick only when rekordbox's
   settings folder exists on the machine; without rekordbox they are simply
   not copied, and the export goes ahead.
5. [OBS `docs/reference/usb-export-db.md` "Root selection"] A blank stick
   gets the `PIONEER` folder (`.PIONEER` on a blank HFS+ volume). The
   preference **Setup PIONEER folder on USB drives** (Preferences → USB
   Export → Sync) controls creating the folders on a new drive.
6. Eject with the app's eject action, which uses `udisksctl unmount`
   ([OBS `crates/rbl-devices/src/eject.rs`]), and do not unplug while saving.

## Limits

- [OBS `docs/reference/usb-export-pipeline.md`, "Not yet shown"] No physical
  player has loaded a stick written by this pipeline, and Linux physical
  sticks are unverified. Emulator results are not physical-device results.
- [OBS] RBXport does not format sticks on Linux.
- [UNKNOWN] Native Fedora desktop startup with the AppImage mounted normally,
  kernel filesystem drivers for exFAT or HFS+, and auto-mount locations other
  than those listed remain unverified here.
- RBXport is not performance software and does not register controllers
  ([FAQ](faq.md)).
