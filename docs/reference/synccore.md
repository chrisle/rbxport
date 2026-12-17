# SyncCore (`exportSyncCore.db`)

[Documentation](../README.md) · [USB export format](usb-export-db.md) · [USB export pipeline](usb-export-pipeline.md)

SyncCore is the third catalog rekordbox 7.3 keeps on a USB device. It holds the
state rekordbox last saw Device Library and OneLibrary agree on, and rekordbox
uses it as the merge baseline between the two player formats. This reference
covers the file, rekordbox's behavior around it, and how RBXport reads,
writes, backs up and restores it. The evidence record is in the
[rekordbox 7.3 parity plan](../plans/rekordbox-7.3-parity.md).

| Label | Meaning |
| --- | --- |
| **[OBS, rekordbox]** | Observed with rekordbox for Mac 7.3.0.0379 on a physical FAT32 stick |
| **[OBS, emulator]** | Observed with CDJ-3000 3.20 or XDJ-AZ 1.30 firmware in an emulator against a disk image. No physical player has been tested. |
| **[OBS, fixture]** | RBXport code run on generated catalogs or on copies of vendor-written catalogs |
| **[OBS, device]** | RBXport code run against a physical 7.3 stick that rekordbox did not write during the run |
| **[OBS, static]** | Disassembly of the rekordbox 7.3.0.0379 arm64 binary |
| **[SOURCE]** | Current RBXport source |
| **[DOC]** | AlphaTheta documentation |
| **[ASSUME]**, **[UNKNOWN]** | Working assumption with its reasoning, or not established |

Observed outcomes describe the cases run. Generalized rules are marked **[ASSUME]**.

## 1. File, format and versions

**Path.** `<volume>/PIONEER/rekordbox/exportSyncCore.db`, or under `.PIONEER/rekordbox/` on a hidden-root stick. A SyncCore file alone counts as an existing library when RBXport picks the export root **[SOURCE]** ([`export_root_name_with`](../../crates/rbl-export/src/lib.rs), [Root selection](usb-export-db.md#root-selection)).

**Format.** SQLCipher 4 with the same cipher parameters, key and table layout as `exportLibrary.db` **[OBS, rekordbox]** ([`rbl_onelibrary::sync_core`](../../crates/rbl-onelibrary/src/sync_core.rs)). After a clean quit its rows matched OneLibrary's **[OBS, rekordbox]**. The open sequence is in the [OneLibrary format section](usb-export-db.md#6-exportlibrarydb--the-onelibrary-database). This reference does not record the key.

**Catalog family.** RBXport inventories, digests, backs up and restores these files as a unit **[SOURCE]** (`FILES` in [`catalogs.rs`](../../crates/rbl-export/src/catalogs.rs)):

| File | Role |
| --- | --- |
| `export.pdb`, `exportExt.pdb` | Device Library and its My Tags, read and written by legacy players |
| `playlists3.sync`, `playlists3Plus.sync` | Sync Manager selection records |
| `exportLibrary.db` with `-wal`, `-shm`, `-journal` | OneLibrary, read and written by OneLibrary players |
| `exportSyncCore.db` with `-wal`, `-shm`, `-journal` | SyncCore |

Migration also creates `DEVSETTING.DAT` and `PIONEER/extracted` **[OBS, rekordbox]**. Their role in the merge is **[UNKNOWN]**.

**Relationship to the player formats.** rekordbox reconciles Device Library and OneLibrary against SyncCore when it connects to the stick **[OBS, rekordbox]** **[DOC]** ([sync announcement](https://rekordbox.com/en/2026/12/important-notice-rekordbox-ver-7-3-0-automatically-sync-the-libraries-on-your-usb-storage-devices/), [device update FAQ](https://rekordbox.com/en/support/faq/onelibrary-7/#faq-q700047)). This is separate from Sync Manager, which exports ticked Collection playlists to both player catalogs and `playlists3*.sync` **[DOC]** ([manual p. 52](https://cdn.rekordbox.com/files/20261125175011/rekordbox7.3.0_manual_EN.pdf#page=52), [Sync records](usb-export-db.md#10-sync-records)). CDJ-3000 3.20 wrote only `export.pdb`, `exportExt.pdb`, `RBFLTR.DAT` and analysis files. XDJ-AZ 1.30 wrote only `exportLibrary.db` and `RBFLTR.DAT`. Neither changed SyncCore, and XDJ-AZ 1.30 browsed and loaded tracks with SyncCore present **[OBS, emulator]**. Whether any firmware reads SyncCore is **[UNKNOWN]**.

**Merge domains.** The binary calls 7.3 merge routines for tracks, playlists, history, Hot Cue Banks, images, My Tag, sort, category, color, recommendations and device properties **[OBS, static]**. Live merge rules are known only for the cases in [section 4](#4-merge-outcomes).

### `property` row and `dbVersion`

| Layout | Columns | Written by |
| --- | --- | --- |
| Canonical | `deviceName`, `dbVersion`, `numberOfContents`, `createdDate`, `backGroundColorType`, `myTagMasterDBID` | rekordbox 7.2.19, and RBXport on a fresh stick |
| Extended | Canonical plus `appName`, `appVersion` | rekordbox 7.3, for OneLibrary and SyncCore |

| `dbVersion` | Where | Behavior |
| --- | --- | --- |
| `10000` | OneLibrary from rekordbox 7.2.19 and RBXport's canonical layout | Accepted **[SOURCE]** ([`build.rs`](../../crates/rbl-onelibrary/src/build.rs)) |
| `1000` | OneLibrary and SyncCore after 7.3 migration, and older RBXport output | Migration changes OneLibrary from `10000` to `1000` **[OBS, rekordbox]**. RBXport restores `1000` on a recognized Extended layout **[SOURCE]**. |
| Any other value (tested with `9999` in SyncCore) | Unsupported | rekordbox did not re-migrate, merged normally and set SyncCore back to `1000` **[OBS, rekordbox]**. RBXport's schema guard fails and the stick reports `Unreadable` **[SOURCE, OBS fixture]** (`validate_one_schema` in [`snapshot.rs`](../../crates/rbl-export/src/snapshot.rs)). |

RBXport's schema guard accepts both layouts and reports any other as a schema difference **[SOURCE]** ([`PropertyLayout`](../../crates/rbl-onelibrary/src/lib.rs)). It marks a catalog `recognized_73` only when `dbVersion=1000`, `appName=rekordbox` and `appVersion=70300` appear together, because `1000` alone also matches older RBXport output (`read_sqlite` in [`catalogs.rs`](../../crates/rbl-export/src/catalogs.rs)). The marker enables recording-based matching, renumbered playlist matching and the review payloads. It authorizes no write. A future `appVersion` reads as unrecognized and still inspects with ID-sensitive comparisons **[SOURCE]**.

Migration sets `myTagMasterDBID` to the Collection owner and copies the Collection's My Tag definitions without assignments. It also turns RBXport's `NULL` and `titleForSearch` values into `""` or `0`, which RBXport inspection does not count as differences **[OBS, rekordbox]**.

## 2. WAL, SHM and reads

| Catalog | rekordbox 7.3 | RBXport |
| --- | --- | --- |
| OneLibrary | Switches to WAL at migration, on every merge and on attach **[OBS, rekordbox]** | Rebuilds with `journal_mode=DELETE`, `synchronous=EXTRA` and removes inherited `-wal` and `-shm` in the same publication **[SOURCE]**. rekordbox accepts this **[OBS, rekordbox]**. |
| SyncCore | WAL **[OBS, rekordbox]** | Keeps rekordbox's journal mode and checkpoints with `wal_checkpoint(TRUNCATE)` before publishing **[SOURCE]** |

- Committed SyncCore data can live only in the WAL. A vendor main file that passed `quick_check` held one track and one playlist, and with its WAL it held three tracks and two playlists **[OBS, fixture]**. Structural checks on the main file alone miss this.
- After the first quit following migration, SyncCore kept a WAL and SHM. Both SQLite WALs were checkpointed by the end of the next launch cycle **[OBS, rekordbox]**.
- RBXport reads OneLibrary and SyncCore through a private copy for inspection, verification, export planning, the history baseline and SyncCore staging. It records the revisions of the main file, `-wal` and `-journal`, copies them without SHM, refuses if any changed during the copy, and opens the copy read-only (`open_catalog_copy` in [`snapshot.rs`](../../crates/rbl-export/src/snapshot.rs)) **[SOURCE]**. Reads never create or rewrite sidecars on the device.
- A `-journal` beside either SQLite catalog marks an open writer. Inspection reports `Busy`. Export refuses before staging, during staging and at publication. Recovery and restore wait for it to clear **[SOURCE, OBS fixture]**.
- A `-wal` or `-journal` without its main file reports `Unreadable` **[SOURCE]**.
- Export signatures cover SyncCore's main file and non-empty WAL and skip SHM (`database_signatures` in [`incremental.rs`](../../crates/rbl-export/src/incremental.rs)). A WAL-only commit to SyncCore during publication made the export refuse and preserved the external commit **[OBS, fixture]**. A checkpoint of an already observed OneLibrary WAL still permits publication **[SOURCE, OBS fixture]**.
- A device settings save records SyncCore and its WAL as inputs, writes neither, and refuses if they change before publication **[SOURCE]** ([`settings.rs`](../../crates/rbl-devices/src/settings.rs)).

## 3. Creation, reconciliation and baselines

All entries are **[OBS, rekordbox]** unless marked.

**Creation.** rekordbox creates SyncCore when it migrates a device with existing player catalogs. Migration can run automatically during startup with the device attached. It first saves `export.pdb`, `exportExt.pdb` and `exportLibrary.db` to `DeviceLibBackupPreMerge/<timestamp>_<id>/` in rekordbox's application support folder. The vendor documents a review of same-name playlist conflicts, deferred export until the update completes, and reconnect or restore after an interrupted update **[DOC]** ([device update](https://rekordbox.com/en/support/faq/onelibrary-7/#faq-q700047), [deferred export](https://rekordbox.com/en/support/faq/onelibrary-7/#faq-102631), [recovery](https://rekordbox.com/en/support/faq/onelibrary-7/#faq-q700071)). RBXport never creates SyncCore, and library initialization refuses beside an existing SyncCore or SyncCore WAL **[SOURCE, OBS fixture]**.

**Reconciliation.** On a migrated stick rekordbox merges pending changes when the device's Playlists node is expanded. With the node collapsed the stick stayed pending through quit and relaunch. A stick mounted while rekordbox ran was untouched until mounted and then behaved like one present at launch. Launches with no pending changes left the decoded contents of all three catalogs unchanged and rewrote both PDB files. A read-only stick did not appear under Devices and nothing changed.

**Baseline states.**

| SyncCore state | rekordbox result |
| --- | --- |
| Absent (main file, WAL and SHM removed) | Re-ran first-time migration, wrote a new pre-merge backup, rebuilt SyncCore and kept both versions of a one-sided rename |
| Stale (an older SyncCore from the same stick) | Items deleted since stayed deleted. A playlist added after that baseline came back twice, as `Name` and `Name (1)`. |
| SyncCore from another stick exported from the same Collection | No migration. Each playlist absent from that SyncCore came back with a `(1)` copy. |
| Missing a playlist or history session both player catalogs hold | Treated as two independent additions. Both kept (see [section 4](#4-merge-outcomes)). |
| Changed `myTagMasterDBID` | Merged with no visible change and reset SyncCore's owner to the player catalogs' value |
| `dbVersion` set to `9999` | Merged normally and restored `1000` |
| From a different computer's Collection | **[UNKNOWN]** |

## 4. Merge outcomes

Edits were written to one or both player catalogs of an in-sync stick, then rekordbox merged. Conflict outcomes were the same in both write orders. Every stick inspected in sync afterwards and stayed unchanged through a second rekordbox pass **[OBS, rekordbox]**.

| Case | Result in all three catalogs |
| --- | --- |
| One-sided in either catalog: new playlist, rename, reorder, delete, move into a folder, append | Propagated without duplicates |
| Matching rename on both sides | Kept |
| Different renames | OneLibrary's name |
| Same-name additions on both sides, absent from SyncCore | Both kept. OneLibrary's keeps the name and Device Library's takes the next free suffix. |
| Mixed edits to one playlist (Device Library rename, OneLibrary reorder) | OneLibrary's order with the old name. The rename is lost. |
| Delete against edit | Deleted |
| Appends to one playlist on both sides | Both appends, OneLibrary's first |
| Edit reverted before reconnect | Unchanged |
| Track rating on both sides | OneLibrary's rating |
| Track rating on one side | Propagated |
| RBXport export of a new playlist with SyncCore left behind | Duplicate `Name` and `Name (1)` with identical contents, kept in all three catalogs |
| RBXport append to an existing playlist with SyncCore left behind | Converged without a duplicate |
| RBXport export that advanced SyncCore's playlist tables (additions, renames, deletes, reorders, folder moves, occurrence removal) | Accepted as written with no duplicates |

**[ASSUME]** rekordbox treats any row both player catalogs hold and SyncCore lacks as two independent additions. This is observed for playlists and history sessions only. RBXport implements none of these precedence rules. It reports such sticks as pending and leaves them to rekordbox **[SOURCE]**.

**History.** Player sessions were written by emulated firmware **[OBS, emulator]** and merged by rekordbox **[OBS, rekordbox]**.

| Case | Result |
| --- | --- |
| Session in one player catalog, rekordbox alone | One session in all catalogs with `sequenceNo` 0 |
| Session mirrored by an RBXport export without advancing SyncCore history | Two sessions, `HISTORY 001` and `HISTORY 001 (1)` |
| Session mirrored with SyncCore history advanced | One session |
| Play appended to an agreed session, rekordbox alone | One session with both plays |
| Same append, RBXport export using SyncCore as the history baseline | One session with both plays |
| Same append, earlier RBXport export after rekordbox invalidated the receipt and left it without a usable baseline | Three sessions |

**Player metadata.** Firmware writes are **[OBS, emulator]** and rekordbox results are **[OBS, rekordbox]**.

| Change | Firmware wrote | rekordbox alone | RBXport export first |
| --- | --- | --- | --- |
| XDJ-AZ 1.30 rating | OneLibrary only (`rating`, `hasModified=1`) | Carried to `export.pdb` and SyncCore | Export refused ("OneLibrary: '…' changed on the USB. Import its changes before syncing.") with catalogs unchanged |
| CDJ-3000 3.20 memory cue, memory loop, Grid Adjust | Analysis files and both PDBs | Kept in the analysis files with no cue row in either SQLite catalog. In sync. | Replaced by the library's analysis. rekordbox then changed nothing. |

After rekordbox merges a player rating, the next RBXport export refuses with "Device Library: '…' changed on the USB" until the change is imported, which needs Library Protection off **[SOURCE, OBS rekordbox]**.

## 5. RBXport inspection and write gates

[`catalogs::inspect`](../../crates/rbl-export/src/catalogs.rs) is read-only and never recovers or publishes **[SOURCE]**. The Devices panel and Sync Manager show its status.

| `CatalogState` | When |
| --- | --- |
| `Empty` | No player catalog |
| `BeforeSyncCore` | Player catalogs present, no SyncCore |
| `InSync` | SyncCore present, no differences |
| `PendingDifferences` | Any difference below |
| `Unreadable` | Read or schema failure, a sidecar without its main file, or a catalog with no library data |
| `Busy` | A publication or rollback journal exists, or files or the volume changed during the read |

Differences are `MissingPlayerCatalog`, `PlayerTracks`, `PlayerPlaylists`, `PlayerHistory`, `PlayerMyTagOwner`, and SyncCore against OneLibrary for `SyncCoreTracks`, `SyncCorePlaylists`, `SyncCoreHistory`, `SyncCoreCues`, `SyncCoreHotCueBanks`, `SyncCoreMyTags`, `SyncCoreRecommendations`, `SyncCoreArtwork` and `SyncCoreSettings`. Each catalog numbers its own rows, so comparison runs through identity domains. A track pairs when both paths resolve to the same audio file and the Collection identity (`masterDbId`, `masterContentId`) agrees. Playlists match by paired folder, name and ordered occurrences. History matches by session name, folder flag, sequence, ordered recordings and play positions. Other domains match through the recording map **[SOURCE]**. Independently renumbered catalogs stayed in sync, and a one-sided change in each domain produced its difference **[OBS, fixture]**. On a recognized layout, review payloads classify playlist edits (`playlist_changes`), name conflicting track fields (`track_changes`, up to 200 rows) and propose root playlist renames (`proposed_renames`) on the **[ASSUME]** that SyncCore holds the prior shared name.

| Operation | SyncCore behavior **[SOURCE]** |
| --- | --- |
| Export and Sync Manager sync | May replace `playlist`, `playlist_content`, `history` and `history_content` under the gates below. Every other table and row is preserved. No byte-level stability promise for the main file. |
| Coordinated device playlist edit, logical tree edit | Refused with SyncCore present or OneLibrary `appVersion` ≥ `70300` ("This device requires catalog reconciliation before its playlists can be changed.") |
| Duplicate playlist removal | Refused ("Duplicate removal is unavailable for this rekordbox 7.3 device.") |
| First-connection migration review | `BeforeSyncCore` only |
| Player rating redistribution | Off. Player ratings take the conflict path. |
| Device settings save, library initialization | Never write SyncCore |

The ownership guard refused to sync a stick owned by another master library **[OBS, rekordbox]**.

**Write gates.** [`sync_core_write::stage`](../../crates/rbl-export/src/sync_core_write.rs) runs after the staged OneLibrary is written and advances SyncCore only when the device has SyncCore, inspection reports `InSync` or only `PlayerHistory` and `SyncCoreHistory` differences, and SyncCore's playlist rows equal the device OneLibrary's. With history pending the export must also advance history or nothing advances **[SOURCE]**.

- **Playlist tables** advance when the staged rows differ, columns match, every added or removed row has `attribute` 0 (playlist) or 1 (folder), and every non-zero `image_id` resolves to the same image path in SyncCore.
- **History tables** advance only for additions. Columns match, every SyncCore session and play is unchanged, each new session has `attribute` 0, `history_id_parent` 0 and a new ID, a play added to an existing session sorts after its last play, and each added play's `content_id` has the same path in the staged OneLibrary and SyncCore.
- **SyncCore stays unchanged** for track-only edits, other pending differences, other playlist kinds such as `attribute` 4, a playlist image SyncCore lacks, edited sessions, history folders, plays of a track SyncCore holds under another ID or path, an unreadable SyncCore, and rows that fail to compare (logged as a warning).
- **History receipt fallback.** When the export merges history from both player catalogs without an RBXport history receipt, it uses SyncCore's sessions as the baseline so an appended play stays in its session **[SOURCE]**.

**Publication without advancing.** The export's "changed on the USB" check (`check_changes_with_ratings`) compares against RBXport's last export receipt. The paired player catalogs can publish for certain pending or unreadable SyncCore states **[SOURCE]**.

| SyncCore before an export adding one playlist | Export | SyncCore | Inspection after |
| --- | --- | --- | --- |
| In sync | Verified | Advanced | `InSync` |
| `SyncCoreTracks` pending | Verified | Unchanged | `SyncCoreTracks`, `SyncCorePlaylists` |
| `SyncCoreMyTags` pending | Verified | Unchanged | `SyncCorePlaylists`, `SyncCoreMyTags` |
| Unsupported `dbVersion` (`Unreadable`) | Verified | Unchanged | `Unreadable` |

These are **[OBS, fixture]**. The last three leave the state that produced the duplicate playlist. **[ASSUME]** rekordbox would keep two copies, by the independent-addition rule.

## 6. Publication, recovery, backup and concurrency

**Staging** **[SOURCE]**. RBXport copies SyncCore and its WAL into the stage. `sync_core::replace_tables` sets `synchronous=FULL`, replaces the chosen tables in one transaction, checkpoints with `TRUNCATE` in WAL mode and runs `quick_check`. The staged file is read back through a private copy and compared row for row, and staging refuses if any sidecar remains.

**Publishing** **[SOURCE]**. SyncCore joins the export's single retained publication ([Publication](usb-export-pipeline.md#publication), [Staging and publication](usb-export-db.md#staging-and-publication)). Advanced SyncCore removes its old `-wal` and `-shm` together with the old main file. Both SQLite rollback journals must stay absent. The commit check inside `commit_retained_staged_checked` re-verifies journals, the migration revision and catalog signatures including SyncCore and its WAL. Targets move to `.previous`, the result is verified, and a failed verification rolls back. A rollback restores SyncCore and its WAL byte for byte **[OBS, fixture]**.

**Recovery** **[SOURCE]**. `recover` replays a pending journal. If another writer changed the device since, `Publication::set_aside` finishes or rolls back according to the generation that writer saw, leaves its files as written, keeps a `-wal` or `-shm` only beside a database from the same writer, and moves earlier versions to `PIONEER/rbxport/recovered-<ms>/` ([`durable.rs`](../../crates/rbl-core/src/durable.rs), [`recover_checked`](../../crates/rbl-export/src/lib.rs), [`tests/recovery.rs`](../../crates/rbl-export/tests/recovery.rs)). A journal with relocated audio (`.moves.json`) is refused. Inspection reports `Busy` while any journal is pending ([interrupted publication](usb-export-pipeline.md#recovery-of-an-interrupted-publication)).

| Interruption **[OBS, rekordbox]** | Outcome |
| --- | --- |
| Force-unmount after publication finished | New generation |
| Force-unmount during audio copy | Previous generation in sync with a staging folder. Retry removed it and published. |
| Process killed at the journal | `Busy`, then retry recovered and published |
| Same, then rekordbox rewrote all four catalogs with their previous contents | Retry settled the journal, published and verified |
| rekordbox launched during an export | Commit check refused with nothing published ("The device changed during sync. Close other writers and retry.") |

In each case rekordbox then merged once without duplicates.

**Concurrency.** RBXport holds `.rbxport-write.lock` for a run, which coordinates RBXport writers only **[SOURCE, OBS device]**. rekordbox takes no lock. With rekordbox running, a library-level publish replaced the catalogs while rekordbox kept showing its earlier tree and writing to the replaced files, so a playlist created in rekordbox was lost **[OBS, rekordbox]**. The desktop app therefore refuses USB sync, device edits and catalog backups while rekordbox runs ("Quit rekordbox before syncing this USB.") **[SOURCE]** ([rekordbox-running checks](usb-export-pipeline.md#rekordbox-running-checks)).

**Catalog backup and restore** **[SOURCE]** ([`catalogs/backup.rs`](../../crates/rbl-export/src/catalogs/backup.rs)). `backup_quiescent` requires a volume identifier, a destination off the removable drive and no publication journal. It digests every family file except SHM plus the RBXport manifest, copies and re-reads the images, discards sidecars created by opening the copy, and refuses if the source changed. `restore_quiescent_checked` requires the same volume and export root, unchanged archived files, no rollback journal and the confirmed revision. It backs up the current state first, publishes the archived images through a retained publication that also removes files recorded as absent and every SHM, verifies the bytes and rolls back on mismatch. Restoring an older vendor generation and then its automatic pre-restore backup recovered both WALs, and restore waited for a SyncCore rollback journal to clear **[OBS, fixture]**.

**Device library backup** ([`catalogs/device_backup.rs`](../../crates/rbl-export/src/catalogs/device_backup.rs)) is RBXport's own archive of catalogs, settings, analysis and manifest with audio fingerprints. Restore needs byte-identical audio **[SOURCE]**. A physical 7.3 stick without a WAL restored to a new FAT32 image byte for byte and inspected the same. The archive excluded `PIONEER/DeviceLibBackup` and `PIONEER/extracted` **[OBS, device]**.

**Vendor backups.** Migration saves the player catalogs to `DeviceLibBackupPreMerge` on the computer, and a re-run migration writes a new copy **[OBS, rekordbox]**. A per-device automatic backup and a manual backup keep the latest device metadata and require the same filesystem **[DOC]** ([backup guide pp. 6–7, 11](https://cdn.rekordbox.com/files/20261125175020/rekordbox7.3.0_device_library_backup_guide_EN.pdf#page=6)).

## 7. Unknowns

- Whether any player firmware reads SyncCore. Behavior on physical players and of a legacy player on a migrated stick.
- The role of `DEVSETTING.DAT` and `PIONEER/extracted` in the merge.
- Merge rules for track delete against edit and track fields other than rating.
- Precedence for My Tag, Hot Cue Banks, artwork, recommendations, device settings, categories and sort.
- rekordbox's identity, case, Unicode, empty-list and cross-folder matching rules.
- A SyncCore from a different computer's Collection, and schema changes beyond `dbVersion`.
- rekordbox's result for an RBXport playlist addition over a stick pending for a non-history reason or unreadable.
- rekordbox with a playlist image SyncCore lacks.
- A physical unplug during merge or publication, including write-cache loss, and rekordbox's interrupted migration retry.
- rekordbox after a restore to the pre-migration backup, and after a 7.2 or player write to a migrated stick.
- What vendor backups contain from SyncCore and its WAL, and how restore matches devices.
- RBXport writes to other SyncCore tables, RBXport-authored track deletes, other playlist kinds, history folders and session edits.

## Code

| Area | Code | Tests |
| --- | --- | --- |
| Inventory, status, differences | [`catalogs.rs`](../../crates/rbl-export/src/catalogs.rs), [`tracks.rs`](../../crates/rbl-export/src/catalogs/tracks.rs), [`playlist_changes.rs`](../../crates/rbl-export/src/catalogs/playlist_changes.rs), [`cues.rs`](../../crates/rbl-export/src/catalogs/cues.rs), [`rename.rs`](../../crates/rbl-export/src/catalogs/rename.rs) | [`tests/catalogs.rs`](../../crates/rbl-export/tests/catalogs.rs) |
| SyncCore advancement | [`sync_core_write.rs`](../../crates/rbl-export/src/sync_core_write.rs), [`rbl_onelibrary::sync_core`](../../crates/rbl-onelibrary/src/sync_core.rs) | [`tests/sync_core_write.rs`](../../crates/rbl-export/tests/sync_core_write.rs) |
| Staging and publication | [`lib.rs`](../../crates/rbl-export/src/lib.rs), [`incremental.rs`](../../crates/rbl-export/src/incremental.rs) | [`tests/catalogs.rs`](../../crates/rbl-export/tests/catalogs.rs) |
| History baseline | [`snapshot.rs`](../../crates/rbl-export/src/snapshot.rs), [`history_merge.rs`](../../crates/rbl-export/src/snapshot/history_merge.rs) | [`tests/sync_core_write.rs`](../../crates/rbl-export/tests/sync_core_write.rs) |
| Device edit gates | [`paired.rs`](../../crates/rbl-export/src/device_library/paired.rs), [`migration.rs`](../../crates/rbl-export/src/device_library/migration.rs), [`duplicates.rs`](../../crates/rbl-export/src/device_library/duplicates.rs) | [`tests/catalogs.rs`](../../crates/rbl-export/tests/catalogs.rs) |
| Recovery | [`durable.rs`](../../crates/rbl-core/src/durable.rs), `recover_checked` in [`lib.rs`](../../crates/rbl-export/src/lib.rs) | [`tests/recovery.rs`](../../crates/rbl-export/tests/recovery.rs) |
| Backups | [`backup.rs`](../../crates/rbl-export/src/catalogs/backup.rs), [`device_backup.rs`](../../crates/rbl-export/src/catalogs/device_backup.rs) | [`tests/catalogs.rs`](../../crates/rbl-export/tests/catalogs.rs) |
