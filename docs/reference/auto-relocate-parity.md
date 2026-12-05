# Auto Relocate parity with the rekordbox audit (#454)

Audit: alphatheta-docs `platform/rekordbox-auto-relocate.md` @ `bd41ac35`
(static analysis of rekordbox 7.2.19 macOS arm64, view-only 7.2.14 Windows).
Auto Relocate stays hidden from the UI (#415, no-unhide decision stands); only
backend and data behaviour is covered here. Physical device and firmware
coverage is UNKNOWN: nothing below was observed on hardware.

| Audit item | State |
|---|---|
| `FileNameL` untouched by manual Relocate | Fixed (#765). |
| ANLZ `PPTH` rewrite in `.DAT`/`.EXT`/`.2EX`, `FolderPath` form | Fixed (#1255). |
| `rb_data_status = case when usn != 0 then 257 else 0 end` | Fixed (#1298). |
| Windows file-ID lookup (`OpenFileById`) | Fixed (#433, `volfs::path_of`). |
| Search Cancel keeps what was found | Fixed here: `Walks::with_cancel`, `plan` returns `cancelled`, command `cancel_auto_relocate`. No UI is wired. |
| Search bound | Deliberate difference: rekordbox has none. rbx keeps `MAX_ENTRIES` so a search folder that is a disk root cannot run unbounded; Cancel now exists too. |
| End-of-run report | Deliberate difference, hidden UI: the report DTO carries found/unresolved counts rekordbox does not show. Revisit with #415. |
| `ContentLink` bit `0x80` | Deliberate difference: rbx preserves `ContentLink` unchanged on relocate and never writes the bit. See [Deliberate difference](#contentlink-0x80-deliberate-difference). [UNKNOWN] set/clear direction and Windows value. |
| Cloud share state (`shareOnCloud` / `updateSharedOnCloudState`) | Not implemented, infeasible: rekordbox calls `updateSharedOnCloudState` when the new path leaves a cloud service's root, and otherwise stores a service-relative path. Both need the live Dropbox / Google Drive service state (service root, share status), which rbx does not hold. Cloud-shared rows keep their existing path policy. |
| Track kinds (browse type 1 and 6) | Equivalent: rbx relocates only live `djmdContent` rows, which are collection and video tracks. |
| Missing scan writes nothing | Already true: `relocate::scan` reads the in-memory index (`is_missing`) and has no writer. |
| Preferences pane: Music/Movies/Desktop/User toggles | Backend matches. `advanced.relocateMusic/Video/Desktop/UserFolders` default `true/true/true/false` (audit `AutoRelocateSelect{Music,Movie,Desktop,User}Folder` = 1/1/1/0); pinned by `preferences.test.ts`. `search_roots` walks user folders (only when ticked and existing), then Music, Movies/Videos, Desktop, as rekordbox does. |
| Preferences pane: folder list storage | Deliberate difference: rbx stores `advanced.relocateFolders` as a JSON array, not one `;`-joined `AutoRelocateSearchPaths` string, so a folder name containing `;` stays one folder (rekordbox splits it [hypothesis]). Folders listed twice are walked once (`search_roots`); rekordbox does not de-duplicate. Add-at-top and case-sensitive Del are pane behaviour, not implemented (no pane). |
| Preferences pane: reset | No reset exists in rbx (no pane). The audit's `reset()` restores the four toggles and keeps the folder list; the stored state is independent per key, so that behaviour holds by construction (test in `preferences.test.ts`). |
| Preferences pane: UI and labels | Not built; gated by #415 (Auto Relocate stays hidden). When built: label the second box "Movies" on macOS and "Video" on Windows (audit: constructor sets "Video", macOS `lookAndFeelChanged` replaces it; Windows 7.2.14 shows "Video"). Code names it `video`. Physical device and firmware coverage UNKNOWN. |

## ContentLink 0x80 deliberate difference

Decision: RBXport preserves `djmdContent.ContentLink` unchanged on every
relocate (manual, by location and Auto Relocate). rekordbox rewrites bit `0x80`
when it changes; rbx does not, and no code path sets or clears it.

Why not guess:

- The direction (set vs clear when a path moves onto the mapped drive) and the
  Windows value are not established by any available evidence (see below). The
  bit is also contradictory with how rbx reads it today.
- `0x80` is part of `SPECIAL_PATH_LINKS` (`crates/rbl-db/src/write.rs`), so rows
  carrying it are excluded from the ordinary base-drive path namespace: they are
  skipped by the ordinary-row filter in relocate's stored-path handling, by
  import path matching and by the held-folder lookup. Writing the bit wrongly
  would move an ordinary row out of that namespace (or return an exempt row into
  it), so its `FolderPath` could be rewritten or matched under the wrong
  contract, corrupting mapped-drive rows.
- Preserving the stored value keeps each row in whichever namespace rekordbox
  last placed it. The cost is that rbx may leave a bit stale after a relocate
  across the mapped drive that rekordbox would have flipped.

Unaffected: the `CLOUD_SHARED` bit (`0x400000`), other `ContentLink` bits, the
`rb_data_status` transition, the #415 decision to keep Auto Relocate hidden
(no UI change here).

Coverage: physical device, firmware and native Windows/macOS rekordbox
observation are UNKNOWN. Nothing here claims physical compatibility.

## ContentLink 0x80 research

Audit statement (`platform/rekordbox-auto-relocate.md`, "Columns written"):
`ContentLink` is "written only when its `0x80` bit (path is on the mapped
database drive) changes". The parenthesis names the bit's meaning; it does not
say whether rekordbox sets or clears it, which drive ("base" or "current") is
meant, or what the Windows value is. rbx today treats a row with the bit as
exempt from the base-drive namespace (`SPECIAL_PATH_LINKS`), which is hard to
reconcile with "on the mapped drive". A wrong write would corrupt a row, so
nothing is written.

Attempts (2026-12-04):

| Avenue | Target | Finding |
|---|---|---|
| source_code | `crates/rbl-db/src/write.rs` `Writer::relocate`, `write_link`, `SPECIAL_PATH_LINKS`, `track_path::CLOUD_SHARED` | `0x80` is only read, as an exemption; no code sets it. `CLOUD_SHARED` is `0x400000`, a different bit. |
| docs | alphatheta-docs `platform/rekordbox-auto-relocate.md` lines 596-640; grep `0x80`, `database drive`, `replaceDrivePath` over `platform/*.md` | One parenthetical gloss; no set/clear direction, no drive definition, no value. No other platform doc mentions the bit. |
| issue_discussion | `gh issue view 454 --comments`, grep `0x80`, `contentlink`, `mapped drive` | No comment states a direction or value. |
| tests_fixtures | `crates/rbl-db/tests/writes.rs` ~1351-1370, `rbl-db/src/fixture.rs`, `find /srv/team-projects -name master.db` | The existing test sets `0x80` when a drive mapping exists, but that is the test author's assumption, not an observation. No real library or fixture row carries an observed `0x80`. |
| firmware_references | alphatheta-docs `devices/*/decompiled/music_library/CloudSqliteTrack*.c`, `platform/rekordbox-onelibrary-reference.md`, `collation-constants.json` | Device code only lists the `ContentLink` column name; no `0x80` semantics. |
| emulator | ATEMU and the device mapping `rbl_core::device_content_link` | The device mapping keeps `0xc1600` and drops `0x80`, so no device path exercises it. ATEMU does not model desktop relocation. |
| platform_evidence | 7.2.14 Windows view-only observation in the audit; `crates/rbl-db/examples/new_content.rs` survey of 645 rekordbox-made rows | Windows was view-only, no relocate was run. The survey records one constant `ContentLink` on 643 of 645 rows, without noting `0x80`. |

No best-effort implementation is feasible without guessing. Physical device
and firmware coverage is UNKNOWN.

Observation needed to resume: in rekordbox (macOS and Windows), with a
database drive mapping set, relocate one track from off the mapped drive onto
it and another from on to off, on disposable library copies, then diff
`djmdContent.ContentLink` before and after.
