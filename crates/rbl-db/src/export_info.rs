//! What an export needs from the library beyond the index's columns.
//!
//! Read straight from the database for the tracks being exported rather than
//! kept in memory for every track: My Tag memberships and the alternative
//! paths of a cloud-synced file are looked at once per export, and the index
//! would carry them for 38,681 rows to answer for 61.

use std::collections::{BTreeSet, HashMap};

use rusqlite::{Connection, OptionalExtension};

use crate::Result;

/// One row of `djmdMyTag`: a category (`attribute` 1, parent `root`) or a
/// tag under one (`attribute` 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MyTagRow {
    pub id: String,
    pub seq: i64,
    pub name: String,
    pub attribute: i64,
    /// The category's id, or `root` for a category.
    pub parent: String,
}

/// Whether a table exists, so a library without My Tags still exports.
fn has_table(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get::<_, i64>(0),
    )
    .is_ok_and(|n| n > 0)
}

/// Every live My Tag, categories first in their order, then the tags in
/// theirs.
pub fn my_tags(conn: &Connection) -> Result<Vec<MyTagRow>> {
    if !has_table(conn, "djmdMyTag") {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT ID, Seq, Name, Attribute, ParentID FROM djmdMyTag
         WHERE rb_local_deleted = 0 ORDER BY Attribute DESC, Seq, ID",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(MyTagRow {
            id: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
            seq: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
            name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            attribute: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
            parent: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        })
    })?;
    Ok(rows
        .filter_map(std::result::Result::ok)
        .filter(|t| !t.id.is_empty())
        .collect())
}

/// An identity column (`djmdProperty.DBID`, a cloud property's `ID`) as the
/// positive whole number it names, whatever SQLite storage class holds it
/// (#774), or `None` when the column is NULL.
///
/// An id is ownership: a stick's manifest and sync record are matched to the
/// library by it, and 0 means "no id" to every one of those matches. So a
/// value that is present must be read exactly or refused; it is never
/// rounded, clamped or defaulted into 0, which would let two libraries with
/// damaged ids own each other's sticks.
///
/// | stored | read as |
/// |---|---|
/// | NULL | `None` |
/// | integer 1..=max | itself |
/// | real, integral, 1..2^53 (exclusive) | that integer |
/// | text or blob, UTF-8, ASCII digits only after trimming ASCII whitespace, optionally followed by `.0`s, 1..=max | that number (leading zeros allowed) |
/// | 0, negative, fractional, NaN/inf, a real of 2^53 or more, above `max` | refused |
/// | empty or blank text/blob, signs, exponents, separators, non-UTF-8 | refused |
fn identity(value: rusqlite::types::ValueRef<'_>, max: u64) -> std::result::Result<Option<u64>, String> {
    use rusqlite::types::ValueRef;
    /// A real of 2^53 or more cannot be trusted: 2^53 + 1 rounds to 2^53, so
    /// 2^53 itself may be a different id's rounding and every larger real
    /// is a multiple of 2 or more. Only reals below it name one id.
    const AMBIGUOUS: f64 = 9_007_199_254_740_992.0;
    let n = match value {
        ValueRef::Null => return Ok(None),
        ValueRef::Integer(v) => u64::try_from(v).map_err(|_| format!("holds the negative number {v}"))?,
        ValueRef::Real(v) => {
            if !v.is_finite() || v.fract() != 0.0 || !(0.0..AMBIGUOUS).contains(&v) {
                return Err(format!("holds the real {v}, which is not a whole id"));
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked whole and below 2^53")]
            let n = v as u64;
            n
        }
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            let spelled = std::str::from_utf8(bytes).map_err(|_| "holds bytes that are not UTF-8".to_owned())?;
            let digits = spelled.trim_matches(|c: char| c.is_ascii_whitespace());
            // A real kept as text by a text-affinity column spells `1234.0`.
            let digits = match digits.split_once('.') {
                Some((whole, zeros)) if !zeros.is_empty() && zeros.bytes().all(|b| b == b'0') => whole,
                _ => digits,
            };
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("holds {spelled:?}, which is not a whole number"));
            }
            digits.parse::<u64>().map_err(|_| format!("holds {digits}, which is out of range"))?
        }
    };
    match n {
        0 => Err("holds 0, which names no library".to_owned()),
        n if n > max => Err(format!("holds {n}, above the largest id {max}")),
        n => Ok(Some(n)),
    }
}

/// Reads the first row of `sql` as an identity; `Ok(None)` when no row or a NULL.
fn read_identity(conn: &Connection, sql: &str, column: &str, max: u64) -> Result<u64> {
    let read = conn
        .query_row(sql, [], |r| Ok(identity(r.get_ref(0)?, max)))
        .optional()?;
    match read {
        None | Some(Ok(None)) => Ok(0),
        Some(Ok(Some(id))) => Ok(id),
        Some(Err(why)) => Err(crate::DbError::Schema(format!(
            "{column} {why}; refusing to treat this library as owner of a USB"
        ))),
    }
}

/// Largest library id: a SQLite INTEGER. Every stick column that carries it
/// (`masterDbId`) is one, and matching binds it as one, so a larger id could
/// only ever be clamped into another library's.
const MAX_DB_ID: u64 = i64::MAX as u64;

/// `djmdProperty.DBID`, the library's own id, which a stick's sync record
/// names so rekordbox knows which library synced it.
///
/// 0 only when the library has no id: no `djmdProperty` table, no row, or a
/// NULL. A stored value that is not a positive whole number up to
/// `i64::MAX` is an error, not 0 (see [`identity`]).
pub fn db_id(conn: &Connection) -> Result<u64> {
    if !has_table(conn, "djmdProperty") {
        return Ok(0);
    }
    read_identity(conn, "SELECT DBID FROM djmdProperty LIMIT 1", "djmdProperty.DBID", MAX_DB_ID)
}

/// [`db_id`] for a caller that acts as the library's owner: a library with no
/// id owns nothing, so it is an error, never 0. Anything that writes to a
/// stick, or keeps a record to be matched to this library later, asks here;
/// 0 would match every other library without an id and every stick row or
/// manifest written without one (#774).
pub fn owner_db_id(conn: &Connection) -> Result<u64> {
    match db_id(conn)? {
        0 => Err(crate::DbError::Conflict("This library has no id, so it cannot own a USB or a record about one.".to_owned())),
        id => Ok(id),
    }
}

/// The live tracks a device names by their stored `MasterSongID` rather than
/// their `ID`, keyed by that `MasterSongID`: the `ID` it stands for, or `None`
/// when more than one live track of this library carries it.
///
/// rekordbox 7.2.19 `RowDataTrack::getMasterContentID` returns the stored
/// master song id when it is nonzero and the row's own id otherwise, and an
/// export writes that into the stick's `masterContentId`, so an imported or
/// merged track with an older `MasterSongID` comes back under that id (#1421).
/// Only rows whose effective master library is `db_id` count: a zero or
/// missing `MasterDBID` is the local library, as an export treats it. Rows
/// whose `MasterSongID` is their own `ID` are left out; the `ID` finds them.
pub fn master_song_ids(conn: &Connection, db_id: u64) -> Result<HashMap<u64, Option<String>>> {
    let mut out: HashMap<u64, Option<String>> = HashMap::new();
    if !has_table(conn, "djmdContent") {
        return Ok(out);
    }
    let (has_master_db, has_master_song): (bool, bool) = conn.query_row(
        "SELECT COALESCE(MAX(name='MasterDBID' COLLATE NOCASE),0),
                COALESCE(MAX(name='MasterSongID' COLLATE NOCASE),0)
         FROM pragma_table_info('djmdContent')",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !has_master_song {
        return Ok(out);
    }
    let master_db = if has_master_db { "MasterDBID" } else { "NULL" };
    let mut stmt = conn.prepare(&format!(
        "SELECT ID, {master_db}, MasterSongID FROM djmdContent
         WHERE rb_local_deleted=0 AND MasterSongID IS NOT NULL"
    ))?;
    let rows = stmt.query_map([], |r| {
        // The same width and zero fallbacks as the export's master origin.
        let owner = u32::try_from(whole(r.get_ref(1)?)).unwrap_or(0);
        let song = u32::try_from(whole(r.get_ref(2)?)).unwrap_or(0);
        Ok((text(r.get_ref(0)?), owner, song))
    })?;
    for row in rows {
        let (Some(id), owner, song) = row? else { continue };
        let owner = if owner == 0 { db_id } else { u64::from(owner) };
        if song == 0 || owner != db_id || id.trim() == song.to_string() {
            continue;
        }
        out.entry(u64::from(song))
            .and_modify(|found| *found = None)
            .or_insert(Some(id));
    }
    Ok(out)
}

/// What rekordbox 7 calls the library's cloud database id: the `ID` of the
/// live `djmdCloudProperty` row whose `Reserved1` is `SyncService`, or 0 when
/// there is none. A stored id that is not a positive whole number within 32
/// bits is an error, as for [`db_id`].
///
/// [OBS static, rekordbox 7.2.19 arm64] `AppSyncDBController::getCloudDBID`
/// (`0x100a4a040`) returns the id of the property
/// `CloudPropertyRepository::SelectSyncServiceProperty` selects
/// (`CloudPropertyDao::SelectBy(IDENTIFIER_SYNC_SERVICE)`), and 0 when there
/// is none and it is not asked to create one. `CloudProperty::NewData`
/// (`0x10132a464`) keeps the id at `+0x8` and `NewSyncServiceData` puts the
/// identifier in `Reserved1` (`+0x18`). This machine's 7.2.19 library holds
/// `3942139879 | SyncService | Dropbox` there. That the repository skips
/// deleted rows is [ASSUME], as rekordbox's other repositories do.
pub fn cloud_db_id(conn: &Connection) -> Result<u32> {
    if !has_table(conn, "djmdCloudProperty") {
        return Ok(0);
    }
    // A value above `u32::MAX` is refused, not truncated: the sync record
    // holds 32 bits.
    let id = read_identity(
        conn,
        "SELECT ID FROM djmdCloudProperty WHERE Reserved1 = 'SyncService' AND COALESCE(rb_local_deleted, 0) = 0 LIMIT 1",
        "djmdCloudProperty.ID",
        u64::from(u32::MAX),
    )?;
    Ok(u32::try_from(id).unwrap_or(0))
}

/// When each of `ids`' entries last changed, as milliseconds since the
/// epoch, keyed by `djmdPlaylist.ID`: the latest of its live entries'
/// `created_at` and of every entry's `updated_at`, live or removed.
///
/// The live entries' latest `created_at` is the value rekordbox's sync
/// record keeps as a playlist's `Timestamp` [OBS rekordbox 7.2.14 for
/// Windows, #309: `1791846371399` was the second entry's `created_at`,
/// `23:06:11.399`; after a third entry created at `23:18:03.154` the record
/// read `1791847083155`]. Its syncs left every entry's `updated_at` equal to
/// its `created_at` [OBS #309 scratch library after three syncs], so where
/// the library has only added entries since, this is that value too.
///
/// `updated_at` is what moves on any other edit. A removal keeps the row,
/// sets `rb_local_deleted` and stamps `updated_at`, and the entries after
/// it are renumbered, which stamps theirs (`write.rs`); a reorder stamps the
/// entries it moves. Taking the latest of those makes such a playlist read
/// as changed, rather than as unchanged because no entry was added. A sync
/// can set the value against a stick rekordbox made to tell whether the
/// library's playlist changed since.
///
/// A playlist with no entries, or with a relevant time that cannot be
/// parsed, has no latest change. Invalid SQLite storage is reported
/// separately so export can protect a matching foreign device playlist.
pub fn playlist_entries_changed(conn: &Connection, ids: &[u64]) -> Result<PlaylistEntryChanges> {
    let mut out: HashMap<u64, u64> = HashMap::new();
    if !has_table(conn, "djmdSongPlaylist") {
        return Ok(PlaylistEntryChanges::default());
    }
    let mut invalid_storage = BTreeSet::new();
    let mut unreadable: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
    for chunk in ids.chunks(900) {
        let marks = vec!["?"; chunk.len()].join(",");
        let mut stmt = conn.prepare(&format!(
            // An entry is live only where the flag equals 0, as the library
            // loader's `rb_local_deleted = 0` has it, whatever the storage
            // class: a flag that is a fraction, text or a blob is removed,
            // not a failure of every playlist that holds an entry (#834).
            "SELECT PlaylistID, CASE WHEN COALESCE(rb_local_deleted, 0) = 0 THEN 0 ELSE 1 END, created_at, updated_at FROM djmdSongPlaylist
             WHERE PlaylistID IN ({marks})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
            let time = |column: usize| {
                Ok::<_, rusqlite::Error>(match r.get_ref(column)?.as_str_or_null() {
                    Ok(stamp) => (stamp.and_then(rbl_core::time::parse_millis), false),
                    Err(_) => (None, true),
                })
            };
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0, time(2)?, time(3)?))
        })?;
        for row in rows {
            let (playlist, deleted, (created, invalid_created), (updated, invalid_updated)) = row?;
            let Ok(playlist) = playlist.trim().parse::<u64>() else { continue };
            if invalid_created || invalid_updated {
                invalid_storage.insert(playlist);
            }
            let at = if deleted {
                updated
            } else {
                created.zip(updated).map(|(created, updated)| created.max(updated))
            };
            match at {
                Some(at) => {
                    let latest = out.entry(playlist).or_insert(at);
                    *latest = (*latest).max(at);
                }
                None => {
                    unreadable.insert(playlist);
                }
            }
        }
    }
    out.retain(|playlist, _| !unreadable.contains(playlist));
    Ok(PlaylistEntryChanges { latest: out, invalid_storage })
}

#[derive(Debug, Default)]
pub struct PlaylistEntryChanges {
    pub latest: HashMap<u64, u64>,
    /// Playlist IDs with a timestamp column that cannot be read as optional UTF-8 text.
    pub invalid_storage: BTreeSet<u64>,
}

/// What one exported track needs that the index does not hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackExtras {
    pub metadata: rbl_core::ExportMetadata,
    /// The stored (`MasterDBID`, `MasterSongID`), where either zero uses the local value.
    pub master_origin: Option<(u32, u32)>,
    pub cues: Vec<rbl_anlz::cues::ExportCue>,
    /// Other places the file may be, after `FolderPath`: the local copy of a
    /// cloud-synced track (`rb_LocalFolderPath`) and where it was imported
    /// from (`OrgFolderPath`). Empty entries are left out.
    pub alternate_paths: Vec<String>,
    /// The ids of the My Tags on the track.
    pub my_tags: Vec<String>,
    /// What analysis last wrote to the track's row, read from the database
    /// as it is now; `None` when the row was not found.
    pub analysis: Option<AnalysisFacts>,
}

/// The columns an analysis writes to a track's row (`AnalysisDataPath`,
/// `BPM`, `Length`, the key, and the artwork it imports).
///
/// The export reads them from the database rather than from the index: an
/// analysis run writes them one track at a time and the index is re-read
/// only when the whole run is over, so a sync made while a run was going
/// took the tracks it had already analysed as unanalysed, with no BPM, key,
/// waveform or grid on the stick (#309).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalysisFacts {
    /// Share-relative, `/PIONEER/USBANLZ/…/ANLZ0000.DAT`; empty when none.
    pub analysis_path: String,
    pub bpm_x100: u32,
    pub length_sec: u32,
    /// The key's `ScaleName`; empty when the track has none.
    pub key: String,
    /// Share-relative artwork; empty when none.
    pub artwork_path: String,
}

/// A whole number from a column that may hold an integer, a real or text,
/// as rekordbox's columns sometimes do; 0 when it holds none.
fn whole(value: rusqlite::types::ValueRef<'_>) -> i64 {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Integer(v) => v,
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a column value, clamped by the caller"
        )]
        ValueRef::Real(v) => v as i64,
        ValueRef::Text(t) => std::str::from_utf8(t)
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0),
        ValueRef::Null | ValueRef::Blob(_) => 0,
    }
}

/// A whole number from a column that may hold an integer, a real or text, or
/// `None` when it holds no number: NULL, a blob or text that is not one
/// (#834). For a column whose absence has its own meaning, such as no colour.
fn number(value: rusqlite::types::ValueRef<'_>) -> Option<i64> {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Text(t) => std::str::from_utf8(t)
            .ok()
            .and_then(|t| t.trim().parse().ok()),
        ValueRef::Null | ValueRef::Blob(_) => None,
        other => Some(whole(other)),
    }
}

/// Text from a column that may hold text, a blob or a number, as the library
/// index reads it, so a row the library loads does not stop the export
/// (#834); `None` for NULL.
fn text(value: rusqlite::types::ValueRef<'_>) -> Option<String> {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => None,
        ValueRef::Text(t) | ValueRef::Blob(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Integer(v) => Some(v.to_string()),
        ValueRef::Real(v) => Some(v.to_string()),
    }
}

/// A column that is a count, position or small code, as an unsigned type:
/// a negative value reads as 0 and one beyond `largest` as `largest`, rather
/// than failing the query (#781: a cue `InMsec` of -121 stopped every sync).
fn unsigned<T: TryFrom<i64> + Default>(value: rusqlite::types::ValueRef<'_>, largest: i64) -> T {
    T::try_from(whole(value).clamp(0, largest)).unwrap_or_default()
}

/// The extras for a set of tracks, keyed by `djmdContent.ID`.
///
/// One query per thousand ids, so a whole-library export stays a handful
/// of statements rather than one per track.
pub fn track_extras(conn: &Connection, ids: &[String]) -> Result<HashMap<String, TrackExtras>> {
    let mut out: HashMap<String, TrackExtras> = HashMap::with_capacity(ids.len());
    let tagged = has_table(conn, "djmdSongMyTag");
    // Older/minimal schemas may lack optional metadata columns. Inspect once
    // so unavailable columns do not prevent exporting the rest of the row.
    let (has_file_type, has_master_db, has_master_song): (bool, bool, bool) = conn.query_row(
        "SELECT COALESCE(MAX(name='FileType' COLLATE NOCASE),0),
                COALESCE(MAX(name='MasterDBID' COLLATE NOCASE),0),
                COALESCE(MAX(name='MasterSongID' COLLATE NOCASE),0)
         FROM pragma_table_info('djmdContent')",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let file_type = if has_file_type { "FileType" } else { "NULL" };
    let master_db = if has_master_db { "MasterDBID" } else { "NULL" };
    let master_song = if has_master_song { "MasterSongID" } else { "NULL" };
    for chunk in ids.chunks(900) {
        let marks = vec!["?"; chunk.len()].join(",");
        let params = rusqlite::params_from_iter(chunk.iter());
        let mut stmt = conn.prepare(&format!(
            "SELECT ID, rb_LocalFolderPath, OrgFolderPath, TrackNo, DiscNo, BitDepth, DJPlayCount, Analysed, HotCueAutoLoad, DateCreated, ISRC, ContentLink, {file_type}, {master_db}, {master_song} FROM djmdContent WHERE ID IN ({marks})"
        ))?;
        let rows = stmt.query_map(params, |r| {
            let master_db = u32::try_from(whole(r.get_ref(13)?)).unwrap_or(0);
            let master_song = u32::try_from(whole(r.get_ref(14)?)).unwrap_or(0);
            let origin = (master_db, master_song);
            Ok((
                text(r.get_ref(0)?).unwrap_or_default(),
                text(r.get_ref(1)?).unwrap_or_default(),
                text(r.get_ref(2)?).unwrap_or_default(),
                (origin != (0, 0)).then_some(origin),
                rbl_core::ExportMetadata {
                    audio_file_type: (whole(r.get_ref(12)?) == 6).then_some(6),
                    track_number: unsigned(r.get_ref(3)?, i64::from(u32::MAX)),
                    disc_number: unsigned(r.get_ref(4)?, i64::from(u16::MAX)),
                    bit_depth: unsigned(r.get_ref(5)?, i64::from(u16::MAX)),
                    play_count: unsigned(r.get_ref(6)?, i64::from(u32::MAX)),
                    analysed: unsigned(r.get_ref(7)?, i64::from(u32::MAX)),
                    hot_cue_auto_load: text(r.get_ref(8)?).is_some_and(|v| v == "on"),
                    date_created: text(r.get_ref(9)?).unwrap_or_default(),
                    isrc: text(r.get_ref(10)?).unwrap_or_default(),
                    // A NULL link exports as rekordbox exports an
                    // in-memory 0 (#640).
                    content_link: rbl_core::device_content_link(
                        u32::try_from(whole(r.get_ref(11)?) & 0xffff_ffff).unwrap_or(0),
                    ),
                },
            ))
        })?;
        for row in rows {
            let (id, local, org, master_origin, metadata) = row?;
            let extras = out.entry(id).or_default();
            extras.master_origin = master_origin;
            extras.metadata = metadata;
            for path in [local, org] {
                if !path.is_empty() && !extras.alternate_paths.contains(&path) {
                    extras.alternate_paths.push(path);
                }
            }
        }
        let keyed = has_table(conn, "djmdKey");
        let mut stmt = conn.prepare(&format!(
            "SELECT c.ID, c.AnalysisDataPath, c.BPM, c.Length, {key}, c.ImagePath
             FROM djmdContent c {join} WHERE c.ID IN ({marks})",
            key = if keyed { "k.ScaleName" } else { "NULL" },
            join = if keyed {
                "LEFT JOIN djmdKey k ON k.ID = c.KeyID"
            } else {
                ""
            },
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
            let count = |idx| {
                Ok::<_, rusqlite::Error>(
                    u32::try_from(whole(r.get_ref(idx)?).clamp(0, i64::from(u32::MAX)))
                        .unwrap_or(0),
                )
            };
            Ok((
                text(r.get_ref(0)?).unwrap_or_default(),
                AnalysisFacts {
                    analysis_path: text(r.get_ref(1)?).unwrap_or_default(),
                    bpm_x100: count(2)?,
                    length_sec: count(3)?,
                    key: text(r.get_ref(4)?).unwrap_or_default(),
                    artwork_path: text(r.get_ref(5)?).unwrap_or_default(),
                },
            ))
        })?;
        for row in rows {
            let (id, facts) = row?;
            out.entry(id).or_default().analysis = Some(facts);
        }
        if has_table(conn, "djmdCue") {
            // Kind 4 is the memory loop set as the track's Active Loop. It
            // goes out in the memory list, flagged active, as rekordbox
            // 7.2.19's `DatabaseMediator::getExportCue` @0x1009bc884 sends
            // it: hot slot 0, the PCPT word at 0x10 set to 4 [OBS static].
            let mut stmt = conn.prepare(&format!(
                "SELECT q.ContentID, q.Kind, q.InMsec, q.OutMsec, q.Color, q.ColorTableIndex,
                        q.Comment, q.ActiveLoop, q.BeatLoopSize, c.BPM
                 FROM djmdCue q JOIN djmdContent c ON c.ID = q.ContentID
                 WHERE q.rb_local_deleted=0 AND q.Kind IN (0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17)
                 AND q.ContentID IN ({marks}) ORDER BY q.rowid DESC"
            ))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                let kind: u8 = unsigned(r.get_ref(1)?, i64::from(u8::MAX));
                let color = number(r.get_ref(4)?).unwrap_or(255);
                let end = number(r.get_ref(3)?).unwrap_or(-1);
                let beats: u32 = unsigned(r.get_ref(8)?, i64::from(u32::MAX));
                // Negative in some libraries (#781, -121): the track's start.
                let time_ms: u32 = unsigned(r.get_ref(2)?, i64::from(u32::MAX));
                let bpm_x100: u32 = unsigned(r.get_ref(9)?, i64::from(u32::MAX));
                Ok((
                    r.get::<_, String>(0)?,
                    rbl_anlz::cues::ExportCue {
                        kind,
                        time_ms,
                        loop_time_ms: loop_end(time_ms, end, beats, bpm_x100),
                        // One row up from `Color`, 0 for none (#617).
                        color_id: if kind == 0 || kind == 4 {
                            rbl_anlz::cues::memory_colour_row(color)
                        } else {
                            0
                        },
                        color_code: unsigned(r.get_ref(5)?, i64::from(u8::MAX)),
                        comment: text(r.get_ref(6)?).unwrap_or_default(),
                        active_loop: kind == 4 || number(r.get_ref(7)?).is_some_and(|on| on != 0),
                        loop_numerator: u16::try_from(beats >> 16).unwrap_or(0),
                        loop_denominator: u16::try_from(beats & 0xffff).unwrap_or(0),
                        // Set for the export's HOT CUE color type later.
                        default_colour: None,
                    },
                ))
            })?;
            for row in rows {
                let (id, cue) = row?;
                out.entry(id).or_default().cues.push(cue);
            }
        }
        if tagged {
            let params = rusqlite::params_from_iter(chunk.iter());
            let mut stmt = conn.prepare(&format!(
                "SELECT ContentID, MyTagID FROM djmdSongMyTag
                 WHERE rb_local_deleted = 0 AND ContentID IN ({marks}) ORDER BY ContentID, MyTagID"
            ))?;
            let rows = stmt.query_map(params, |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            })?;
            for (content, tag) in rows.filter_map(std::result::Result::ok) {
                if !tag.is_empty() {
                    out.entry(content).or_default().my_tags.push(tag);
                }
            }
        }
    }
    Ok(out)
}

/// Returns a cue's explicit end, or derives one from rekordbox's beat-loop
/// fraction and track tempo when the end is absent.
///
/// `[OBS]` Issue #45 shows active loops becoming plain exported cues with no
/// end. `BeatLoopSize` is `(numerator << 16) | denominator`; measured loops'
/// `OutMsec - InMsec` spans that fraction of a beat at `djmdContent.BPM`, so
/// those stored fields supply the missing end without inventing a loop length.
fn loop_end(start_ms: u32, stored_end: i64, beat_loop_size: u32, bpm_x100: u32) -> Option<u32> {
    if let Ok(end) = u32::try_from(stored_end) {
        if end > start_ms {
            return Some(end);
        }
    }
    let numerator = u64::from(beat_loop_size >> 16);
    let denominator = u64::from(beat_loop_size & 0xffff);
    if numerator == 0 || denominator == 0 || bpm_x100 == 0 {
        return None;
    }
    // BPM is stored times 100, hence 6,000,000 milliseconds per beat.
    let divisor = denominator.saturating_mul(u64::from(bpm_x100));
    let duration_ms = numerator
        .saturating_mul(6_000_000)
        .saturating_add(divisor / 2)
        / divisor;
    u32::try_from(u64::from(start_ms).saturating_add(duration_ms)).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use rusqlite::Connection;

    use super::{cloud_db_id, db_id, owner_db_id, playlist_entries_changed, track_extras, AnalysisFacts};

    fn library_with(decl: &str, stored: &str) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE djmdProperty (DBID {decl});
             INSERT INTO djmdProperty VALUES ({stored});
             CREATE TABLE djmdCloudProperty (ID {decl}, Reserved1 TEXT, rb_local_deleted INTEGER);
             INSERT INTO djmdCloudProperty VALUES ({stored}, 'SyncService', 0);"
        ))
        .unwrap();
        conn
    }

    /// #774: a legitimate id reads whatever class holds it, so no estimate or
    /// sync stops with "Invalid column type" before a stick is looked at.
    #[test]
    fn a_library_id_in_any_numeric_class_reads_as_its_number() {
        for (decl, stored, expected) in [
            ("TEXT", "'1234'", 1234_u64),
            ("TEXT", "' 1234\n'", 1234),
            ("TEXT", "'0001234'", 1234),
            ("TEXT", "x'31323334'", 1234),
            ("BLOB", "x'2031323334'", 1234),
            ("", "1234", 1234),
            ("INTEGER", "1234", 1234),
            ("", "1234.0", 1234),
            ("TEXT", "'1234.0'", 1234),
            ("TEXT", "'1234.000'", 1234),
            ("TEXT", "x'313233342e30'", 1234),
            ("", "4294967295", 4_294_967_295),
            ("TEXT", "'4294967295'", 4_294_967_295),
        ] {
            let conn = library_with(decl, stored);
            assert_eq!(db_id(&conn).unwrap(), expected, "DBID {decl} {stored}");
            assert_eq!(u64::from(cloud_db_id(&conn).unwrap()), expected, "cloud ID {decl} {stored}");
        }
        // The largest SQLite integer is a library id, not a cloud id. A real
        // names its integer only below 2^53 (2^53 + 1 rounds to 2^53).
        let conn = library_with("TEXT", "'9223372036854775807'");
        assert_eq!(db_id(&conn).unwrap(), i64::MAX as u64);
        assert!(cloud_db_id(&conn).is_err());
        let conn = library_with("", "9007199254740991.0");
        assert_eq!(db_id(&conn).unwrap(), 9_007_199_254_740_991);
        // An INTEGER above 2^53 is exact.
        let conn = library_with("", "9007199254740993");
        assert_eq!(db_id(&conn).unwrap(), 9_007_199_254_740_993);
    }

    /// #1421: a device names a track by its `MasterSongID` when it has one,
    /// as rekordbox's master-content-id getter does. Only live rows of this
    /// library count, and two rows sharing one song id name neither.
    #[test]
    fn master_song_ids_map_this_librarys_live_song_ids_to_their_row() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdContent (ID VARCHAR(255), MasterDBID VARCHAR(255), MasterSongID VARCHAR(255), rb_local_deleted INTEGER DEFAULT 0);
             INSERT INTO djmdContent VALUES
               ('123456789', '42', '970', 0),
               ('223456789', NULL, '975', 0),
               ('323456789', '0', ' 976 ', 0),
               ('423456789', '99', '977', 0),
               ('523456789', '42', '978', 1),
               ('623456789', '42', '623456789', 0),
               ('723456789', '42', '979', 0),
               ('823456789', '42', '979', 0),
               ('923456789', '42', NULL, 0),
               ('113456789', '42', '', 0);",
        )
        .unwrap();
        let ids = super::master_song_ids(&conn, 42).unwrap();
        let expected: std::collections::HashMap<u64, Option<String>> = [
            (970, Some("123456789".to_owned())),
            (975, Some("223456789".to_owned())),
            (976, Some("323456789".to_owned())),
            (979, None),
        ]
        .into_iter()
        .collect();
        assert_eq!(ids, expected, "another library's (977), deleted (978), self (623456789) and empty rows are left out");
        let no_column = Connection::open_in_memory().unwrap();
        no_column.execute_batch("CREATE TABLE djmdContent (ID VARCHAR(255), rb_local_deleted INTEGER)").unwrap();
        assert!(super::master_song_ids(&no_column, 42).unwrap().is_empty());
    }

    /// No id is 0: no table, no row, NULL. Anything else present that is not
    /// a positive whole number is refused, never 0, because 0 is the "no id"
    /// every manifest/record ownership match treats as unowned or legacy.
    #[test]
    fn a_present_library_id_that_is_not_a_whole_number_is_refused_not_zero() {
        let none = Connection::open_in_memory().unwrap();
        assert_eq!(db_id(&none).unwrap(), 0);
        assert_eq!(cloud_db_id(&none).unwrap(), 0);
        let null = library_with("", "NULL");
        assert_eq!((db_id(&null).unwrap(), cloud_db_id(&null).unwrap()), (0, 0));
        null.execute_batch("DELETE FROM djmdProperty; DELETE FROM djmdCloudProperty").unwrap();
        assert_eq!((db_id(&null).unwrap(), cloud_db_id(&null).unwrap()), (0, 0));
        // Reading no id is not an error, but acting as its owner is.
        assert!(owner_db_id(&none).is_err() && owner_db_id(&null).is_err());
        assert_eq!(owner_db_id(&library_with("", "7")).unwrap(), 7);

        for (decl, stored) in [
            ("", "0"),
            ("", "0.0"),
            ("TEXT", "'0'"),
            ("TEXT", "''"),
            ("TEXT", "'   '"),
            ("BLOB", "x''"),
            ("", "-5"),
            ("TEXT", "'-5'"),
            ("TEXT", "'+5'"),
            ("", "12.5"),
            ("TEXT", "'12.5'"),
            ("TEXT", "'12.'"),
            ("TEXT", "'.0'"),
            ("TEXT", "'0.0'"),
            ("TEXT", "'1.2.0'"),
            ("TEXT", "'1e3'"),
            ("TEXT", "'1,234'"),
            ("TEXT", "'abc'"),
            ("TEXT", "'12abc'"),
            ("", "x'fffe'"),
            ("", "x'3132ff'"),
            ("", "x'3100'"),
            ("", "9.3e18"),
            ("", "1e300"),
            ("", "-0.5"),
            ("TEXT", "'18446744073709551616'"),
            // Above i64::MAX no stick column could hold it, and matching
            // would clamp it into i64::MAX's owner.
            ("TEXT", "'9223372036854775808'"),
            ("TEXT", "'18446744073709551615'"),
            // 2^53 and above: a real there may be another id rounded.
            ("", "9007199254740992.0"),
            ("", "1e16"),
        ] {
            let conn = library_with(decl, stored);
            assert!(db_id(&conn).is_err(), "DBID {decl} {stored} must be refused");
            assert!(cloud_db_id(&conn).is_err(), "cloud ID {decl} {stored} must be refused");
        }
        // Over 32 bits is a valid library id but not a cloud id.
        for stored in ["4294967296", "'4294967296'", "x'34323934393637323936'"] {
            let conn = library_with("", stored);
            assert_eq!(db_id(&conn).unwrap(), 4_294_967_296);
            assert!(cloud_db_id(&conn).is_err(), "cloud ID {stored}");
        }
    }

    /// The times are #309's scratch library's: `P309`'s entries as
    /// rekordbox left them after three syncs (`updated_at` equal to
    /// `created_at`), against the `Timestamp` its sync record kept.
    #[test]
    fn a_playlists_entries_changed_at_its_latest_entry_change() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdSongPlaylist (PlaylistID TEXT, created_at TEXT, updated_at TEXT, rb_local_deleted INTEGER);
             INSERT INTO djmdSongPlaylist VALUES
                ('3498738517', '2026-10-12 23:05:59.107 +00:00', '2026-10-12 23:05:59.107 +00:00', 0),
                ('3498738517', '2026-10-12 23:06:11.399 +00:00', '2026-10-12 23:06:11.399 +00:00', 0),
                -- [A, X, B] with X removed later: X's row stays, stamped, and B is renumbered.
                ('5', '2026-10-12 23:00:00.000 +00:00', '2026-10-12 23:00:00.000 +00:00', 0),
                ('5', '2026-10-12 23:00:01.000 +00:00', '2026-10-12 23:40:00.000 +00:00', 1),
                ('5', '2026-10-12 23:00:02.000 +00:00', '2026-10-12 23:40:00.000 +00:00', 0),
                ('6', '2026-10-12 23:00:00.000 +00:00', '2026-10-12 23:00:00.000 +00:00', 0),
                ('6', '2026-10-12 23:00:01.000 +00:00', '2026-10-12 23:41:00.000 +00:00', 1),
                ('7', '2026-10-12 23:06:11.399 +02:00', '2026-10-12 23:06:11.399 +02:00', 0),
                ('8', '2026-10-12 23:06:11', '2026-10-12 23:06:11', 0),
                ('8', '2026-10-12 23:06:12.000 +00:00', '2026-10-12 23:06:12.000 +00:00', 0);",
        )
        .unwrap();
        let changes = playlist_entries_changed(&conn, &[3_498_738_517, 5, 6, 7, 8, 9]).unwrap();
        assert!(changes.invalid_storage.is_empty());
        let timestamps = changes.latest;
        let at = |stamp: &str| rbl_core::time::parse_millis(stamp).unwrap();
        assert_eq!(timestamps.get(&3_498_738_517), Some(&1_791_846_371_399), "the record's Timestamp");
        assert_eq!(timestamps.get(&5), Some(&at("2026-10-12 23:40:00.000 +00:00")), "a removal in the middle moves it");
        assert_eq!(timestamps.get(&6), Some(&at("2026-10-12 23:41:00.000 +00:00")), "so does removing the newest entry");
        assert_eq!(timestamps.get(&7), Some(&(1_791_846_371_399 - 2 * 3_600_000)), "an older row's local offset");
        assert!(!timestamps.contains_key(&8), "a time with no offset is not guessed at");
        assert!(!timestamps.contains_key(&9), "no entries");
    }

    #[test]
    fn unreadable_entry_times_only_omit_the_affected_playlist_timestamp() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdSongPlaylist (
                PlaylistID TEXT, created_at DATETIME, updated_at DATETIME, rb_local_deleted INTEGER
             );",
        )
        .unwrap();
        let empty = playlist_entries_changed(&conn, &[1]).unwrap();
        assert!(empty.latest.is_empty() && empty.invalid_storage.is_empty());

        conn.execute_batch(
            "INSERT INTO djmdSongPlaylist VALUES
                ('1', '2026-10-12 23:06:11.399 +00:00', 1791846371399, 0),
                ('1', '2026-10-12 23:18:03.154 +00:00', '2026-10-12 23:18:03.154 +00:00', 0),
                ('2', x'FF', '2026-10-12 23:06:11.399 +00:00', 0),
                ('3', '2026-10-12 23:06:11.399 +00:00', '2026-10-12 23:06:11.399 +00:00', 0),
                ('4', 1791846371399, '2026-10-12 23:18:03.154 +00:00', 1),
                ('5', '2026-10-12 23:06:11.399 +00:00', '2026-10-12 23:06:11.399 +00:00', 'invalid'),
                ('6', CAST(x'FF' AS TEXT), NULL, 0),
                ('7', NULL, '2026-10-12 23:06:11.399 +00:00', 0);",
        )
        .unwrap();
        let changes = playlist_entries_changed(&conn, &[1, 2, 3, 4, 6, 7]).unwrap();
        assert_eq!(changes.invalid_storage, [1, 2, 4, 6].into());
        let timestamps = changes.latest;
        assert_eq!(timestamps.len(), 2);
        assert_eq!(timestamps.get(&3), Some(&1_791_846_371_399));
        assert_eq!(timestamps.get(&4), Some(&1_791_847_083_154));
    }

    /// #834: an entry whose `rb_local_deleted` is stored as a fraction, text
    /// or a blob is not live to the library loader (`rb_local_deleted = 0`),
    /// which loads the playlist regardless. The export read rejected the
    /// column's storage class and so stopped the estimate and sync of every
    /// playlist with entries; such an entry now counts as removed.
    #[test]
    fn an_entry_flag_of_any_storage_class_does_not_stop_the_playlist_read() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdSongPlaylist (
                PlaylistID TEXT, created_at TEXT, updated_at TEXT, rb_local_deleted TINYINT(1)
             );
             INSERT INTO djmdSongPlaylist VALUES
                ('1', '2026-10-12 23:00:00.000 +00:00', '2026-10-12 23:00:00.000 +00:00', 0),
                ('1', '2026-10-12 23:01:00.000 +00:00', '2026-10-12 23:05:00.000 +00:00', 'invalid'),
                ('2', '2026-10-12 23:00:00.000 +00:00', '2026-10-12 23:06:00.000 +00:00', 1.5),
                ('3', '2026-10-12 23:00:00.000 +00:00', '2026-10-12 23:07:00.000 +00:00', x'00ff'),
                ('4', '2026-10-12 23:00:00.000 +00:00', '2026-10-12 23:00:00.000 +00:00', NULL);",
        )
        .unwrap();
        let changes = playlist_entries_changed(&conn, &[1, 2, 3, 4]).unwrap();
        let at = |stamp: &str| rbl_core::time::parse_millis(stamp).unwrap();
        let timestamps = changes.latest;
        assert_eq!(timestamps.get(&1), Some(&at("2026-10-12 23:05:00.000 +00:00")), "the odd flag is a removal");
        assert_eq!(timestamps.get(&2), Some(&at("2026-10-12 23:06:00.000 +00:00")));
        assert_eq!(timestamps.get(&3), Some(&at("2026-10-12 23:07:00.000 +00:00")));
        assert_eq!(timestamps.get(&4), Some(&at("2026-10-12 23:00:00.000 +00:00")), "NULL stays live");
    }

    #[test]
    fn the_extras_carry_what_analysis_wrote_to_the_row() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdContent (
                ID TEXT PRIMARY KEY, rb_LocalFolderPath TEXT, OrgFolderPath TEXT,
                TrackNo INTEGER, DiscNo INTEGER, BitDepth INTEGER, DJPlayCount INTEGER,
                Analysed INTEGER, HotCueAutoLoad TEXT, DateCreated TEXT, ISRC TEXT, ContentLink INTEGER, BPM,
                AnalysisDataPath TEXT, Length INTEGER, KeyID TEXT, ImagePath TEXT
             );
             CREATE TABLE djmdKey (ID TEXT PRIMARY KEY, ScaleName TEXT);
             INSERT INTO djmdKey VALUES ('7', 'F#m');
             INSERT INTO djmdContent (ID, BPM, AnalysisDataPath, Length, KeyID, ImagePath, Analysed, ContentLink)
                VALUES ('1', 12800, '/PIONEER/USBANLZ/P001/0001/ANLZ0000.DAT', 301, '7', '/PIONEER/Artwork/a.jpg', 105, 2885134),
                       ('2', NULL, NULL, NULL, NULL, NULL, 0, NULL),
                       ('3', '12450', '', 200, 'gone', '', 0, '787982');",
        )
        .unwrap();

        let extras = track_extras(
            &conn,
            &[
                "1".to_owned(),
                "2".to_owned(),
                "3".to_owned(),
                "4".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(
            extras["1"].analysis,
            Some(AnalysisFacts {
                analysis_path: "/PIONEER/USBANLZ/P001/0001/ANLZ0000.DAT".into(),
                bpm_x100: 12_800,
                length_sec: 301,
                key: "F#m".into(),
                artwork_path: "/PIONEER/Artwork/a.jpg".into(),
            })
        );
        assert_eq!(
            extras["2"].analysis,
            Some(AnalysisFacts::default()),
            "a row never analysed reads as such"
        );
        let text_bpm = extras["3"].analysis.as_ref().unwrap();
        assert_eq!(
            (text_bpm.bpm_x100, text_bpm.key.as_str()),
            (12_450, ""),
            "a BPM stored as text, a key row that is gone"
        );
        assert!(!extras.contains_key("4"), "no row, no facts");
        // The stick's contentLink, as rekordbox 7.2.19 exports these
        // library values (0x2c060e and 0xc060e, rows of this machine's
        // library) and a NULL (#640).
        assert_eq!(extras["1"].metadata.content_link, 0x000c_0700);
        assert_eq!(extras["2"].metadata.content_link, 0x100);
        assert_eq!(extras["3"].metadata.content_link, 0x000c_0700, "a link stored as text");
        assert_eq!(extras["1"].metadata.audio_file_type, None, "old schemas keep their unknown codec");
        conn.execute_batch("ALTER TABLE djmdContent ADD COLUMN FileType INTEGER; UPDATE djmdContent SET FileType=6 WHERE ID='1';").unwrap();
        let refined = track_extras(&conn, &["1".to_owned(), "2".to_owned()]).unwrap();
        assert_eq!(refined["1"].metadata.audio_file_type, Some(6));
        assert_eq!(refined["2"].metadata.audio_file_type, None);
        conn.execute_batch("ALTER TABLE djmdContent DROP COLUMN ContentLink").unwrap();
        assert!(track_extras(&conn, &["1".to_owned()]).is_err(), "unrelated schema errors are not codec fallbacks");
    }

    /// The tags' master id is the Cloud Library Sync property's id when the
    /// library has one, and otherwise its `DBID` plus one; `DBID` itself is
    /// what rekordbox 6 wrote (#640).
    #[test]
    fn the_my_tag_master_id_follows_rekordbox_7() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE djmdProperty (DBID TEXT); INSERT INTO djmdProperty VALUES ('6230574');").unwrap();
        assert_eq!(cloud_db_id(&conn).unwrap(), 0, "no djmdCloudProperty table");
        conn.execute_batch(
            "CREATE TABLE djmdCloudProperty (ID TEXT PRIMARY KEY, Reserved1 TEXT, Reserved2 TEXT, rb_local_deleted INTEGER DEFAULT 0);
             INSERT INTO djmdCloudProperty (ID, Reserved1) VALUES ('264913098', 'CDPFilterVersion');",
        )
        .unwrap();
        assert_eq!(cloud_db_id(&conn).unwrap(), 0, "a cloud property, but not the sync service");
        conn.execute_batch("INSERT INTO djmdCloudProperty (ID, Reserved1, Reserved2, rb_local_deleted) VALUES ('1', 'SyncService', 'Dropbox', 1);").unwrap();
        assert_eq!(cloud_db_id(&conn).unwrap(), 0, "a deleted row");
        conn.execute_batch("INSERT INTO djmdCloudProperty (ID, Reserved1, Reserved2) VALUES ('3942139879', 'SyncService', 'Dropbox');").unwrap();
        assert_eq!(cloud_db_id(&conn).unwrap(), 3_942_139_879);
    }

    /// rekordbox marks the Active Loop by `Kind` 4 and leaves `ActiveLoop`
    /// at 0 (#345, #577). It used to be filtered out of the export, so the
    /// stick lost the loop altogether; it goes out as a memory loop flagged
    /// active, with its memory colour.
    #[test]
    fn a_kind_four_active_loop_is_exported_as_an_active_memory_loop() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdContent (
                ID TEXT PRIMARY KEY, rb_LocalFolderPath TEXT, OrgFolderPath TEXT,
                TrackNo INTEGER, DiscNo INTEGER, BitDepth INTEGER, DJPlayCount INTEGER,
                Analysed INTEGER, HotCueAutoLoad TEXT, DateCreated TEXT, ISRC TEXT, ContentLink INTEGER, BPM INTEGER,
                AnalysisDataPath TEXT, Length INTEGER, KeyID TEXT, ImagePath TEXT
             );
             CREATE TABLE djmdCue (
                ContentID TEXT, Kind INTEGER, InMsec INTEGER, OutMsec INTEGER,
                Color INTEGER, ColorTableIndex INTEGER, Comment TEXT, ActiveLoop INTEGER,
                BeatLoopSize INTEGER, rb_local_deleted INTEGER
             );
             INSERT INTO djmdContent (ID, BPM) VALUES ('7', 12800);
             INSERT INTO djmdCue VALUES
                ('7', 4, 300000, 301875, 2, 0, 'Safety', 0, 262145, 0),
                ('7', 0, 60000, 61875, 255, 0, '', 0, 262145, 0),
                ('7', 5, 90000, -1, -1, 21, '', 0, 0, 0);",
        )
        .unwrap();

        let extras = track_extras(&conn, &["7".to_owned()]).unwrap();
        let cues = &extras.get("7").unwrap().cues;
        assert_eq!(cues.len(), 3, "the Active Loop is not dropped");
        let active: Vec<_> = cues.iter().filter(|cue| cue.active_loop).collect();
        assert_eq!(active.len(), 1);
        assert_eq!(
            (active[0].kind, active[0].time_ms, active[0].loop_time_ms, active[0].color_id),
            (4, 300_000, Some(301_875), 3),
            "Color 2 (Orange) is colour row 3"
        );
        let sections = rbl_anlz::cues::sections(cues, false);
        assert_eq!(sections[1].payload.len(), 2 * 56, "both memory loops in the memory list");
    }

    /// #617: a memory cue goes to the stick one colour row up from its
    /// `Color`, as rekordbox 7.2.19's `convert_cue_to_extPointdata`
    /// @0x1009bd51c writes it: Pink (0) is row 1, Purple (7) row 8, and
    /// none, 255 or rekordbox's -1, row 0. Pink went out as none and every
    /// other colour as the one before it.
    #[test]
    fn a_memory_cue_goes_to_the_stick_one_colour_row_up() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdContent (
                ID TEXT PRIMARY KEY, rb_LocalFolderPath TEXT, OrgFolderPath TEXT,
                TrackNo INTEGER, DiscNo INTEGER, BitDepth INTEGER, DJPlayCount INTEGER,
                Analysed INTEGER, HotCueAutoLoad TEXT, DateCreated TEXT, ISRC TEXT, ContentLink INTEGER, BPM INTEGER,
                AnalysisDataPath TEXT, Length INTEGER, KeyID TEXT, ImagePath TEXT
             );
             CREATE TABLE djmdCue (
                ContentID TEXT, Kind INTEGER, InMsec INTEGER, OutMsec INTEGER,
                Color INTEGER, ColorTableIndex INTEGER, Comment TEXT, ActiveLoop INTEGER,
                BeatLoopSize INTEGER, rb_local_deleted INTEGER
             );
             INSERT INTO djmdContent (ID, BPM) VALUES ('7', 12800);
             INSERT INTO djmdCue VALUES
                ('7', 0, 1000, -1, 0, 0, '', 0, 0, 0),
                ('7', 0, 2000, -1, 1, 0, '', 0, 0, 0),
                ('7', 0, 3000, -1, 6, 0, '', 0, 0, 0),
                ('7', 0, 4000, -1, 7, 0, '', 0, 0, 0),
                ('7', 0, 5000, -1, 255, 0, '', 0, 0, 0),
                ('7', 0, 6000, -1, -1, 0, '', 0, 0, 0),
                ('7', 1, 7000, -1, -1, 21, '', 0, 0, 0);",
        )
        .unwrap();

        let extras = track_extras(&conn, &["7".to_owned()]).unwrap();
        let mut rows: Vec<(u32, u8)> =
            extras["7"].cues.iter().map(|cue| (cue.time_ms, cue.color_id)).collect();
        rows.sort_unstable();
        assert_eq!(
            rows,
            [(1000, 1), (2000, 2), (3000, 7), (4000, 8), (5000, 0), (6000, 0), (7000, 0)]
        );
        let ext = rbl_anlz::cues::sections(&extras["7"].cues, true);
        let memory = ext[3].as_cue_entries().unwrap();
        let mut written: Vec<u8> = memory.iter().map(|cue| cue.color_id).collect();
        written.sort_unstable();
        assert_eq!(written, [0, 0, 1, 2, 7, 8], "PCP2's byte at 0x1c");
    }

    /// #781, #782, #774: rekordbox libraries hold cues whose `InMsec` is
    /// negative (the reporter's "Integer -121 out of range at index 2" is
    /// this column, the third in the cue query). Reading it as `u32` failed
    /// the whole selection, so every sync estimate and sync stopped before
    /// any stick was looked at. The cue is kept, at the start of the track.
    #[test]
    fn a_cue_with_a_negative_position_does_not_stop_the_export() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdContent (
                ID TEXT PRIMARY KEY, rb_LocalFolderPath TEXT, OrgFolderPath TEXT,
                TrackNo INTEGER, DiscNo INTEGER, BitDepth INTEGER, DJPlayCount INTEGER,
                Analysed INTEGER, HotCueAutoLoad TEXT, DateCreated TEXT, ISRC TEXT, ContentLink INTEGER, BPM INTEGER,
                AnalysisDataPath TEXT, Length INTEGER, KeyID TEXT, ImagePath TEXT
             );
             CREATE TABLE djmdCue (
                ContentID TEXT, Kind INTEGER, InMsec INTEGER, OutMsec INTEGER,
                Color INTEGER, ColorTableIndex INTEGER, Comment TEXT, ActiveLoop INTEGER,
                BeatLoopSize INTEGER, rb_local_deleted INTEGER
             );
             INSERT INTO djmdContent (ID, BPM, TrackNo, DiscNo, BitDepth, DJPlayCount, Analysed)
                VALUES ('7', -12800, -1, -2, -16, -3, -23);
             INSERT INTO djmdCue VALUES
                ('7', 0, -121, -1, -1, 0, 'before the start', 0, 0, 0),
                ('7', 1, 5000, -1, -1, -5, '', 0, -1, 0),
                ('7', 5, 90000, -1, -1, 21, '', 0, 0, 0);",
        )
        .unwrap();

        let extras = track_extras(&conn, &["7".to_owned()]).unwrap();
        let cues = &extras["7"].cues;
        assert_eq!(cues.len(), 3, "no cue is dropped for its position");
        let mut times: Vec<u32> = cues.iter().map(|cue| cue.time_ms).collect();
        times.sort_unstable();
        assert_eq!(times, [0, 5000, 90_000], "-121 ms is the start of the track");
        let metadata = &extras["7"].metadata;
        assert_eq!(
            (metadata.track_number, metadata.disc_number, metadata.bit_depth, metadata.play_count),
            (0, 0, 0, 0),
            "negative counts read as none"
        );
    }

    /// #834: the library index reads any storage class in these columns, so
    /// a track whose cue holds a fraction or text where rekordbox writes an
    /// integer, or whose text column holds a blob, loads and can be put in a
    /// playlist. The export read rejected the same row and stopped every
    /// estimate and sync of a playlist holding it. It reads as a value now.
    #[test]
    fn a_row_the_library_loads_does_not_stop_the_export_for_its_storage_class() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdContent (
                ID TEXT PRIMARY KEY, rb_LocalFolderPath TEXT, OrgFolderPath TEXT,
                TrackNo INTEGER, DiscNo INTEGER, BitDepth INTEGER, DJPlayCount INTEGER,
                Analysed INTEGER, HotCueAutoLoad TEXT, DateCreated TEXT, ISRC TEXT, ContentLink INTEGER, BPM INTEGER,
                AnalysisDataPath TEXT, Length INTEGER, KeyID TEXT, ImagePath TEXT
             );
             CREATE TABLE djmdCue (
                ContentID TEXT, Kind INTEGER, InMsec INTEGER, OutMsec INTEGER,
                Color INTEGER, ColorTableIndex INTEGER, Comment TEXT, ActiveLoop INTEGER,
                BeatLoopSize INTEGER, rb_local_deleted INTEGER
             );
             INSERT INTO djmdContent (ID, BPM, rb_LocalFolderPath, HotCueAutoLoad, ISRC, AnalysisDataPath)
                VALUES ('9', 12800, CAST('/Music/a.mp3' AS BLOB), CAST('on' AS BLOB), X'00', CAST('/PIONEER/a.DAT' AS BLOB));
             INSERT INTO djmdCue VALUES
                ('9', 0, 1000, 'none', 'n/a', 0, CAST('Drop' AS BLOB), 'x', 0, 0),
                ('9', 4, 2000, 2500.5, 2.5, 0, '', 0, 0, 0),
                ('9', 1, 3000, -1, -1, 21, '', 1.5, 0, 0);",
        )
        .unwrap();

        let extras = track_extras(&conn, &["9".to_owned()]).unwrap();
        let track = &extras["9"];
        assert_eq!(track.alternate_paths, ["/Music/a.mp3"]);
        assert!(track.metadata.hot_cue_auto_load);
        assert_eq!(
            track.analysis.as_ref().unwrap().analysis_path,
            "/PIONEER/a.DAT"
        );
        let cue = |at: u32| track.cues.iter().find(|cue| cue.time_ms == at).unwrap();
        assert_eq!(track.cues.len(), 3, "no cue is dropped for its storage");
        assert_eq!(
            (
                cue(1000).loop_time_ms,
                cue(1000).color_id,
                cue(1000).active_loop,
                cue(1000).comment.as_str()
            ),
            (None, 0, false, "Drop"),
            "unreadable text is no end, no colour and no Active Loop"
        );
        assert_eq!(
            (cue(2000).loop_time_ms, cue(2000).color_id),
            (Some(2500), 3),
            "a fraction is its whole part"
        );
        assert!(cue(3000).active_loop, "an ActiveLoop of 1.5 is on");
    }

    #[test]
    fn an_active_beat_loop_without_an_out_point_is_exported_as_a_loop() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE djmdContent (
                ID TEXT PRIMARY KEY, rb_LocalFolderPath TEXT, OrgFolderPath TEXT,
                TrackNo INTEGER, DiscNo INTEGER, BitDepth INTEGER, DJPlayCount INTEGER,
                Analysed INTEGER, HotCueAutoLoad TEXT, DateCreated TEXT, ISRC TEXT, ContentLink INTEGER, BPM INTEGER,
                AnalysisDataPath TEXT, Length INTEGER, KeyID TEXT, ImagePath TEXT
             );
             CREATE TABLE djmdCue (
                ContentID TEXT, Kind INTEGER, InMsec INTEGER, OutMsec INTEGER,
                Color INTEGER, ColorTableIndex INTEGER, Comment TEXT, ActiveLoop INTEGER,
                BeatLoopSize INTEGER, rb_local_deleted INTEGER
             );
             INSERT INTO djmdContent (ID, BPM) VALUES ('42', 12800);
             INSERT INTO djmdCue VALUES
                ('42', 0, 27851, -1, 255, 0, 'CUE(Auto)', 1, 262145, 0),
                ('42', 1, 40000, 42000, -1, 21, '', 0, 0, 0),
                ('42', 2, 50000, -1, -1, 21, '', 0, 0, 0);",
        )
        .unwrap();

        let extras = track_extras(&conn, &["42".to_owned()]).unwrap();
        let cues = &extras.get("42").unwrap().cues;
        assert_eq!(cues.len(), 3);
        let active = cues.iter().find(|cue| cue.active_loop).unwrap();
        assert_eq!(active.time_ms, 27_851);
        assert_eq!(active.loop_time_ms, Some(29_726));
        assert_eq!((active.loop_numerator, active.loop_denominator), (4, 1));
        let sections = rbl_anlz::cues::sections(std::slice::from_ref(active), true);
        let exported = sections[3].as_cue_entries().unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].kind, 2, "PCP2 loop, not a plain CUE(Auto)");
        assert_eq!(exported[0].loop_time_ms, 29_726);
        assert_eq!(
            cues.iter().find(|cue| cue.kind == 1).unwrap().loop_time_ms,
            Some(42_000)
        );
        assert_eq!(
            cues.iter().find(|cue| cue.kind == 2).unwrap().loop_time_ms,
            None
        );
    }
}
