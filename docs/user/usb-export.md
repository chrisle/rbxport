# USB export preferences

[Documentation](../README.md) · [USB format reference](../reference/usb-export-db.md)

USB export writes player libraries and audio copies to a device. These
preferences apply to playlist export and Sync Manager; compatibility
conversion also applies to individual track export.

If **Export Folder** or **Export Playlist** from the tree menu fails, its
status-bar error remains visible instead of expiring. Click the message to
open the log.

## Import from a USB device

Sync Manager has two actions. **SYNC** writes the ticked playlists to the
ticked USB devices and can carry supported player ratings and history
between the two device formats. **Import** brings changes from the ticked
USB devices into your desktop Collection according to **Preferences → USB
Export**.

When you click **SYNC**, RBXport preserves the **Automatic synchronization**
setting recorded for your Collection on each selected device.

| Preference | Default | What Import does |
| --- | --- | --- |
| Import cues and beat grids | On | Replaces cues and beat grids for matching tracks in your library with the device's. |
| Import play history | On | Adds the device's new play-history entries to your library. |
| Import CDJ/mixer settings | Off | Keeps the device's CDJ and mixer settings in RBXport; SYNC gives them to devices that have no settings of their own. |
| Import track ratings | On | Brings back ratings changed on the device since its last sync. |

The settings button beside **Import** (**Change import preferences**) opens
that Preferences pane at its Import section, and the one beside **SYNC**
(**Change sync preferences**) opens it at its Sync section, which holds
everything SYNC does: setting up the PIONEER folder on a new drive, deleting
music not in any playlist, Maximum CDJ compatibility and Verify all files. Library Protection must be off to import cues, play
history or ratings, and rekordbox must be closed to import play history or
ratings; a kind that cannot be imported for either reason is left out and the
status line says why.

RBXport matches each play using the USB database that recorded it. On an
RBXport export with verified history tracking, Import adds the matched plays
and increases each track's **DJ Play Count** once per newly imported play, up
to the play-count limit. A later import can add a newly matched play to the
same verified session. Repeating an unchanged import leaves the counts
unchanged.

A stock or older USB export has no verified history tracking, but Import still
counts its plays when the drive has a persistent volume identity on this
computer. It then treats a session as the same one when the USB's history
number and the ordered tracks match, whatever the history is named. An unchanged or renamed session adds no
history and no counts, and a play that could not be matched adds its history
entry and count once, when it later matches. A new session that reuses an
old session's number with different tracks stays on the USB, with a warning,
rather than being counted over the old one. A new session that reuses the
number with the same tracks looks identical to a replay and is not counted.
An earlier RBXport build kept no record of which USB a history came from.
Import therefore compares only the ordered tracks. A session with the same
ordered tracks as one that build added (even one you later removed) is not
added or counted again. A session with the same name whose tracks extend, or
are the start of, such a history stays on the USB with a warning. A session
that merely shares a name with an earlier one, but has different tracks, is
imported and counted as new. This checks recorded data only; it cannot tell
two different sessions with identical tracks apart.

Import leaves DJ Play Count unchanged, and the status line says so, when
that identity is unavailable or the USB holds rekordbox's own import record
(`rekordbox/ImportedHistory.xml` under `PIONEER` or `.PIONEER`, in any letter
case), because rekordbox may have counted those plays already. It can still add fully matched
sessions to **Histories** then. Such a USB cannot show whether a session is
new, a renamed copy of one already imported, or a new session reusing an old
one's number with the same tracks, so counting its plays could count them
twice. A session stays on the USB if the two catalogs disagree about the
tracks it contains. Without verified history tracking, a session also stays on
the USB if any of its plays cannot be matched.

A USB gets verified history tracking when its first sync is RBXport's SYNC
and the drive has no files in its `PIONEER`, `.PIONEER` or `Contents`
folders yet, apart from display settings saved for the USB under **Devices**
(`PIONEER/DEVSETTING.DAT`). Any other file there, including CDJ/mixer settings
saved by a player (`MYSETTING.DAT`, `MYSETTING2.DAT`, `DJMMYSETTING.DAT`), means
the drive is not empty and it does not get the tracking. Later
RBXport syncs keep the tracking. A USB first written by rekordbox or by an
RBXport version without history tracking does not gain it from a later sync.
To have DJ Play Count follow your sets, import the history from such a USB,
then sync your playlists to an empty USB drive and play from that one.

RBXport updates your desktop Collection when you run **Import**.
In rekordbox, choose **Update Collection** on the device or use the
device-to-rekordbox arrow in Sync Manager.

SYNC goes from your library to the device, so for the tracks it writes your
library's cues and beat grids win: a cue or beat grid changed on a player is
replaced by your library's. To keep a player's cues and grids, run **Import**
before SYNC. If your library has no analysis for a track, SYNC keeps the
device's waveforms and beat grid for it, edits included.

A player cue can live in the device library or its analysis files. If SYNC
would remove the track carrying an added or edited cue, it stops and names
the track.
Keep a playlist that holds the track in the sync, or delete the track from
the device in rekordbox, then sync again. Importing the cue does not clear
this stop.

A player rating on a managed export with a verified baseline can carry to
both device formats when the Collection rating is unchanged. If the player
and Collection ratings changed to different values, SYNC stops and asks you
to import the rating before syncing.

### Track ratings

Changes in either OneLibrary or legacy Device Library are imported, including
clearing a rating to zero. Unchanged device ratings preserve desktop edits.
When both the device and desktop rating changed, the device wins and the
result reports how many desktop edits were replaced. Repeated imports of
already matching ratings make no further changes.

Conflicting edits in the two device databases stop the import; reconcile
them in rekordbox first. Devices without a matching RBXport export baseline
are skipped with a warning; sync the device once to create one. Normal
exports write 0–5 stars to both device formats.

RBXport 1.6.0 and earlier wrote OneLibrary ratings on rekordbox XML's scale
(51 per star). Players that read OneLibrary, such as the CDJ-3000X, show no
stars for those tracks. Sync the USB once to rewrite them as 0–5 stars;
rating import reads the old values as the same stars.

## What a selection exports

- A playlist exports its tracks. An intelligent playlist exports the tracks
  its rule admits at the time of export.
- Each track goes on the stick with the BPM, key, length and analysis files
  your library holds for it when the export starts, including a track
  analysed while an analysis run is still going.
- **Export Folder** exports every playlist and intelligent playlist under the
  folder, at any depth. The device gets the folder, its subfolders (including
  empty ones), and the folders above it, with each playlist inside its folder.
- **Export Playlist** and **Export Folder** (right-click a playlist or folder,
  then choose a connected stick) add to what the stick already holds, as
  rekordbox's do, and so does **Export Track**: playlists and folders exported
  earlier, by either menu or Sync Manager, stay on the stick in their place,
  including empty folders and playlists since deleted from your library, and
  the stick's own playlists are kept. A playlist still in your library is
  updated to what it holds now; one deleted from your library stays as the
  stick has it.
- Dragging does the same as those menus, as in rekordbox: drop tracks on a
  stick's row under **Devices** (or on its Device Library, OneLibrary or All
  Tracks) to export just those tracks, as **Export Track** does, and drop a
  playlist or folder on the stick's row to export it, as **Export Playlist**
  and **Export Folder** do. The tree shows one section at a time, so open the
  Sub-Browser to have your playlists beside the stick. Tracks can also be
  dropped on [a playlist on the stick](#playlists-on-a-stick).
- A stick with no OneLibrary yet is given your library's track colour names
  (Preferences › Advanced › Browse › Color). After that the stick keeps its
  own; rename them under **Devices** › the stick › **Color**.
- Sync Manager makes each ticked stick hold exactly the ticked playlists: a
  playlist from your library that is no longer ticked, or that was deleted
  from your library, is taken off the stick.
- Sync Manager lists playlists, intelligent playlists, and folders. Ticking a
  folder ticks every playlist and intelligent playlist under it. The list
  updates when the library changes while the window is open; ticks on
  deleted playlists are removed.

## USB browse settings

**Preferences → DJ System → Category, Sort, and Column** supply defaults for
new USB libraries. Sync preserves settings already saved on a USB. To change
an existing USB, select it under **Devices** and use its corresponding tab.

When a USB holds both Device Library and OneLibrary, a browse-settings edit
updates both. If the existing Device Library menus cannot be updated safely,
the edit is refused and both libraries keep their previous settings.
If RBXport detects another app changing the settings during a save, reopen
the device and retry. Display-only saves can proceed while rekordbox holds
the USB database open.

A USB that already shows a different column, such as COMMENTS carried over from
rekordbox, keeps it when the Preferences default changes; set **Column** on the
USB's own Devices tab instead. A new USB with no column chosen starts as
**Not Specified**.

## What a USB holds after sync

A sync leaves one copy of each selected track's audio, analysis files, and
four cover files per image, plus the two library databases. When a track
leaves the selection, the same publication removes its audio, analysis, and any
cover image no remaining track uses. A repeat sync of an unchanged selection
adds no files. The space check counts the temporary staging copy of the
databases as well, so the free space it asks for before a sync is larger than
what the USB holds afterwards.

## Musical key notation on USB

- **Preferences → View → Display Type → Key display format** controls how
  RBXport displays keys and how new key analyses save them. Choose **Classic**
  (`Ebm`) or **Alphanumeric** (`2A`). To change a track's stored key, edit its
  Key field or run key analysis again. See [Analysis settings](analysis-settings.md).
- **Preferences → DJ System → General → Key display format** sets the
  default for USBs without a saved device setting.
- For a USB that already has its own setting, select the USB under **Devices**
  and choose **General → Key display format**. Sync preserves the setting saved
  on that USB.

Exports write each track's stored key to both Device Library and OneLibrary.
The USB's display setting is stored separately from those track keys.

## Playlists on a stick

Open the catalog status in the device panel to see the files RBXport found
and any differences between Device Library, OneLibrary, and SyncCore.
For a recognized 7.3 layout, the panel compares both player catalogs with
SyncCore and summarizes matching edits, conflicts, and rows that need
review. Expand a playlist conflict to see each catalog's folder path,
sibling position, and ordered tracks, including repeated entries. Expand a
track conflict to see the fields that disagree and the value in each
catalog. **Track paths to review** lists tracks the panel could not match
across the catalogs. Each track list shows up to 200 entries and says when
there are more. This 7.3 comparison is read-only. When two catalog paths are spelled differently,
the review pairs their tracks only if both paths resolve to the same audio
file.

When you sync a stick that rekordbox 7.3 has set up and the panel shows it
in sync, rbxport also records its playlist changes, and history sessions
played on the stick, in SyncCore, so rekordbox does not show them twice the
next time it opens the stick. If a player or rekordbox changed a rating or a
playlist on the stick since the last sync, sync stops and asks you to import
the change or open the stick in rekordbox first.
Quit rekordbox before syncing: rbxport will not write to a stick while
rekordbox is running.

The device panel reports different My Tag owners in Device Library and
OneLibrary. If the source Collection owner is unknown, preview and export
stop and ask you to reconcile the device in rekordbox.

The device panel also reports Hot Cue Bank differences between OneLibrary
and SyncCore. A OneLibrary rebuild keeps Hot Cue Banks, including their
folders and artwork, when the referenced recordings and cues can be carried
forward. A Collection cue that matches a bank cue keeps the original
device cue and the bank's link to it. Preview and export stop if a bank
cue would be removed, changed, or matched to more than one Collection cue.

OneLibrary recommendations stay on the device when both recordings can be
matched in the new export. Removing either recording removes the link.
Artwork attached to a retained OneLibrary playlist, folder, or album stays
on the device. If its file is missing, verification reports it and export
stops before replacing the catalog.

For a dual-format device without SyncCore, **Review playlist conflicts**
shows same-name playlists in the same folder and their track order.
The review starts with both versions selected. Preview the resulting names
or go back to change your choices. On compatible older devices with
matching track catalogs, **Apply playlist changes** saves a dated catalog
backup and writes the reviewed playlists to both player catalogs. Matching
recordings can have different track IDs in each catalog. If Sync Manager or
a direct playlist, folder, or track export opened the review, RBXport checks
the original library and device again before resuming the export.

**Back up device catalogs** saves a dated snapshot in RBXport's local app
data, including committed changes in the SQLite write-ahead logs. Close
rekordbox and finish any other device operations before taking the backup.
To undo a catalog update, choose **Find catalog backups**, select a date,
and confirm **Restore catalog backup**. RBXport archives the current
catalogs before restoring the selected snapshot. Restore stops when a
catalog has a SQLite rollback journal. Finish device recovery in rekordbox
before retrying. Keep a separate copy of your audio and analysis files when
you need to recover the entire device.
If the device was removed during publication, reconnect it and use
**Recover interrupted device update** before trying the operation again.

### Device library backup and replacement

Open **Device library backup** under the device’s **General** tab. Choose
**Back up device library** to save its player catalogs, analysis, artwork
and supported player settings to RBXport’s local app data. RBXport keeps
the latest verified backup for each device. **Back up before ejecting in
RBXport** also runs the backup when you use RBXport’s eject command,
including eject after sync. Leave the device connected until eject
finishes. An empty device can eject without a backup. If backup of an
existing library fails, RBXport leaves the device connected and keeps
the previous backup.

To restore on a replacement device, use the original filesystem, select
the backup by device name and date, and confirm **Restore device library**.
Keep your original audio files available. If RBXport cannot find them at
their original paths, **Choose audio folder** can use a copy of the old
device’s folder structure. RBXport verifies the audio against the backup
and stops before publishing if files are missing or different.

### Device playlists

Right-click the device and choose **Find duplicate playlists** to list nonempty playlists in the same folder
with exactly the same name and track order. Choose the copies to remove
and keep at least one playlist in each group. Removal is available on
pre-7.3 devices when the two player catalogs agree.

Open a stick under **Devices** to see **All Tracks** and **Playlists**.
Open **Catalog diagnostics** to browse the physical Device Library and
OneLibrary catalogs individually.

Right-click the Playlists heading or a folder to create a playlist or folder
on the stick; right-click a playlist or folder to delete it. To rename one,
click it again once it is selected, as in rekordbox. Over the stick's
tracks, **Add To Playlist** lists that library's playlists, and inside a
playlist **Remove from Playlist** takes tracks out. Drag a playlist or folder
to move it or change its order. Drag tracks in the playlist's original
order to reorder them. A new playlist goes at
the top, as in rekordbox. When some of the tracks are already in the
playlist, rbxport asks first, as rekordbox does: **Add duplicates** puts them
on the end again, **Skip duplicates** adds only the others. The choice in
Preferences > Advanced > Playlists applies here too. When a playlist lists a track twice, selecting
either copy selects both, and Remove from Playlist takes both out (rekordbox
selects and removes each row on its own).

Edits on compatible media with both catalogs publish to both together.
Deleting a playlist leaves its tracks on the stick. Connected media that
requires catalog review opens for browsing. Close rekordbox and let any
current device operation finish before editing. Dropping collection tracks
onto a device playlist publishes any needed audio with the playlist change.

If that playlist is one you sync, later syncs keep the tracks you dropped for
as long as the playlist in your collection stays the same. Once you change it
there, the next sync rewrites the stick's copy from your collection. The
dropped tracks then leave the playlist but stay on the stick.

Dropping tracks does not accept other changes made on the stick. If a synced
playlist was renamed, reordered or trimmed there first, the next sync still
stops and reports it.

### Import a stick's playlist into the collection

Right-click a playlist on the stick and choose **Import Playlist** to copy it
into your collection, as rekordbox does. This is how a playlist made on a
player gets back to your library, such as a TAG LIST an XDJ-AZ saved as a
playlist. The new playlist goes at the end of the top level of your
playlists, with the stick's name and track order. If a playlist or folder
there already has that name, the new one is numbered (`Name (1)`,
`Name (2)`, ...) and a note says so. A track listed twice is imported twice.

A stick track is matched to the collection track at the same file, or to
the collection track it was exported from. What happens to a track your
collection does not have is set in **Preferences > Advanced > Browse >
When importing a playlist from a device**:

- **Copy missing tracks** (the default): its file is copied to
  `PioneerDJ/Imported from Device` in your Music folder, under
  `Contents/<Artist>/<Album>/`, added to your collection, and imported with
  the rest, as rekordbox does when you click OK. A file already there is
  never replaced: the copy gets a numbered name (`Track-1.mp3`). Each copy
  is checked against the stick's file before it is used. If the import
  fails, the copies it made are removed again. Importing the same playlist
  again uses the earlier copies instead of copying the files a second time.
- **Ask each import**: rekordbox's question, with how many files would be
  copied, their size and where they go. **Change…** picks another folder
  for the copies, as in rekordbox; OK is unavailable while that folder's
  drive has too little free space. OK copies, Cancel imports nothing.
- **Don't copy**: only tracks already matched to your collection are imported.
  Unmatched tracks are left out, and the note says how many. If none match,
  no playlist is created. This does not add playable references to files that
  exist only on the USB device.
- **Cancel when any track is missing**: nothing is imported, and the note
  says how many tracks are missing.

A copied track comes in with what the stick knows of it, as in rekordbox:
its BPM and key, its waveforms and beat grid (the stick's analysis files,
copied into your library), and its hot cues, memory cues and loops. Its
other details come from the file's tags. A track the stick never analysed
takes the stick's BPM and key only. Tracks already in your collection are
left as they are. When an EXT has no modern cue lists, first-copy import uses
legacy memory cues and hot cues A–C from DAT and D–P from EXT. An explicitly
empty modern cue list remains empty. The stick is only read.

## Music already on the device

As in rekordbox, a track whose file the library already keeps on the
destination device is not copied. The device databases name the file where it
is, and export writes only the databases and the track's analysis. A path
with a component the device cannot carry (a reserved character, or a name
ending in a dot or a space) is copied under `Contents/` instead, as rekordbox
does. Export never deletes or replaces such a file, including when the track
later leaves the selection or music cleanup is enabled.

On macOS and Linux, a later export can also repair missing preview registration
for loose tracks that RBXport previously analysed on the device, when its saved
record still identifies the same source file and unchanged analysis. Audio and
analysis bytes are preserved. Windows, rebound sources, and tracks without that
record are left unchanged by this repair.

## Delete music outside playlists

Off by default. When enabled, export removes RBXport-exported audio outside
all selected playlists, including previously exported individual tracks.
Owned-file cleanup is included in the recoverable export. Empty playlist selections
are refused; original library audio and unrelated device files are preserved.

## Maximum CDJ compatibility

Off by default. When enabled, incompatible mono/stereo audio, including FLAC
and ALAC, is converted to the selected output format:

| Format | Output |
| --- | --- |
| WAV (default) | PCM stereo at the source's resolution up to 24-bit / 48 kHz (16/44.1, 24/44.1, 16/48, 24/48 are kept); only a depth above 24 bits is reduced to 24, and a rate above 48 kHz is resampled to 48 kHz. Other rates become 44.1 kHz and depths of 16 bits or less stay 16. |
| AIFF | Big-endian PCM stereo with the same resolution rules as WAV; lossless with the same audio data. |
| MP3 | 320 kbps CBR, 44.1 kHz, stereo; smaller files with lossy compression. |

Compatible MP3 and integer PCM WAV/AIFF at 44.1 or 48 kHz are copied as-is.
An AIFF-C file that labels plain PCM with `in24`, `in32`, `FL32` or `FL64`
plays and analyzes, and is converted rather than copied.
Selecting MP3 does not recompress a compatible WAV or MP3. This targets older
USB-capable players; filesystem and model-specific library requirements
still apply. The [CDJ-350 specifications](https://www.pioneerdj.com/en/product/player/cdj-350/)
are one format reference, not proof of every player's compatibility.

## XDJ-700 shows “FORMAT USB” or freezes while browsing

On an XDJ-700 running firmware 1.15, check that the USB drive uses an MBR
partition table and that its FAT32 partition is type `0x0C` (FAT32 LBA).
A volume can appear as FAT32 on your computer while its MBR partition has
type `0x83` (Linux). The player showed “FORMAT USB” for that layout and
recognized the drive once it used the FAT32 partition type.

If the player recognizes the USB but freezes while browsing, try a fresh
export from a current RBXport build to a spare USB with the layout above.
Current exports align long text in Device Library track, artist, and album
records. Correcting that alignment restored browsing on previously exported
USB drives.

## Conversion and incremental sync

When playlists or export preferences change, Sync Manager updates each USB's
space bar with projected additional use and space left. The temporary-space
line describes space needed on the destination USB to keep the previous
export recoverable while new files are staged. Ordinary
tracks are copied from their source directly into that destination stage;
they do not make a second full-size copy on the computer's internal disk.
Converted tracks may use the app's internal cache for reuse across several
USBs. Completed cache files are reduced to 6 GiB before a conversion, and a
single conversion's internal staging file is limited to 2 GiB, for up to
8 GiB of managed internal cache files during export, plus small metadata
overhead. Interrupted conversion files are cleaned up at the next cache
prune. If the internal cache is
full or a converted file would exceed 2 GiB, conversion runs in the
destination stage instead. Conversion size estimates remain approximate
until a completed converted file is available.
An identical sync says “Already up to date”; a playlist-only edit leaves
unchanged audio, analysis, and artwork alone. Several sticks can share one
conversion while retaining independent progress and results.

Progress identifies checking, conversion, copying, database work, verification,
and saving. Stop works before publication; “Stop all exports” stops cancellable
jobs together. Saving must finish before eject. An interrupted export is
recovered on the next explicit operation. Do not unplug while saving.

If an older build left a journal after moving a track and reusing its old audio
path for another track, retry Sync with the same USB attached. RBXport checks
the saved receipts before restoring the previous export and continuing the sync. A retry can reuse unchanged audio from the restored
library. If the saved files cannot be verified, RBXport leaves the recovery
data on the USB and reports the failure.

If Sync Manager reports missing audio, **Display All Missing Files** stops
the sync and opens the [Missing File Manager](missing-files.md) for the
whole collection. Select the tracks you want to repair, then start the sync
again. **Keep available copies and sync** keeps usable audio already on
the USB and skips tracks without a usable copy.

If audio changed but its analysis did not,
re-analyse it before expecting current waveforms/cues. **Verify all files
(slower)** in Preferences › USB Export › Sync reads exported audio and analysis to detect changes that preserve
size and timestamps. The optional scan shows **Verifying all existing files**.
Ordinary sync uses inexpensive verified receipts and still verifies changed
files and databases before saving.

Conversion changes export copies, preserving source audio and analysis timing.
It updates device database/analysis paths and reuses unchanged conversions on
later syncs. Changing format replaces the previous exported copy.

Conversion errors retain usable older device copies or skip new failed tracks,
with warnings. Publication/storage failures preserve the previous generation
or leave a recovery journal. Surround audio is refused instead of
dropping channels; WAV and AIFF output beyond their 32-bit container limits is
refused.
The app uses Symphonia, Rubato, built-in PCM WAV/AIFF writing, and bundled LAME. Running
export does not require a separate FFmpeg installation.

## Code and tests

`crates/rbl-export/` owns export and publication, working with `rbl-pdb`,
`rbl-onelibrary`, `rbl-anlz`, and device integration. The format reference
explains the full file set and verification boundaries.

The stereo FLAC fixture contains generated 440 Hz left / 880 Hz right tones
at 96 kHz. Tests cover stereo, duration, resampling alignment, MP3 bitrate,
incremental reuse, format changes, source preservation, and failure before
publication. FFmpeg generated that fixture; tests do not require it.
Player behavior needs separate firmware/physical validation; see [Testing](../development/testing.md).

## Experimental XDJ-R1 support

Enable **XDJ-R1 support (experimental)** in Preferences > USB Export to add a legacy R1 library
alongside Device Library and OneLibrary. It defaults to off and applies to all
USB exports. Sync Manager's Sync preferences button opens the setting.
Unsupported R1 formats are reported and remain in the normal libraries;
Maximum CDJ compatibility can convert shared USB audio first. Foreign R1
libraries or pending device edits block sync to preserve their data. Initial
support exports only. Playback on an XDJ-R1 has not yet been verified;
device-edit import and physical compatibility remain
unverified. See [implementation and acceptance](../reference/xdj-r1.md).

## Custom jog-display image

In **Preferences → DJ System → General**, use **Import image file** to keep a
JPEG or PNG as the image source. **Image On-Jog Display** is below **Key
display format**. **Custom Image** becomes available after import. Deleting
the saved image resets the preference to **Artwork**. These controls change
only RBXport’s local preferences and image.

Select a connected drive under **Devices**, open its **General** tab, and use
**Copy from Preferences** or **Import image file** in **Image On-Jog Display**.
Select **CUSTOMIMAGE** to use the custom image or **ARTWORK** to use the loaded
track's cover. Copying or deleting an image does not change this mode.
**Delete image** removes only the selected drive's custom image.

Images are converted to a square JPEG, up to 800 × 800 pixels, with black
padding instead of cropping. JPEG/PNG sources are limited to 32 MiB and
4096 × 4096 pixels. Existing custom images remain through ordinary exports.
This workflow writes USB media; it does not send a custom image over LINK.
If an interrupted export is pending, retry **Sync** before changing the image.
