# Find missing tracks

[Documentation](../README.md)

An orange **!** means RBXport couldn’t find the audio at the track’s saved
location. It appears in **Attribute** if that column is visible, or beside
the title or artwork otherwise. Relocating a track connects its existing
library entry to the file you choose. Your playlists, cues and beat grid
stay with that entry. The audio file stays where it is.

**Reconnect your music drive first.** If many tracks disappeared at once,
check the drive name or letter, network connection and folder permissions.
If the files return at their original paths, select a track to recheck it
or scan the collection again. No repair is needed for those files.

## Choose what to repair

Open **File → Display All Missing Files**. If the scan finds nothing, the
manager says **All files exist.** Otherwise, the count shows how many tracks
are missing from the collection. **Every row is selected when the list opens.**

- To repair a group, sort by **location** first, then click the first row and
  Shift-click the last. Sorting keeps row positions selected, so check the
  selection again if you change the sort order.
- Use Command-click on macOS or Ctrl-click on Windows and Linux to toggle a
  row. Command+A or Ctrl+A selects all rows. Clicking empty space clears the
  selection.
- For one track, right-click it in the browser and choose **Relocate** or
  **Auto Relocate**. If the selection includes both present and missing files,
  use the **Track** menu instead. Only missing files are eligible for repair.

Scanning works with Library Protection on. To save repairs, quit rekordbox
and its agent, [back up the library](backups.md), and turn off **Protect
library edit.** under **Preferences → Advanced → Browse → Library Protection**.

## A folder moved and its layout stayed the same

Select the missing tracks and choose **Relocate**. Pick the first track’s
audio file at its new location. When RBXport offers to find the others using
that location, choose **Yes**. For example, if you moved a DJ library from
one drive to another and kept its artist and album folders, one choice can
repair tracks in several albums.

Choose **No** to pick the next file yourself. This is useful when names
changed or two versions share a filename. Cancelling the file chooser ends
the run and keeps earlier repairs.

## Search a drive or several folders

1. Open **Preferences → Advanced → Database → Auto Relocate Search Folders**.
2. Enable **Specified user folders** and click **Add**. Choose the folder
   containing your music. RBXport also searches its subfolders. Repeat for
   other folders. New folders go to the top of the list. **Del** removes
   the displayed folder from the search list and leaves its contents alone.
3. Choose whether to include **Music**, **Movies** (or **Video**) and
   **Desktop**. All three start enabled. Turning off **Specified user
   folders** keeps your saved list for later.
4. Open the Missing File Manager, select the tracks and click **Auto Relocate**.

RBXport first tries the saved file identifier where supported. It then tries
the last successful folder in this run, your specified folders in list order
and the enabled standard folders. The folder search uses the **first exact
filename match**, including case. If different versions have identical
filenames, narrow the search folders or use **Relocate** to choose the right
one. A file already assigned to another track can’t be used again.

For a long batch search, **Cancel** stops further searching and keeps the
repairs already made. Check any folders RBXport couldn’t read before retrying.
After a repair attempt, the manager updates the count and clears the selection.
Select the remaining rows you want to try again.

## Cloud files and renamed tracks

The manager checks local files. It leaves streaming tracks and remote-only
downloads out of the list. If RBXport can’t verify a cloud location, it
leaves that link unchanged. Make the track available locally and try again.
When RBXport prompts you about Google Drive, use rekordbox to upload the
tracks for other devices.

If you renamed a file, a saved file identifier may still locate it on the
same drive. Folder searches continue to use the original library filename.
Use **Relocate** to pick the renamed file if Auto Relocate misses it.

## Remove entries or undo a change

Use **Delete** only if you want to remove the selected tracks from the
collection and its playlists. This leaves the audio files alone. The button
and the Delete or Backspace key ask for confirmation. Command+Delete on
macOS or Ctrl+Delete on Windows and Linux skips that question.
If RBXport detects a disconnected drive in the selection, it stops the
whole removal. Reconnect the drive or exclude those entries before retrying.

Close the manager with **OK**, then use **Edit → Undo** to reverse a repair
or manager removal. Picking a file and finding the others are separate edits,
so you may need Undo more than once. Undoing a relocation restores the
previous path, which may still be missing.
