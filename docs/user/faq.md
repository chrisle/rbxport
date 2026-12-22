# FAQ

[Documentation](../README.md)

## What is RBXport for?

RBXport manages a rekordbox library and exports it to USB sticks and PRO DJ
LINK. It is not DJ performance software. See the [README](../../README.md) for
its scope.

## Can I register or map a DJ controller?

No. RBXport does not register DJ controllers, map their buttons, pads, or
knobs, and has no performance mode. This includes models such as the Pioneer
DDJ-FLX4, DDJ-FLX8, and DDJ-FLX10. A missing controller setup or performance
mode is not a bug in RBXport.

To set up a controller or use its performance mode, use rekordbox or the
controller's own software.

## Can I manage my library in RBXport and use it in rekordbox performance mode?

Yes, one after the other. RBXport has no library of its own: it opens the
library rekordbox is set to use (the `master.db` and `share` folder named by
`masterDbDirectory` in rekordbox's settings), so rekordbox opens the same
library without any conversion or setup. RBXport still has no performance mode.
Open rekordbox to use its performance mode and mixer.

Use them one at a time. RBXport refuses to change the library while rekordbox
or its agent is running, so quit rekordbox before editing in RBXport, then
quit RBXport before reopening rekordbox. Restoring a backup and syncing a USB
stick also need rekordbox closed; creating a backup does not.

Hot cue and beat grid edits on collection tracks save directly to the library.
To see those edits in rekordbox, open that same library. If the library is on
an external drive, keep it mounted while using either app. To copy playlists
to a USB device, use **SYNC** in Sync Manager.
[USB export guide](usb-export.md#what-a-selection-exports)

To use a different library in both apps, switch it in RBXport under
Preferences → Advanced → Database → Database management, or in rekordbox under
Preferences → Advanced. Either one sets the location the other reads. See
[Library location](../reference/library-location.md).

## How do I find missing tracks after moving my music?

Reconnect the drive and open **File → Display All Missing Files**. If the
folders moved together, select the affected tracks, click **Relocate**, and
pick the first file. Choose **Yes** to look for the others in the new
location. To search a whole drive by filename, add its music folder in
**Preferences → Advanced → Database → Auto Relocate Search Folders**,
then run **Auto Relocate**. See [Find missing tracks](missing-files.md).

## Do I need rekordbox to use RBXport on Linux?

No. On first start with no library, RBXport offers to create an empty one, and
you can import music, build playlists and export to a USB stick without
rekordbox or a copied `master.db`. See [Using RBXport on Linux](linux.md).

## Where does Sync Manager's iTunes column get my Music library?

On macOS, RBXport reads the Music app's library directly through Apple's
iTunesLibrary framework, so you do not need to share or export a
`Library.xml`. Recent macOS versions no longer write that file and no longer
offer **Share Library XML with other applications** in Music. The first time,
macOS asks whether RBXport may access Media & Apple Music. The first read
after RBXport starts can take a few minutes, because macOS's Music library
service sometimes holds it back; later reads take a few seconds. Import brings
the ticked playlists as Sync Manager read them, so to pick up playlists you
changed in Music since, close and reopen Sync Manager.

If the column finds no library, open **System Settings → Privacy & Security →
Media & Apple Music** and turn on RBXport. You can also export a copy in Music
with **File → Library → Export Library…** and choose that file in the column.

A file you choose, in the column or under **Preferences → Advanced → Database
→ iTunes → iTunes Library File**, is kept and read every time the column opens
instead of the Music library. Click **Clear File** beside it to go back to
the Music library. An exported file does not update itself, so export it
again after you change playlists in Music.

On Windows, RBXport reads the `Library.xml` that iTunes writes when **Share
iTunes Library XML with other applications** is on in iTunes's Advanced
preferences, or a file you choose.

## On macOS, a track will not play and says "Operation not permitted"

That message means macOS refused RBXport permission to read the audio file.
RBXport is not sandboxed and only opens the file for reading, so the refusal
comes from macOS file privacy, not from the file's format or from rekordbox.

Try these in order, and stop at the first that works:

1. Open **System Settings → Privacy & Security → Files & Folders**, find
   RBXport, and turn on the folder or drive the track is in (for example
   Desktop, Documents, Downloads, a removable drive or a network volume).
   macOS asks the first time RBXport reads a protected location; if you
   chose Don't Allow, change it here.
2. If RBXport is not listed or the track is somewhere else (for example under
   `~/Music`), open **Privacy & Security → Full Disk Access**, turn RBXport
   on, and restart RBXport.
3. Check that your account can read the file in Finder (Get Info → Sharing &
   Permissions).

What is verified: a user on macOS reported that local tracks under `~/Music`
played with Full Disk Access on and failed with it off, and a read-only open
that the system refuses reports exactly this error. Which specific privacy
rule covers a given folder is decided by macOS and varies by version and
location; RBXport's own testing did not identify the rule for `~/Music`.
Full Disk Access is the broadest setting, so prefer step 1 where it works.
