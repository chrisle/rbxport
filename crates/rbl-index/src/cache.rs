//! A snapshot of the loaded library, so a second start is not a second decrypt.
//!
//! Opening the real library costs about 680 ms in release and 1.4 s in debug,
//! and 543 ms of that is `SQLCipher` decrypting and handing back 38,681 rows.
//! Nothing about that gets faster: the work is the decryption. So the built
//! columns are written to disk once and read back whole, which turns the same
//! start into a sequential read of a few tens of megabytes.
//!
//! Format 10 includes lookup-table database IDs. A checksum over the
//! complete payload rejects accidental corruption; rank permutations and
//! column lengths are checked before the derived indexes can be used.
//!
//! # Staleness
//!
//! The snapshot is keyed to database identity, content version, schema and
//! format. File stamps are diagnostic only: checkpointing a WAL need not
//! invalidate the content. Prepared snapshots stay private until validated.
//!
//! # Trust
//!
//! The file is treated as untrusted input even though we wrote it: a truncated
//! or edited one must not panic or allocate wildly. Every length is checked
//! against what is actually left in the buffer before anything is reserved,
//! and any inconsistency returns `None`.

use std::io::Write;
use std::path::Path;

use crate::strings::{Interner, StrColumn};
use crate::{Cue, Cues, Library, Playlists, Row, TagCategory};

/// Bumped whenever the layout below changes. An older file is ignored, not
/// misread.
///
/// 2 added the My Tag categories. 3 added the cues: formats 1 and 2 left them
/// out, so every start that hit the snapshot — which is most of them — drew a
/// player with no cue markers and an empty HOT CUE list. 4 added whether each
/// playlist is a folder, and the histories: formats 1 to 3 left them out, so
/// every start that hit the snapshot had no Histories section at all.
/// 5 added the release year, and each playlist's attribute and rule: format
/// 4 knew only whether a playlist was a folder, so an intelligent playlist
/// read from the snapshot opened empty. 7 added which database the snapshot
/// was built from: formats 1 to 6 keyed on the change counter alone, so a
/// different `master.db` with the same counter — a test fixture rebuilt
/// under another folder — was served the old one's file paths. 9 adds file
/// metadata, derived indexes and a checksum; earlier caches rebuild once. 10
/// preserves the database IDs of named lookup rows for Link Export. 11 adds
/// the columns behind the remaining sortable browser headings and their
/// ranks. 12 adds which My Tags each track carries: formats 1 to 11 left
/// them out, so an intelligent playlist on a My Tag opened empty. 13
/// resolves a drive library's track paths through `BaseDBDrive` /
/// `CurrentDBDrive`: formats 1 to 12 kept the stored `FolderPath`, so a
/// drive that now mounts under another name kept serving its old paths.
/// 14 reads a cloud-shared track uploaded from this library's device from
/// its `OrgFolderPath`, as rekordbox does: formats 1 to 13 kept the
/// `/contents_` path, so such a track played as missing.
/// 15 falls back to a cloud-shared track's Dropbox copy when its local copy
/// is gone, and stores each such track's path columns so a start served from
/// the snapshot looks for the file again (issue #340): format 14 kept the
/// gone `OrgFolderPath`, and nothing in the snapshot could tell it had gone.
/// 16 stores each memory cue's own colour (`djmdCue.Color`), which the
/// browser's row preview draws (issue #533).
/// 17 stores each My Tag's id beside its name, which the track filter's tag
/// columns match tracks by (issue #779).
/// 18 keeps the Analysis Lock bit (0x80) in the analysed column, which the
/// browser's lock icon reads (issue #1192).
/// 19 keeps sparse other-device and local download flags for missing-file scans.
/// 20 stores cues on rbxport's true-audio timeline: earlier snapshots kept the
/// raw rekordbox MP3 timeline values, which are 1,105 + optional 1,152 frames
/// later and played/sought late after the decoder began trimming the declared
/// MP3 delay.
pub const FORMAT: u32 = 20;

const MAGIC: &[u8; 4] = b"RBLX";

/// What a snapshot was built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint {
    pub format: u32,
    pub db_len: u64,
    pub db_modified_ns: i64,
    pub wal_len: u64,
    pub wal_modified_ns: i64,
    pub db_version: u32,
    /// The library's own change counter: `MAX(rb_local_usn)` across the tables
    /// we read, with the live row count.
    ///
    /// This is what makes the snapshot usable at all while rekordbox is open.
    /// rekordbox touches the write-ahead log constantly — checkpointing, its
    /// own bookkeeping — so keying on the file alone missed on every start it
    /// was running for, which is most of them. The counter only moves when a
    /// row actually changes.
    pub content: u64,
    /// Which database: a hash of the `master.db` path. Two libraries can
    /// share a change counter — the same fixture built twice under different
    /// folders does, row for row — and a snapshot of one must not stand in
    /// for the other.
    pub database: u64,
}

impl Fingerprint {
    /// Reads the fingerprint of a `master.db` and its write-ahead log.
    ///
    /// A missing WAL is normal — rekordbox removes it on a clean exit — and
    /// records as zeroes rather than as a failure.
    #[must_use]
    pub fn of(master_db: &Path, db_version: u32, content: u64) -> Option<Self> {
        let (db_len, db_modified_ns) = stamp(master_db)?;
        let wal = master_db.with_extension(
            master_db
                .extension()
                .map_or_else(|| "db-wal".to_owned(), |e| format!("{}-wal", e.to_string_lossy())),
        );
        let (wal_len, wal_modified_ns) = stamp(&wal).unwrap_or((0, 0));
        Some(Self {
            format: FORMAT,
            db_len,
            db_modified_ns,
            wal_len,
            wal_modified_ns,
            db_version,
            content,
            database: database_id(master_db),
        })
    }
}

/// A stable hash of a database's path (FNV-1a over its bytes), the same
/// across runs and builds, which the standard hasher does not promise.
fn database_id(master_db: &Path) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    master_db
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(OFFSET, |h, &b| (h ^ u64::from(b)).wrapping_mul(PRIME))
}

fn stamp(path: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    // Nanoseconds: a second's resolution would miss two writes in the same
    // second, which is exactly what rekordbox does.
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_nanos()).ok())
        .unwrap_or(0);
    Some((meta.len(), modified))
}

// ------------------------------------------------------------------ writing

// Batch scalar fields for CRC and I/O. Large string arenas bypass the
// buffer entirely, so saving never needs a second snapshot-sized allocation.
const CHUNK: usize = 64 * 1024;

struct Writer<'a> {
    buffer: Vec<u8>,
    crc: crc32fast::Hasher,
    emit: &'a mut dyn FnMut(&[u8]),
}

impl Writer<'_> {
    fn flush(&mut self) {
        if !self.buffer.is_empty() {
            self.crc.update(&self.buffer);
            (self.emit)(&self.buffer);
            self.buffer.clear();
        }
    }

    fn raw(&mut self, data: &[u8]) {
        if data.len() > CHUNK - self.buffer.len() {
            self.flush();
        }
        if data.len() >= CHUNK {
            self.crc.update(data);
            (self.emit)(data);
        } else {
            self.buffer.extend_from_slice(data);
        }
    }

    fn u32(&mut self, v: u32) {
        self.raw(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.raw(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.raw(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u64(v.len() as u64);
        self.raw(v);
    }
    fn u64s(&mut self, v: &[u64]) {
        self.u64(v.len() as u64);
        for &x in v {
            self.raw(&x.to_le_bytes());
        }
    }
    fn u32s(&mut self, v: &[u32]) {
        self.u64(v.len() as u64);
        for &x in v {
            self.raw(&x.to_le_bytes());
        }
    }
    fn u16s(&mut self, v: &[u16]) {
        self.u64(v.len() as u64);
        for &x in v {
            self.raw(&x.to_le_bytes());
        }
    }
    fn strings(&mut self, column: &StrColumn) {
        let (bytes, spans) = column.raw();
        self.bytes(bytes);
        self.u64(spans.len() as u64);
        for (start, len) in spans {
            self.raw(&start.to_le_bytes());
            self.raw(&len.to_le_bytes());
        }
    }
    fn interner(&mut self, interner: &Interner) {
        let (names, folded) = interner.parts();
        self.strings(names);
        self.strings(folded);
    }
}

/// Serialises a loaded library.
#[must_use]
pub fn encode(library: &Library, fingerprint: Fingerprint) -> Vec<u8> {
    let mut bytes = Vec::new();
    stream(library, fingerprint, &mut |chunk| bytes.extend_from_slice(chunk));
    bytes
}

#[allow(clippy::too_many_lines, reason = "one column after another; splitting it would only hide the order")]
fn stream(library: &Library, fingerprint: Fingerprint, emit: &mut dyn FnMut(&[u8])) {
    let mut w = Writer { buffer: Vec::with_capacity(CHUNK), crc: crc32fast::Hasher::new(), emit };
    w.raw(MAGIC);
    w.u32(fingerprint.format);
    w.u64(fingerprint.db_len);
    w.i64(fingerprint.db_modified_ns);
    w.u64(fingerprint.wal_len);
    w.i64(fingerprint.wal_modified_ns);
    w.u32(fingerprint.db_version);
    w.u64(fingerprint.content);
    w.u64(fingerprint.database);

    w.u64(library.len() as u64);
    w.u64s(&library.ids);
    for column in [
        &library.title,
        &library.title_folded,
        &library.comment,
        &library.search_extra[0], &library.search_extra[1], &library.search_extra[2],
        &library.search_extra[3], &library.search_extra[4],
        &library.folder_path,
        &library.file_name,
        &library.analysis_path,
        &library.artwork_path,
        &library.date_added,
        &library.release_date,
    ] {
        w.strings(column);
    }
    for column in [
        &library.artist,
        &library.album,
        &library.genre,
        &library.label,
        &library.key,
        &library.bpm_x100,
        &library.length_sec,
    ] {
        w.u32s(column);
    }
    w.bytes(&library.rating);
    w.bytes(&library.color);
    w.u16s(&library.play_count);
    w.bytes(&library.analysed);
    w.u16s(&library.year);
    for interner in [
        &library.artists,
        &library.albums,
        &library.genres,
        &library.labels,
        &library.keys,
    ] {
        w.interner(interner);
    }
    for ids in [
        &library.artist_ids,
        &library.album_ids,
        &library.genre_ids,
        &library.label_ids,
    ] {
        w.u32s(ids);
    }

    write_lists(&mut w, &library.playlists());
    // Format 4: the histories, the same shape as the playlists.
    write_lists(&mut w, &library.histories());
    // Format 6: the Tag List's rows.
    w.u32s(&library.tag_list());

    // Format 2: the My Tag categories, a string column per category whose
    // first row is the category's own name.
    w.u64(library.my_tags().len() as u64);
    for category in library.my_tags() {
        let mut column = StrColumn::with_capacity(category.tags.len() + 1, 64);
        column.push(&category.name);
        for tag in &category.tags {
            column.push(tag);
        }
        w.strings(&column);
        // Format 17: the tags' ids, as `u32` bit patterns.
        let ids: Vec<u32> = category.ids.iter().map(|&id| id.cast_unsigned()).collect();
        w.u32s(&ids);
    }

    // Format 3: cues, as five columns rather than a struct per cue, so a
    // damaged length is caught by `count` the same way every other column's is.
    let table = library.cues();
    let (cues, index) = table.parts();
    w.u64(cues.len() as u64);
    for cue in cues {
        w.u32(cue.id);
    }
    for cue in cues {
        w.u32(cue.position_ms);
    }
    for cue in cues {
        w.u32(cue.out_ms);
    }
    for cue in cues {
        w.raw(&[cue.kind]);
    }
    for cue in cues {
        w.raw(&[cue.colour]);
    }
    for cue in cues {
        w.raw(&[cue.memory_colour.unwrap_or(u8::MAX)]);
    }
    w.u32s(index);
    drop(table);
    // Format 9 stores derived columns so a warm launch does not sort the
    // collection again. The checksum covers both source and derived data.
    w.u32s(&library.bitrate);
    w.u32s(&library.sample_rate);
    w.u64s(&library.file_size);
    // Format 11: the remaining sortable browser columns.
    w.u32s(&library.track_number);
    w.u16s(&library.disc_no);
    w.bytes(&library.file_type);
    w.u16s(&library.bit_depth);
    w.bytes(&library.publish);
    w.strings(&library.lyricist);
    w.strings(&library.date_created);
    w.strings(&library.message);
    w.u64(library.ranks.len() as u64);
    for rank in &library.ranks { w.u32s(rank); }
    w.strings(&library.search);
    // Format 12: each track's My Tags, as bounds and ids (bit-cast to u32).
    let (bounds, keys) = library.my_tag_parts();
    w.u32s(bounds);
    w.u32s(&keys.iter().map(|&k| u32::from_ne_bytes(k.to_ne_bytes())).collect::<Vec<_>>());
    // Format 15: the path columns of the cloud-shared tracks, as columns.
    let cloud = &library.cloud_paths;
    w.u32s(&cloud.iter().map(|(row, _)| *row).collect::<Vec<_>>());
    let field: [fn(&rbl_db::StoredPath) -> &str; 3] =
        [|p| &p.folder_path, |p| &p.org_folder_path, |p| &p.device_id];
    for field in field {
        let mut column = StrColumn::with_capacity(cloud.len(), cloud.len() * 64);
        for (_, stored) in cloud {
            column.push(field(stored));
        }
        w.strings(&column);
    }
    w.u64s(&cloud.iter().map(|(_, p)| p.content_link.cast_unsigned()).collect::<Vec<_>>());
    w.u64s(&cloud.iter().map(|(_, p)| p.service_id.cast_unsigned()).collect::<Vec<_>>());
    w.u32s(&library.other_device);
    w.u32s(&library.downloaded_here);
    w.flush();
    (w.emit)(&w.crc.finalize().to_le_bytes());
}

// ------------------------------------------------------------------ reading

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let slice = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(slice)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    /// How many elements of `size` bytes a length claims, refused if the file
    /// does not actually hold that many. This is what stops a corrupt length
    /// reserving gigabytes.
    fn count(&mut self, size: usize) -> Option<usize> {
        let claimed = usize::try_from(self.u64()?).ok()?;
        let needed = claimed.checked_mul(size)?;
        (self.data.len().checked_sub(self.at)? >= needed).then_some(claimed)
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.count(1)?;
        Some(self.take(n)?.to_vec())
    }
    fn u64s(&mut self) -> Option<Vec<u64>> {
        let n = self.count(8)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.u64()?);
        }
        Some(out)
    }
    fn u32s(&mut self) -> Option<Vec<u32>> {
        let n = self.count(4)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.u32()?);
        }
        Some(out)
    }
    fn u16s(&mut self) -> Option<Vec<u16>> {
        let n = self.count(2)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(u16::from_le_bytes(self.take(2)?.try_into().ok()?));
        }
        Some(out)
    }
    fn strings(&mut self) -> Option<StrColumn> {
        let bytes = self.bytes()?;
        let n = self.count(8)?;
        // Each row starts where the previous row ended. Reject damaged
        // snapshots before discarding the redundant start offsets.
        let mut ends = Vec::with_capacity(n);
        let mut end = 0_u32;
        for _ in 0..n {
            if self.u32()? != end {
                return None;
            }
            end = end.checked_add(self.u32()?)?;
            ends.push(end);
        }
        if end as usize != bytes.len() {
            return None;
        }
        Some(StrColumn::from_raw(bytes, ends))
    }
    fn interner(&mut self) -> Option<Interner> {
        Some(Interner::from_parts(self.strings()?, self.strings()?))
    }
}

/// Rebuilds a library from a snapshot, or `None` if it does not match.
///
/// A mismatched fingerprint, an unknown format, and a damaged file are all the
/// same answer: read the library properly instead.
#[must_use]
#[allow(clippy::too_many_lines, reason = "mirrors `encode` column for column")]
pub fn decode(data: &[u8], want: Fingerprint) -> Option<Library> {
    let end = data.len().checked_sub(4)?;
    let checksum = u32::from_le_bytes(data.get(end..)?.try_into().ok()?);
    if crc32fast::hash(data.get(..end)?) != checksum { return None; }
    let data = data.get(..end)?;
    let mut r = Reader { data, at: 0 };
    if r.take(4)? != MAGIC {
        return None;
    }
    let found = Fingerprint {
        format: r.u32()?,
        db_len: r.u64()?,
        db_modified_ns: r.i64()?,
        wal_len: r.u64()?,
        wal_modified_ns: r.i64()?,
        db_version: r.u32()?,
        content: r.u64()?,
        database: r.u64()?,
    };
    // The file stamps are recorded but deliberately not compared: rekordbox
    // rewrites the WAL without changing a single row, and refusing the
    // snapshot for that made it useless whenever rekordbox was open. What must
    // match is the database, the content counter, the schema, and the format.
    if found.format != FORMAT || found.format != want.format
        || found.db_version != want.db_version
        || found.content != want.content
        || found.database != want.database
    {
        return None;
    }

    let mut lib = Library::default();
    let count = usize::try_from(r.u64()?).ok()?;
    lib.ids = r.u64s()?;
    lib.title = r.strings()?;
    lib.title_folded = r.strings()?;
    lib.comment = r.strings()?;
    for column in &mut lib.search_extra { *column = r.strings()?; }
    lib.folder_path = r.strings()?;
    lib.file_name = r.strings()?;
    lib.analysis_path = r.strings()?;
    lib.artwork_path = r.strings()?;
    lib.date_added = r.strings()?;
    lib.release_date = r.strings()?;
    lib.artist = r.u32s()?;
    lib.album = r.u32s()?;
    lib.genre = r.u32s()?;
    lib.label = r.u32s()?;
    lib.key = r.u32s()?;
    lib.bpm_x100 = r.u32s()?;
    lib.length_sec = r.u32s()?;
    lib.rating = r.bytes()?;
    lib.color = r.bytes()?;
    lib.play_count = r.u16s()?;
    lib.analysed = r.bytes()?;
    lib.year = r.u16s()?;
    lib.artists = r.interner()?;
    lib.albums = r.interner()?;
    lib.genres = r.interner()?;
    lib.labels = r.interner()?;
    lib.keys = r.interner()?;
    lib.artist_ids = r.u32s()?;
    lib.album_ids = r.u32s()?;
    lib.genre_ids = r.u32s()?;
    lib.label_ids = r.u32s()?;

    let playlists = read_lists(&mut r)?;
    let histories = read_lists(&mut r)?;
    let tag_list = r.u32s()?;

    let categories = r.count(8)?;
    let mut my_tags = Vec::with_capacity(categories);
    for _ in 0..categories {
        let column = r.strings()?;
        if column.is_empty() {
            return None;
        }
        let ids = r.u32s()?;
        if ids.len() != column.len() - 1 {
            return None;
        }
        my_tags.push(TagCategory {
            name: column.get(0).to_owned(),
            tags: (1..column.len()).map(|i| column.get(i).to_owned()).collect(),
            ids: ids.into_iter().map(u32::cast_signed).collect(),
        });
    }

    // Fourteen bytes a cue: the length is checked against the file once for
    // all five columns before any of them is reserved.
    let cue_count = r.count(14)?;
    let mut cues = Vec::with_capacity(cue_count);
    for _ in 0..cue_count {
        cues.push(Cue { id: r.u32()?, ..Cue::default() });
    }
    for cue in &mut cues {
        cue.position_ms = r.u32()?;
    }
    for cue in &mut cues {
        cue.out_ms = r.u32()?;
    }
    for cue in &mut cues {
        cue.kind = *r.take(1)?.first()?;
    }
    for cue in &mut cues {
        cue.colour = *r.take(1)?.first()?;
    }
    for cue in &mut cues {
        cue.memory_colour = r.take(1)?.first().copied().filter(|value| *value <= 7);
    }
    let cue_index = r.u32s()?;

    // Every per-row column has to be the same length, or a row index valid for
    // one would be out of range for another.
    if lib.ids.len() != count
        || lib.title.len() != count
        || lib.artist.len() != count
        || lib.rating.len() != count
        || lib.play_count.len() != count
        || lib.artist_ids.len() != lib.artists.len()
        || lib.album_ids.len() != lib.albums.len()
        || lib.genre_ids.len() != lib.genres.len()
        || lib.label_ids.len() != lib.labels.len()
        || cue_index.len() != count + 1
    {
        return None;
    }
    // A slice bound past the cue array would be clamped to nothing by
    // `Cues::of`, but a bound out of order would hand a track another's cues.
    let mut previous = 0;
    for &bound in &cue_index {
        if bound < previous || bound as usize > cues.len() {
            return None;
        }
        previous = bound;
    }
    lib.set_count(count);
    lib.set_cues(Cues::from_parts(cues, cue_index));
    lib.set_playlists(playlists);
    lib.set_histories(histories);
    // A row past the end would be a track that is not there.
    if tag_list.iter().any(|&row| row as usize >= count) {
        return None;
    }
    lib.set_tag_list(tag_list);
    lib.set_my_tags(my_tags);
    lib.bitrate = r.u32s()?;
    lib.sample_rate = r.u32s()?;
    lib.file_size = r.u64s()?;
    lib.track_number = r.u32s()?;
    lib.disc_no = r.u16s()?;
    lib.file_type = r.bytes()?;
    lib.bit_depth = r.u16s()?;
    lib.publish = r.bytes()?;
    lib.lyricist = r.strings()?;
    lib.date_created = r.strings()?;
    lib.message = r.strings()?;
    if r.u64()? != crate::SortColumn::ALL.len() as u64 { return None; }
    for _ in crate::SortColumn::ALL {
        let rank = r.u32s()?;
        if rank.len() != count { return None; }
        let mut seen = vec![false; count];
        for &position in &rank {
            let slot = seen.get_mut(position as usize)?;
            if *slot { return None; }
            *slot = true;
        }
        lib.ranks.push(rank);
    }
    lib.search = r.strings()?;
    let tag_bounds = r.u32s()?;
    let tag_keys = r.u32s()?.into_iter().map(|k| i32::from_ne_bytes(k.to_ne_bytes())).collect();
    if !lib.set_my_tag_parts(tag_bounds, tag_keys) {
        return None;
    }
    let cloud_rows = r.u32s()?;
    let (folder, org, device) = (r.strings()?, r.strings()?, r.strings()?);
    let (links, services) = (r.u64s()?, r.u64s()?);
    lib.other_device = r.u32s()?;
    lib.downloaded_here = r.u32s()?;
    for rows in [&cloud_rows, &lib.other_device, &lib.downloaded_here] {
        if rows.last().is_some_and(|&row| row as usize >= count) || rows.windows(2).any(|pair| pair[0] >= pair[1]) {
            return None;
        }
    }
    let n = cloud_rows.len();
    if [folder.len(), org.len(), device.len(), links.len(), services.len()] != [n; 5]
    {
        return None;
    }
    lib.cloud_paths = cloud_rows
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            (row, rbl_db::StoredPath {
                folder_path: folder.get(i).to_owned(),
                org_folder_path: org.get(i).to_owned(),
                content_link: links[i].cast_signed(),
                service_id: services[i].cast_signed(),
                device_id: device.get(i).to_owned(),
            })
        })
        .collect();
    if lib.search.len() != count || lib.bitrate.len() != count
        || lib.sample_rate.len() != count || lib.file_size.len() != count
        || lib.track_number.len() != count || lib.disc_no.len() != count
        || lib.file_type.len() != count || lib.bit_depth.len() != count
        || lib.publish.len() != count || lib.lyricist.len() != count
        || lib.date_created.len() != count || lib.message.len() != count
        || r.at != data.len() { return None; }
    Some(lib)
}

/// A decoded snapshot is private until the live database validates its key.
pub struct Prepared {
    fingerprint: Fingerprint,
    library: Library,
}

impl Prepared {
    pub fn validated(self, want: Fingerprint) -> Option<Library> {
        let found = self.fingerprint;
        (found.format == want.format && found.db_version == want.db_version
            && found.content == want.content && found.database == want.database)
            .then_some(self.library)
    }
}

/// Read and decode concurrently with opening/checking the encrypted database.
/// Callers must validate the returned snapshot before publishing it.
pub fn prepare(path: &Path) -> Option<Prepared> {
    let data = std::fs::read(path).ok()?;
    let mut r = Reader { data: &data, at: 0 };
    if r.take(4)? != MAGIC { return None; }
    let fingerprint = Fingerprint {
        format: r.u32()?, db_len: r.u64()?, db_modified_ns: r.i64()?,
        wal_len: r.u64()?, wal_modified_ns: r.i64()?, db_version: r.u32()?,
        content: r.u64()?, database: r.u64()?,
    };
    Some(Prepared { fingerprint, library: decode(&data, fingerprint)? })
}

/// Writes a snapshot to the caller's cache directory, atomically.
///
/// A half-written file that happened to carry a matching fingerprint would be
/// read as a library, so the bytes land under a temporary name and are renamed
/// into place once complete.
pub fn save(path: &Path, library: &Library, fingerprint: Fingerprint) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    rbl_core::durable::write_with(path, |file| {
        let mut result = Ok(());
        stream(library, fingerprint, &mut |chunk| {
            if result.is_ok() {
                result = file.write_all(chunk);
            }
        });
        result
    })
}

/// Reads a snapshot, if there is a matching one.
#[must_use]
pub fn load(path: &Path, fingerprint: Fingerprint) -> Option<Library> {
    decode(&std::fs::read(path).ok()?, fingerprint)
}

/// One list tree — the playlists or the histories — in the snapshot.
fn write_lists(w: &mut Writer<'_>, lists: &Playlists) {
    w.u64s(&lists.ids);
    w.strings(&lists.names);
    w.u32s(&lists.parent);
    w.u32s(&lists.seq);
    w.bytes(&lists.attribute);
    w.strings(&lists.smart);
    w.u64(lists.members.len() as u64);
    for members in &lists.members {
        w.u32s(members);
    }
}

fn read_lists(r: &mut Reader<'_>) -> Option<Playlists> {
    let mut lists = Playlists {
        ids: r.u64s()?,
        names: r.strings()?,
        parent: r.u32s()?,
        seq: r.u32s()?,
        attribute: r.bytes()?,
        smart: r.strings()?,
        members: Vec::new(),
    };
    let count = r.count(8)?;
    lists.members = Vec::with_capacity(count);
    for _ in 0..count {
        lists.members.push(r.u32s()? as Vec<Row>);
    }
    Some(lists)
}
