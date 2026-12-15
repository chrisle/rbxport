# Missing file recovery in RBXport and rekordbox

[User guide](../user/missing-files.md) · [Search folders](auto-relocate-search-folders.md) · [Undo](library-undo.md)

The [rekordbox 7.3.0 manual, pp. 23–24](https://cdn.rekordbox.com/files/20261125175011/rekordbox7.3.0_manual_EN.pdf#page=23)
describes setting search folders, displaying the missing files, repairing a
selection and reviewing what remains. The [Track menu, p. 257](https://cdn.rekordbox.com/files/20261125175011/rekordbox7.3.0_manual_EN.pdf#page=257)
also offers repair from the browser.

[OBS] The detailed reference is the 7.2.19 macOS static audit of
`MissingFileTable::relocateSelectedFiles`, supplemented by the 7.2.14
Windows UI observations and 7.2.11 macOS static checks. These establish
different things. A menu observed on Windows does not establish what a
Windows writer saves. The earlier #454 assessment predates the changes
below. The former UI hold in #415 and #487 is historical.

## Behavior and test coverage

| Issue | RBXport behavior | Regression checks |
| --- | --- | --- |
| #1340 | A scan owns its ordered rows and library identity. Manager actions freeze selected IDs before confirmation. Browser repairs freeze missing members before the chooser or job queue. A restored file, superseded scan or changed link cannot be silently overwritten. Delete removes selected collection entries and playlist memberships in a single undoable edit. | `src-tauri/src/relocate/scan_tests.rs` covers disconnection between scan and action, restored files, replacement libraries, failed deletion and Undo/Redo. |
| #1341 | Picker, same-location and Auto use path spelling and physical identity. Component boundaries, accents and punctuation matter. A match owned by another track stays with its owner. Auto reports up to 1,000 paths. | `repair_tests.rs` and `crates/rbl-db/tests/writes.rs` cover A-B versus AB, repeated Intro files, aliases, hard links, stale owners and Undo. |
| #1342 | The manager starts with all rows selected. Ranges span unloaded pages. Sorting keeps selected positions. Completing a repair attempt clears the selection before showing the remaining rows. | `e2e/missing-files.spec.ts` selects 1–250 of 286 and checks all three actions in Chromium and WebKit. |
| #1343 | The manager and browser use the current local copy of an eligible collection or video entry. A directory is missing audio. Streams, remote-only downloads and inconclusive permission errors are excluded. An offline drive can be repaired. Delete stops the whole selection if it detects a disconnected drive. | Scan tests include a cloud copy changing without a reload, startup cache, a folder with an audio extension, access denial and a protected library. |
| #1344 | All modes share a transaction and preserve the stored filename, playlist identity and cue data. See the write rules below. | An APFS fixture renames a file, disables every folder, recovers by ID and finds the original name again on a second move. Writer tests cover drive mapping and all three analysis siblings. |
| #1345 | Local service paths and originals are resolved together. The writer reads back the stored link and verifies the chosen file's identity. The user is told about unverifiable links. | Disposable Dropbox and Google Drive roots, absent providers, other-device originals, cloud fallback, reload and Undo/Redo. |
| #1346 | Both batch searches show a cancellable window after five seconds. Cancellation keeps completed matches in one undoable edit. Skipped locations and unsearched tracks are reported separately. | Rust tests exercise the progress event and cancellation ID, deep search, resume, cycles and a 260-track move. `e2e/relocation-search.spec.ts` covers Cancel, Escape and a new run. |
| #1347 | The short browser menu requires all selected rows to be missing. Track menu repair is available with any missing member of an eligible selection. The manager has its own menu, keyboard commands, empty result and protection checks. | Browser tests include uncached rows, mixed selections, hidden Attribute, restored files and the export handoff. |
| #1348 | Preferences exposes the standard roots and an ordered list of custom folders. | A separate preferences window changes search priority, disables Music, reopens the settings, removes a root and resets the toggles. |

## Search order

[OBS] Auto checks the stored file ID on the original volume first. The
macOS implementation uses APFS/HFS+ and Windows uses `OpenFileById`.
Results in the trash or recycle bin and unsupported ID-match extensions
are rejected. The folder fallback looks for an exact, case-sensitive
`FileNameL` in the last successful folder of this run, specified folders,
Music, Movies or Videos, and Desktop, in that order. Search ends on the first
match, including when that match is already in the collection. There is
no audio fingerprint or artist comparison.

RBXport checks ownership before giving a match’s parent folder priority.
A hard link to a file already in the collection cannot redirect the next
search. If a match fails during the write, any later match that depended
on that folder stays unresolved for another run.

RBXport resumes each configured directory walk where it stopped, retaining
only requested names. It includes hidden entries and follows directory links
with cycle detection. The old shared two-million-entry cutoff is gone.
[ASSUME] The native directory iterator follows links in the same way.
Exact traversal order within a folder depends on the filesystem.

[OBS] Manual **Relocate** uses a file chooser. The follow-up offer strips
matching trailing folders from the old and new locations. The batch tries
the stored filename directly under the new root and then a case-insensitive
substitution in the old path. It never recursively searches the library.
Each accepted picker change and the following batch have separate Undo
entries. The batch found count excludes the initial pick.

## Write rules and limits

- [OBS] `FileNameL` stays unchanged, including for a rename. The common
  writer updates the file number, stored folder, local USN, timestamp and
  sync status. An existing nonzero USN produces status 257, otherwise 0.
  A changed basename updates the PPTH filename in existing DAT, EXT and
  2EX analysis files. Directory-only moves preserve analysis bytes. Undo
  and Redo check current ownership and restore the matching analysis data.
- [OBS] With distinct database drive prefixes, the 7.2.11 macOS
  `modifyContentFilePath` branch translates a current-prefix match to the
  base prefix and clears `ContentLink` bit `0x80`. A base-only match sets
  the bit to bypass translation on read. Other paths clear it. Unrelated
  bits are retained. [ASSUME] Windows uses the same direction.
- [OBS] Cloud sharing uses a separate bit, `0x400000`. Configured local
  roots, sync settings and device ownership govern local transitions.
  Both repair and removal recheck the provider link and the device's
  download record inside the transaction.
  A verified local original can be repaired while preserving an unavailable
  service's remote link. Other devices' originals are preserved. Desktop
  Google Drive files may trigger one reminder per run. The notice uses
  local settings. RBXport does not establish a provider login, upload
  content or issue remote share or unshare requests.
- RBXport also gives a result summary, distinguishes incomplete searches,
  checks physical aliases and refuses unsafe removal. The recovered Auto
  UI reports duplicate destinations without a general count.
- [UNKNOWN] Live authenticated cloud propagation, Windows NTFS behavior
  on a real volume, and a direct comparison against the 7.3 executable
  are unverified. Reported write failures roll back analysis edits.
  SQL and separate analysis files cannot be committed atomically across
  abrupt power loss. Tests use temporary libraries and browser mocks.
  They do not exercise installed user libraries, player firmware or USB
  hardware.

## Reproduce locally

Run the focused checks from the repository root. The browser tests use the
mock backend. The Rust tests create disposable libraries.

```sh
RB_LITE_TEST=1 cargo test -p rbxport --lib relocate
RB_LITE_TEST=1 cargo test -p rbxport --test commands relocate
RB_LITE_TEST=1 cargo test -p rbl-db --test writes
pnpm exec playwright test e2e/missing-files.spec.ts e2e/relocation-search.spec.ts e2e/missing-export-repair.spec.ts
```
