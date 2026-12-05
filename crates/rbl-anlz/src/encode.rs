//! Waveform payloads from band columns, and whole analysis files from a
//! track's analysis.
//!
//! The encodings are the ones the app's own drawing reads (`src/canvas/
//! waveform.ts`) and `rbl-link` serves to players, written back the other
//! way:
//!
//! - `PWAV`, `PWV2`, `PWV3`: one byte a column, five bits of height and
//!   three of "whiteness" — how much of the column is treble.
//! - `PWV4`: six bytes a column, the first the raw peak out of 127 and the
//!   last three the red, green and blue, which track the low, mid and high
//!   bands [OBS]. This fallback author leaves the two local summary fields
//!   zero; [`with_device_preview`] supplies their device-export values.
//! - `PWV5`: a big-endian `u16` a column, `rrrgggbbbhhhhh00`, red, green
//!   and blue again the low, mid and high bands [OBS].
//! - `PWV6`, `PWV7`: three bytes a column, low, mid and high out of 127.
//!
//! `PWAV` is 400 columns and `PWV2` 100; `PWV4` and `PWV6` are 1,200; the
//! scrolling `PWV3`, `PWV5` and `PWV7` are 150 a second [OBS]. A coarser
//! peak preview uses the loudest column of each bucket. `PWV6` uses an
//! independent energy envelope when supplied to [`author_with_overview`].
//!
//! The preview heights (`PWAV`, `PWV2`) come from the three bands; the
//! scrolling details' (`PWV3`, `PWV5`) from the column's sample peak, on
//! rekordbox's squared curve — see [`detail_height`]. The bands are not all
//! written at one scale: `PWV6` takes [`band`], while `PWV7` keeps the full
//! seven-bit detail range; `PWV4`'s colour channels a weighted seven-bit
//! narrowing, `PWV5`'s a colour normalised to its strongest band. Each of
//! those is what rekordbox's own files hold; see the functions for the
//! measurements.

use rbl_core::FourCc;

use crate::write::{beat_grid_section, AnlzBuilder};
use crate::{Anlz, Beat, Section};

/// One column of the analysed waveform, every value out of 255.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BandColumn {
    pub low: u8,
    pub mid: u8,
    pub high: u8,
    /// The column's overall peak. `PWV4`'s first byte, and nothing else:
    /// the height the other sections draw comes from the bands — see
    /// [`band_height`].
    pub peak: u8,
}

/// Columns in the overview waveforms `PWV4` and `PWV6`.
pub const OVERVIEW_COLUMNS: usize = 1200;
/// Columns in the `PWAV` preview.
pub const PREVIEW_COLUMNS: usize = 400;
/// Columns in the `PWV2` tiny preview.
pub const TINY_COLUMNS: usize = 100;

/// `n` columns from any number: the loudest column of each bucket.
#[must_use]
pub fn resample(columns: &[BandColumn], n: usize) -> Vec<BandColumn> {
    if n == 0 {
        return Vec::new();
    }
    if columns.is_empty() {
        return vec![BandColumn::default(); n];
    }
    let mut out = Vec::with_capacity(n);
    for bucket in 0..n {
        let start = bucket * columns.len() / n;
        let end = ((bucket + 1) * columns.len() / n).max(start + 1).min(columns.len());
        let mut loudest = BandColumn::default();
        for column in columns.get(start..end).unwrap_or(&[]) {
            loudest.low = loudest.low.max(column.low);
            loudest.mid = loudest.mid.max(column.mid);
            loudest.high = loudest.high.max(column.high);
            loudest.peak = loudest.peak.max(column.peak);
        }
        out.push(loudest);
    }
    out
}

/// Legacy peak-derived `PWV6` scale, used only when no independent overview
/// is supplied. The production analyser supplies its own energy envelope.
///
/// A band here is the peak of the filtered signal over the column, which on
/// a loud master sits near the top of its range almost everywhere. Written
/// at the field's full scale that draws as a solid block with its top cut
/// off — every column the same height. rekordbox's own values sit far
/// lower: on the nine files of `RBX-BPM-MULTIBPM-TEST`, analysed by
/// rekordbox and by this, ours were 2.9x its across all three bands before
/// this and are 0.96x its (0.68 to 1.23) after [OBS 7.2.11].
///
/// This is `PWV6`'s scale and not the format's: `PWV7` and `PWV4`'s colour
/// channels carry the same bands about three times hotter, reaching the
/// full 127 on every one of those nine tracks, and the canvas reads both
/// against 127 (`BAND_FULL_SCALE` in `src/canvas/waveform.ts`).
const BAND_FULL_SCALE: u32 = 44;

/// A band magnitude 0..=255 as the `PWV6` overview carries it.
fn band(value: u8) -> u8 {
    u8::try_from(u32::from(value) * BAND_FULL_SCALE / 255).unwrap_or(0)
}

/// The tallest height each five-bit tag writes, of the 31 the field allows.
///
/// The three do not share a ceiling. Over the nine reference tracks,
/// rekordbox's `PWV3` and `PWV5` reach exactly 31 on every one of them, its
/// `PWAV` tops out at 24-25 and never higher, and its `PWV2` at 14-15
/// [OBS 7.2.11] - the last matching the older reading that no `PWV2` byte
/// of 150 reference files exceeds 15. So the preview tags are drawn into
/// less than the field holds and the two detail tags into all of it.
const PWAV_CEILING: u32 = 25;
const PWV2_CEILING: u32 = 15;
const DETAIL_CEILING: u32 = 31;

/// A preview column's drawn height, up to `ceiling`.
///
/// The loudest of the three bands, not the column's raw sample peak taken
/// linearly: on a loud master the peak over a whole preview bucket, the
/// byte rekordbox writes as `PWV4`'s height and the one ours already
/// matches, is pinned at full scale for most of the track, while the
/// `PWAV` heights it draws keep their dynamics, sitting at 10-21 of its 25
/// [OBS 7.2.11]. Taking that peak put every column at the top: a solid
/// block. The scrolling details, whose 1/150 s columns are short enough to
/// keep the peak's dynamics, use [`detail_height`] instead.
fn band_height(column: BandColumn, ceiling: u32) -> u32 {
    let loudest = u32::from(band(column.low).max(band(column.mid)).max(band(column.high)));
    (loudest * ceiling / BAND_FULL_SCALE).min(ceiling)
}

/// A scrolling detail column's height, 0..=31: the column's sample peak
/// squared, rounded into the five bits.
///
/// rekordbox's `PWV3` height is `round(31 * (peak / 255)^2)` of the same
/// 1/150 s sample peak this analysis takes: against it over eleven
/// rekordbox-analysed tracks (three of them not used to find the curve)
/// the mean error is 0.14 to 0.42 of a step, where the band-derived
/// height it replaces was 2.6 to 4.8 out, its 95th percentile 16-28 of 31
/// where rekordbox's is 21-31 [OBS 7.2.11, issue #158].
/// rekordbox's `PWV5` height is the same as its `PWV3` on 63-93% of
/// columns, differing either way on the rest, so the one curve serves both.
fn detail_height(column: BandColumn) -> u32 {
    const FULL: u32 = 255 * 255;
    let peak = u32::from(column.peak);
    ((DETAIL_CEILING * peak * peak + FULL / 2) / FULL).min(DETAIL_CEILING)
}

/// The one-byte encoding: `height` in the low five bits, whiteness above.
fn mono_byte(column: BandColumn, height: u32) -> u8 {
    let total = u32::from(column.low) + u32::from(column.mid) + u32::from(column.high);
    let whiteness = (u32::from(column.high) * 7 + total / 2).checked_div(total).unwrap_or(0);
    u8::try_from((whiteness.min(7) << 5) | height.min(DETAIL_CEILING)).unwrap_or(0)
}

/// The lowest height rekordbox writes in each preview tag. A silent column
/// is not 0: over 1,558 rekordbox 7 `.DAT` files of a USB export, the
/// smallest `PWAV` height is 2 in 1,552 of them and never lower, and the
/// smallest `PWV2` byte is 1 in 1,143 and never 0 [OBS, issue #278].
///
/// Players read 0 as "not analysed yet": the Nexus firmware's preview check
/// (`TotalWaveWacher_CheckWaveDataComplete`, below) reports a preview with a
/// zero column as incomplete, and the player then builds its own from the
/// audio and saves it over the stick's [static].
const PWAV_FLOOR: u8 = 2;
const PWV2_FLOOR: u8 = 1;

/// `PWAV`: 400 columns, one byte each, the height at least [`PWAV_FLOOR`].
#[must_use]
pub fn pwav(columns: &[BandColumn]) -> Vec<u8> {
    resample(columns, PREVIEW_COLUMNS).into_iter().map(|c| device_preview_byte(mono_byte(c, band_height(c, PWAV_CEILING)))).collect()
}

/// `PWV2`: 100 columns, one byte each: the height alone, 1..=15.
///
/// Unlike `PWAV`, rekordbox puts no whiteness above the height here: no
/// `PWV2` byte in 1,590 rekordbox-written `.DAT` files (a rekordbox 7 USB
/// export and a rekordbox 7 share tree) is above 15 [OBS, issue #278]. Players
/// depend on that. The Nexus player firmware checks the 900-byte preview it
/// loads and throws all of it away, `PWAV` with it, when any `PWV2` byte is
/// above 15 (`TotalWaveWacher_CheckWaveDataComplete` at `0x000d7c18`, XDJ-RX2
/// 1.43, which shares the XDJ-1000MK2's code base) [static]. See
/// [`with_device_preview`] for files already written with whiteness.
#[must_use]
pub fn pwv2(columns: &[BandColumn]) -> Vec<u8> {
    resample(columns, TINY_COLUMNS).into_iter().map(tiny_preview_byte).collect()
}

/// One `PWV2` column: its height and nothing else.
fn tiny_preview_byte(column: BandColumn) -> u8 {
    device_tiny_preview_byte(u8::try_from(band_height(column, PWV2_CEILING)).unwrap_or(0))
}

/// The tallest byte a player accepts in `PWV2`: see [`pwv2`].
pub const PWV2_MAX_BYTE: u8 = 15;

/// One `PWAV` byte as rekordbox writes it: the whiteness kept, the height
/// at least [`PWAV_FLOOR`]. A byte rekordbox wrote comes back unchanged.
#[must_use]
pub fn device_preview_byte(byte: u8) -> u8 {
    (byte & 0xe0) | (byte & 0x1f).max(PWAV_FLOOR)
}

/// One `PWV2` byte as rekordbox writes it and players accept it: the
/// five-bit height without the whiteness bits earlier versions of this
/// encoder put above it, within [`PWV2_FLOOR`]..=[`PWV2_MAX_BYTE`]. A byte
/// rekordbox wrote comes back unchanged.
#[must_use]
pub fn device_tiny_preview_byte(byte: u8) -> u8 {
    (byte & 0x1f).clamp(PWV2_FLOOR, PWV2_MAX_BYTE)
}

/// A section with its `PWAV` or `PWV2` bytes brought into the device range,
/// or its `PWV4` summary fields set for device export. Analysis
/// written before issue #278 carried whiteness in `PWV2`, which makes a
/// Nexus player (XDJ-1000MK2, XDJ-RX2) reject the track's whole preview, and
/// zero-height columns, which it reads as unfinished; an export repairs both
/// rather than asking for every track to be analysed again. The two local
/// `PWV4` summary bytes are replaced by 255 and 127 on the device copy;
/// its height and RGB channels, and the original section, remain unchanged.
#[must_use]
pub fn with_device_preview(section: &Section) -> Section {
    if section.tag == FourCc::new(b"PWV4") {
        let declared_size = usize::try_from(section.header_u4(4)).ok().and_then(|count| count.checked_mul(6));
        if section.header.len() != 12 || section.waveform_stride() != Some(6) || declared_size != Some(section.payload.len()) {
            return section.clone();
        }
        let mut exported = section.clone();
        for column in exported.payload.chunks_exact_mut(6) {
            column[1] = 255;
            column[2] = 127;
        }
        return exported;
    }
    let repair: fn(u8) -> u8 = if section.tag == FourCc::new(b"PWAV") {
        device_preview_byte
    } else if section.tag == FourCc::new(b"PWV2") {
        device_tiny_preview_byte
    } else {
        return section.clone();
    };
    Section { tag: section.tag, header: section.header.clone(), payload: section.payload.iter().map(|&b| repair(b)).collect() }
}

/// `PWV3`: every column, one byte each, at [`detail_height`].
#[must_use]
pub fn pwv3(columns: &[BandColumn]) -> Vec<u8> {
    columns.iter().copied().map(|c| mono_byte(c, detail_height(c))).collect()
}

/// `PWV4`'s mid and high channels as fractions of the plain seven-bit
/// narrowing: `PWV4_MID_GAIN.0 / PWV4_MID_GAIN.1` and likewise for high;
/// low keeps the plain narrowing.
///
/// The XDJ-AZ scales a column's three channels so the strongest is full
/// before it draws them (firmware 1.30, the `PWV4` reader `FUN_017a8e1c`),
/// so the colour drawn depends only on their ratios, which these gains
/// set. Compared that way, scaled to 255, with rekordbox's own `PWV4` for
/// the same audio, these gains leave a mean error of 26 to 34 a channel on
/// eleven rekordbox-analysed tracks (three not used to choose them), where
/// the unweighted channels were 20 to 68 out and the mid, high and low
/// order this used to write 61 to 121 [OBS 7.2.11, issue #158].
const PWV4_MID_GAIN: (u32, u32) = (4, 5);
const PWV4_HIGH_GAIN: (u32, u32) = (13, 20);

/// `PWV4`: 1,200 columns of six bytes.
#[must_use]
pub fn pwv4(columns: &[BandColumn]) -> Vec<u8> {
    let weigh = |value: u8, (num, den): (u32, u32)| u8::try_from(u32::from(value >> 1) * num / den).unwrap_or(127);
    let mut out = Vec::with_capacity(OVERVIEW_COLUMNS * 6);
    for column in resample(columns, OVERVIEW_COLUMNS) {
        // The three colour channels are seven-bit like the height beside
        // them, and unlike `PWV6` they use all of it: rekordbox reaches
        // exactly 127 on every one of the nine reference tracks and no
        // byte goes above it [OBS 7.2.11]. So the band is narrowed to the
        // field rather than scaled the way `band` scales it — written
        // straight from the 0..=255 band these ran to 255, which put half
        // of them outside the field.
        //
        // The channels are low, mid and high in that order: rekordbox's
        // byte 3 runs with its own `PWV6` low band at r = 0.83 to 0.96 on
        // every one of eleven tracks, and with ours at 0.93 to 0.99, where
        // the mid this used to write there managed 0.43 to 0.84 [OBS 7.2.11,
        // issue #158].
        out.extend_from_slice(&[
            column.peak >> 1,
            0,
            0,
            column.low >> 1,
            weigh(column.mid, PWV4_MID_GAIN),
            weigh(column.high, PWV4_HIGH_GAIN),
        ]);
    }
    out
}

/// `PWV5`'s three colour channels for a column, `(red, green, blue)`: the
/// low, mid and high bands as shares of the strongest of them, so the
/// colour says which bands the column holds and the height alone how loud
/// it is.
///
/// What rekordbox writes, over eight rekordbox-analysed tracks [OBS 7.2.11,
/// issue #158]:
///
/// - red runs with the column's low band, green with its mid and blue with
///   its high (r = 0.76 to 0.86, 0.46 to 0.80 and 0.59 to 0.82 against each band's share
///   of the column). This used to write mid, high and low.
/// - The colour is normalised: the strongest channel is 7 in 80% of columns
///   and 5 or 6 in nearly all the rest. Green tops out at 5 — 51% of columns
///   have it there, 2.6% at 6 and 0.2% at 7. The plain top three bits written here
///   before left all three channels at 1 or 2 on most columns.
/// - High weighs 1.5 times the other two in choosing the strongest; that
///   weight and green's ceiling of 5 give the least error of the
///   combinations tried, 0.66 to 0.91 of a step a channel on all eleven
///   tracks (three not used to choose them), where this was 3.0 to 3.3.
///
/// The XDJ-AZ draws these bits as they are, each shifted up into a byte,
/// without normalising (firmware 1.30,
/// `DetailedWaveformDataProvider<DetailedWaveform_RGB>` slot 7 at
/// `0x01b94d90`), so the plain bits drew dim, washed-out columns. The
/// CDJ-3000 does the same (firmware 3.20, the same provider's slot 7 at
/// `0x14a38d8`, `(c & 7) << 5` per channel) [static, issue #288]: on eight
/// tracks of a rekordbox USB export, rekordbox's brightest channel averages
/// 6.6-6.9 of 7 and the plain bits 3.0-3.6 [OBS].
fn pwv5_colour(column: BandColumn) -> (u16, u16, u16) {
    let low = 2 * u32::from(column.low);
    let mid = 2 * u32::from(column.mid);
    let high = 3 * u32::from(column.high);
    let strongest = low.max(mid).max(high);
    if strongest == 0 {
        // Match the production analyser: height zero conveys silence;
        // keeping its colour white avoids a black detail column.
        return (7, 7, 7);
    }
    let share = |value: u32, full: u32| u16::try_from((2 * full * value + strongest) / (2 * strongest)).unwrap_or(0);
    (share(low, 7), share(mid, 5), share(high, 7))
}

/// `PWV5`: every column as a big-endian word, `rrrgggbbbhhhhh00` — the
/// colour from [`pwv5_colour`], the height from [`detail_height`].
#[must_use]
pub fn pwv5(columns: &[BandColumn]) -> Vec<u8> {
    let mut out = Vec::with_capacity(columns.len() * 2);
    for &column in columns {
        let (red, green, blue) = pwv5_colour(column);
        let word = (red << 13)
            | (green << 10)
            | (blue << 7)
            | (u16::try_from(detail_height(column)).unwrap_or(0) << 2);
        out.extend_from_slice(&word.to_be_bytes());
    }
    out
}

/// `PWV6`: 1,200 columns of three bytes, low, mid and high out of 127.
#[must_use]
pub fn pwv6(columns: &[BandColumn]) -> Vec<u8> {
    let mut out = Vec::with_capacity(OVERVIEW_COLUMNS * 3);
    for column in resample(columns, OVERVIEW_COLUMNS) {
        out.extend_from_slice(&[band(column.low), band(column.mid), band(column.high)]);
    }
    out
}

/// `PWV7`: every column as three bytes.
#[must_use]
pub fn pwv7(columns: &[BandColumn]) -> Vec<u8> {
    let mut out = Vec::with_capacity(columns.len() * 3);
    for column in columns {
        // The detail uses the full seven-bit range. Scaling it like PWV6
        // made all nine reference tracks' scrolling envelopes only 31-41%
        // of rekordbox's height, despite matching their shape (r >= 0.97).
        out.extend_from_slice(&[column.low >> 1, column.mid >> 1, column.high >> 1]);
    }
    out
}

/// What one analysis produces on disk: the three files rekordbox keeps
/// beside each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisFiles {
    pub dat: Vec<u8>,
    pub ext: Vec<u8>,
    pub two_ex: Vec<u8>,
}

/// The files already there for the track, whose sections this analysis
/// cannot produce are carried through.
#[derive(Debug, Clone, Copy, Default)]
pub struct Existing<'a> {
    pub dat: Option<&'a Anlz>,
    pub ext: Option<&'a Anlz>,
    pub two_ex: Option<&'a Anlz>,
}

/// The tags an analysis writes afresh — or, for `PVBR`, places itself (a real
/// table carried through, or the zero table written when there is none) — so a
/// carried file's copies of them are dropped rather than doubled.
const AUTHORED: [&[u8; 4]; 11] =
    [b"PPTH", b"PVBR", b"PQTZ", b"PWAV", b"PWV2", b"PWV3", b"PWV4", b"PWV5", b"PWV6", b"PWV7", b"PQT2"];

/// The cue-list tags, which the authored shape places itself (see
/// [`author_with_overview`]).
const CUE_LISTS: [&[u8; 4]; 2] = [b"PCOB", b"PCO2"];

/// What `PPTH` holds in a desktop library's share tree: `?/` and the audio
/// file's name, not its path.
///
/// [OBS] 26 of 26 `.DAT`s sampled from a rekordbox 7.2.14 library's share
/// tree (issue #323), all 32 rekordbox 7.2.19 wrote for its demo tracks, and
/// 300 of 300 in the reference library (`crates/rbl-analysis/docs/validation/
/// multitempo.md`). [static, rekordbox 7.2.19 macOS arm64]
/// `CMusicAnalyzeFile::get_new_format_ppth` (`0x100656bac`) builds it for a
/// local file as `s_new_ppth_prefix + "/" + File(path).getFileName()`, and
/// `CAnalyzerIF::getMusicAnalyzeFileHandleFromAnalyzePath` (`0x101625fc8`)
/// closes a file whose `PPTH` is not the one it derives for the track
/// (`is_same_new_format_ppth`, `0x100656ec0`). A USB export is different:
/// its `PPTH` is the full `/Contents/…` path, rewritten by the export.
#[must_use]
pub fn share_tree_ppth(audio_path: &str) -> String {
    let name = audio_path.rsplit(['/', '\\']).next().unwrap_or(audio_path);
    format!("?/{name}")
}

/// Authors the three analysis files for a track.
///
/// `ppth` is what `PPTH` names: for a desktop library's share tree,
/// [`share_tree_ppth`] of the audio file. The grid and the waveforms are
/// written from the analysis; everything else in an existing file —
/// `PSSI`, `PVDI`, `PWVC`, tags nobody has named, and any cue list with
/// cues in it — is carried through in its own order, because rekordbox
/// authored it and this cannot. `PQT2` is the one exception: it is an
/// extended copy of the grid, and a stale one beside a new grid is worse
/// than none, so it is dropped (nothing here can write one; see
/// [`Anlz::has_extended_grid`] That drop also discards any first-bar
/// metadata in its header (`[36..44]`, [UNKNOWN] meaning): whether an offset
/// recorded against the old grid still holds for a newly authored one is
/// unknown, so none is carried into a section this writer would have to
/// create. The bytes do survive grid edits and
/// [`Anlz::with_extended_grid_cleared`], which keep the existing file.
///
/// The sections are laid out as rekordbox 7.2.19 lays out its own share-tree
/// files [OBS: its demo-track analysis, and 7.2.14's on the rig]:
///
/// - `.DAT`: `PPTH`, `PVBR`, `PQTZ`, `PWAV`, `PWV2`, `PCOB` (hot cues),
///   `PCOB` (memory cues);
/// - `.EXT`: `PPTH`, `PWV3`, `PCOB` ×2, `PCO2` ×2, `PWV5`, `PWV4`, then
///   anything carried (`PSSI`);
/// - `.2EX`: `PPTH`, `PWV7`, `PWV6`, then anything carried (`PWVC`, `PVDI`).
///
/// Empty cue lists get rekordbox's own empty headers: cues live in
/// `djmdCue`, and every share-tree cue list in the reference library is
/// empty [OBS].
#[must_use]
pub fn author(ppth: &str, beats: &[Beat], columns: &[BandColumn], existing: Existing<'_>) -> AnalysisFiles {
    author_with_overview(ppth, beats, columns, None, existing)
}

/// Authors analysis with an independently measured PWV6 energy envelope.
/// Values are already seven-bit; this avoids peak reduction and a second gain.
/// Callers with only detail columns can pass `None` for the legacy approximation.
#[must_use]
pub fn author_with_overview(
    ppth: &str, beats: &[Beat], columns: &[BandColumn],
    overview: Option<&[[u8; 3]; OVERVIEW_COLUMNS]>, existing: Existing<'_>,
) -> AnalysisFiles {
    let preview = overview.map_or_else(|| pwv6(columns), |bands| bands.iter().flatten().map(|v| (*v).min(127)).collect());
    AnalysisFiles {
        dat: dat_of(ppth, beats, columns, existing.dat),
        ext: ext_of(ppth, &pwv3(columns), &pwv5(columns), &pwv4(columns), existing.ext),
        two_ex: two_ex_of(ppth, &pwv7(columns), &preview, None, existing.two_ex),
    }
}

/// Blue, RGB and 3-band waveforms, each section's payload as
/// rekordbox writes it: what `rbl_analysis::wave_creator` computes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RekordboxWaves {
    /// Blue overview and tiny overview, already packed for the DAT file.
    pub pwav: Vec<u8>,
    pub pwv2: Vec<u8>,
    /// The per-band gain `PWV6` and `PWV7` are drawn at, low, mid and high.
    pub pwvc: [u16; 3],
    pub pwv3: Vec<u8>,
    pub pwv4: Vec<u8>,
    pub pwv5: Vec<u8>,
    pub pwv6: Vec<u8>,
    pub pwv7: Vec<u8>,
}

/// Authors analysis with the computed blue, RGB and 3-band payloads,
/// in the same layout as [`author`]. `PWVC` is written after `PWV6`, in
/// place of any carried one: it is the gain these `PWV6` and `PWV7` were
/// drawn at, and a stale one beside them draws them at another.
#[must_use]
pub fn author_with_rekordbox_waves(
    ppth: &str, beats: &[Beat], waves: &RekordboxWaves, existing: Existing<'_>,
) -> AnalysisFiles {
    author_with_rekordbox_waves_and_pvbr(ppth, beats, waves, existing, None)
}

/// As [`author_with_rekordbox_waves`], with a seek table derived from the
/// current audio. A vendor table from an unchanged analysis takes precedence.
#[must_use]
pub fn author_with_rekordbox_waves_and_pvbr(
    ppth: &str, beats: &[Beat], waves: &RekordboxWaves, existing: Existing<'_>, pvbr: Option<&Section>,
) -> AnalysisFiles {
    AnalysisFiles {
        dat: dat_with_previews_and_pvbr(ppth, beats, &waves.pwav, &waves.pwv2, existing.dat, pvbr),
        ext: ext_of(ppth, &waves.pwv3, &waves.pwv5, &waves.pwv4, existing.ext),
        two_ex: two_ex_of(ppth, &waves.pwv7, &waves.pwv6, Some(waves.pwvc), existing.two_ex),
    }
}

fn dat_of(ppth: &str, beats: &[Beat], columns: &[BandColumn], existing: Option<&Anlz>) -> Vec<u8> {
    dat_with_previews(ppth, beats, &pwav(columns), &pwv2(columns), existing)
}

fn dat_with_previews(ppth: &str, beats: &[Beat], pwav: &[u8], pwv2: &[u8], existing: Option<&Anlz>) -> Vec<u8> {
    dat_with_previews_and_pvbr(ppth, beats, pwav, pwv2, existing, None)
}

fn dat_with_previews_and_pvbr(ppth: &str, beats: &[Beat], pwav: &[u8], pwv2: &[u8], existing: Option<&Anlz>, pvbr: Option<&Section>) -> Vec<u8> {
    let mut builder = AnlzBuilder::new();
    header_of(&mut builder, existing);
    builder.path(ppth);
    // `PVBR` sits between the path and the grid in every rekordbox `.DAT`
    // (1,558 of 1,558 reference files [OBS]); rekordbox 6/7 reject a `.DAT`
    // that lacks it. A real VBR seek table cannot be re-derived from the
    // analysis here, so an existing one is carried through unchanged, and a
    // file that has none gets a validated table when supplied, otherwise the
    // zero table rekordbox writes for tracks with no VBR frames to index.
    match existing.and_then(|file| file.section(b"PVBR")).or(pvbr) {
        Some(pvbr) => { builder.copy_section(pvbr); }
        None => { builder.vbr_table_zero(); }
    }
    builder.beat_grid(beats);
    builder.waveform_preview(b"PWAV", pwav);
    builder.waveform_preview(b"PWV2", pwv2);
    cue_lists_of(&mut builder, existing, false);
    carry(&mut builder, existing, &[]);
    builder.finish()
}

fn ext_of(ppth: &str, pwv3: &[u8], pwv5: &[u8], pwv4: &[u8], existing: Option<&Anlz>) -> Vec<u8> {
    let mut builder = AnlzBuilder::new();
    header_of(&mut builder, existing);
    builder.path(ppth);
    builder.waveform_scroll(b"PWV3", 1, pwv3);
    cue_lists_of(&mut builder, existing, true);
    builder.waveform_scroll(b"PWV5", 2, pwv5);
    builder.waveform_scroll(b"PWV4", 6, pwv4);
    carry(&mut builder, existing, &[]);
    builder.finish()
}

fn two_ex_of(ppth: &str, pwv7: &[u8], pwv6: &[u8], gain: Option<[u16; 3]>, existing: Option<&Anlz>) -> Vec<u8> {
    let mut builder = AnlzBuilder::new();
    header_of(&mut builder, existing);
    builder.path(ppth);
    builder.waveform_scroll(b"PWV7", 3, pwv7);
    builder.waveform_scroll(b"PWV6", 3, pwv6);
    let Some(gain) = gain else {
        carry(&mut builder, existing, &[]);
        return builder.finish();
    };
    builder.copy_section(&pwvc_section(gain));
    carry(&mut builder, existing, &[b"PWVC"]);
    builder.finish()
}

/// `PWVC`: the three gains as big-endian `u16`s behind a two-byte header of
/// zeros [OBS: every `.2EX` rekordbox 7.2.19 wrote in a 7,800-track library].
fn pwvc_section(gains: [u16; 3]) -> Section {
    Section::new(b"PWVC", vec![0; 2], gains.iter().flat_map(|gain| gain.to_be_bytes()).collect())
}

/// An existing file's header bytes, kept as they were.
fn header_of(builder: &mut AnlzBuilder, existing: Option<&Anlz>) {
    if let Some(file) = existing {
        builder.header_extra(&file.header_extra);
    }
}

/// The cue lists: an existing file's own when any of them holds a cue, as
/// they were; otherwise rekordbox's empty pair (and, in an `.EXT`, the
/// extended pair too) with its own headers — see [`AnlzBuilder::cue_lists`].
/// Releases before issue #323 wrote empty lists in another shape (memory
/// first, a zero last word, `PCO2` with a twelve-byte header and no `PCOB`
/// in the `.EXT`); a re-analysis replaces those.
fn cue_lists_of(builder: &mut AnlzBuilder, existing: Option<&Anlz>, extended: bool) {
    let carried: Vec<&Section> = existing
        .map(|file| file.sections.iter().filter(|s| is_cue_list(s)).collect())
        .unwrap_or_default();
    if carried.iter().any(|s| !s.payload.is_empty()) {
        for section in carried {
            builder.copy_section(section);
        }
    } else {
        builder.cue_lists(extended);
    }
}

/// Copies an existing file's sections this analysis neither writes nor
/// places, in their own order; `also` names any more it wrote this time.
fn carry(builder: &mut AnlzBuilder, existing: Option<&Anlz>, also: &[&[u8; 4]]) {
    if let Some(file) = existing {
        let written = |s: &Section| also.iter().any(|tag| s.tag == FourCc::new(tag));
        for section in file.sections.iter().filter(|s| !is_authored(s) && !is_cue_list(s) && !written(s)) {
            builder.copy_section(section);
        }
    }
}

fn is_authored(section: &Section) -> bool {
    AUTHORED.iter().any(|tag| section.tag == FourCc::new(tag))
}

fn is_cue_list(section: &Section) -> bool {
    CUE_LISTS.iter().any(|tag| section.tag == FourCc::new(tag))
}

/// The grid as `Beat`s from the analyser's own beat list, which shares the
/// field names but not the type.
#[must_use]
pub fn beat_grid_of(beats: impl IntoIterator<Item = (u16, u16, u32)>) -> Vec<Beat> {
    beats
        .into_iter()
        .map(|(beat_number, tempo_x100, time_ms)| Beat { beat_number, tempo_x100, time_ms })
        .collect()
}

/// A `PQTZ` on its own, for callers that replace a grid in place.
#[must_use]
pub fn grid_section(beats: &[Beat]) -> Section {
    beat_grid_section(beats)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn ramp(n: usize) -> Vec<BandColumn> {
        (0..n)
            .map(|i| {
                let v = u8::try_from(i * 255 / n.saturating_sub(1).max(1)).unwrap_or(255);
                BandColumn { low: v, mid: v / 2, high: v / 4, peak: v }
            })
            .collect()
    }

    #[test]
    fn independent_overview_is_encoded_without_peak_gain() {
        let columns = ramp(1500);
        let mut overview = [[0; 3]; OVERVIEW_COLUMNS];
        overview[600] = [59, 42, 70];
        let files = author_with_overview("/track.wav", &[], &columns, Some(&overview), Existing::default());
        let parsed = crate::parse(&files.two_ex).unwrap();
        let preview = parsed.sections.iter().find(|s| s.tag == FourCc::new(b"PWV6")).unwrap();
        assert_eq!(&preview.payload[1800..1803], &[59, 42, 70]);
        assert!(preview.payload[..1800].iter().all(|&v| v == 0));
        let detail = parsed.sections.iter().find(|s| s.tag == FourCc::new(b"PWV7")).unwrap();
        assert_eq!(detail.payload, pwv7(&columns));
    }

    #[test]
    fn three_band_preview_uses_rekordbox_framing() {
        let columns = ramp(1200);
        let files = author("/track.wav", &[], &columns, Existing::default());
        let parsed = crate::parse(&files.two_ex).unwrap();
        let section = parsed.sections.iter().find(|s| s.tag == FourCc::new(b"PWV6")).unwrap();
        // Measured on all nine reference tracks: 20-byte total header,
        // followed immediately by 1,200 three-byte columns.
        assert_eq!(section.header, [0, 0, 0, 3, 0, 0, 4, 176]);
        assert_eq!(section.payload.len(), 3600);
    }

    #[test]
    fn coarser_waveforms_keep_the_loudest_column_of_each_bucket() {
        let mut columns = vec![BandColumn::default(); 3000];
        columns[1500] = BandColumn { low: 200, mid: 10, high: 10, peak: 200 };
        let overview = resample(&columns, 1200);
        assert_eq!(overview.len(), 1200);
        assert_eq!(overview[600].peak, 200, "the kick survives the resample");
        assert_eq!(resample(&[], 4), vec![BandColumn::default(); 4]);
        assert_eq!(resample(&columns, 0), [] as [BandColumn; 0]);
    }

    #[test]
    fn the_payloads_have_their_strides_and_ranges() {
        let columns = ramp(3000);
        assert_eq!(pwav(&columns).len(), 400);
        assert_eq!(pwv2(&columns).len(), 100);
        assert_eq!(pwv3(&columns).len(), 3000);
        assert_eq!(pwv4(&columns).len(), 7200);
        assert_eq!(pwv5(&columns).len(), 6000);
        assert_eq!(pwv6(&columns).len(), 3600);
        assert_eq!(pwv7(&columns).len(), 9000);
        // Every field stays inside its range, and a full-scale column stops
        // short of the top of it: the headroom rekordbox leaves, without
        // which a loud track draws as a block with its top cut off.
        assert!(pwv4(&columns).chunks(6).all(|c| c[0] <= 127));
        // `PWV4`'s colours use the whole seven bits, mid and high weighted
        // down; `PWV6`'s stop at `band`.
        assert!(pwv4(&columns).chunks(6).all(|c| c[3] <= 127 && c[4] <= 127 && c[5] <= 127));
        assert_eq!(pwv4(&[BandColumn { low: 255, mid: 255, high: 255, peak: 255 }])[3..6], [127, 101, 82]);
        assert!(pwv6(&columns).iter().all(|&b| b <= 44));
        assert!(pwv7(&columns).iter().all(|&b| b <= 127));
        assert_eq!(pwv7(&[BandColumn { low: 255, mid: 128, high: 64, peak: 255 }]), [127, 64, 32]);
        let full = BandColumn { low: 255, mid: 255, high: 255, peak: 255 };
        assert_eq!(band(255), 44);
        // Each five-bit tag reaches its own ceiling at full scale, and no
        // further: the preview tags stop short of the field, the detail
        // tags fill it.
        assert_eq!(band_height(full, PWAV_CEILING), 25);
        assert_eq!(band_height(full, DETAIL_CEILING), 31);
        assert_eq!(pwav(&columns).iter().map(|b| b & 0x1f).max(), Some(25));
        assert_eq!(pwv2(&columns).iter().max(), Some(&15), "PWV2 is height alone, no whiteness");
        assert_eq!(pwv3(&columns).iter().map(|b| b & 0x1f).max(), Some(31));
        assert_eq!(pwav(&[BandColumn::default()])[0] & 0x1f, 2, "a silent column at rekordbox's floor, not 0");
        // A treble-only column is white; a bass-only one is not.
        assert_eq!(mono_byte(BandColumn { low: 0, mid: 0, high: 255, peak: 255 }, PWAV_CEILING) >> 5, 7);
        assert_eq!(mono_byte(BandColumn { low: 255, mid: 0, high: 0, peak: 255 }, PWAV_CEILING) >> 5, 0);
        // A full column: high, weighted 1.5x, is the strongest band, so blue
        // is full and red and green take their shares; the height fills the
        // five bits.
        let word = u16::from_be_bytes(pwv5(&[full])[..2].try_into().unwrap());
        assert_eq!(word >> 7, 0b101_011_111, "red 5, green 3, blue 7");
        assert_eq!((word >> 2) & 0x1f, 31, "the peak-derived height, into all five bits");
    }

    fn pwv5_word(column: BandColumn) -> u16 {
        u16::from_be_bytes(pwv5(&[column])[..2].try_into().unwrap())
    }

    /// `(red, green, blue, height)` of a `PWV5` word.
    fn pwv5_fields(word: u16) -> [u16; 4] {
        [word >> 13, (word >> 10) & 7, (word >> 7) & 7, (word >> 2) & 0x1f]
    }

    #[test]
    fn colour_channels_are_low_mid_and_high() {
        // rekordbox's red is the low band, green the mid and blue the high,
        // in `PWV5` and in `PWV4`'s last three bytes alike (issue #158).
        let bass = BandColumn { low: 200, mid: 0, high: 0, peak: 200 };
        let body = BandColumn { low: 0, mid: 200, high: 0, peak: 200 };
        let hats = BandColumn { low: 0, mid: 0, high: 200, peak: 200 };
        assert_eq!(pwv5_fields(pwv5_word(bass))[..3], [7, 0, 0], "a kick is red");
        assert_eq!(pwv5_fields(pwv5_word(body))[..3], [0, 5, 0], "the mids are green, at most 5");
        assert_eq!(pwv5_fields(pwv5_word(hats))[..3], [0, 0, 7], "the hats are blue");
        assert_eq!(pwv4(&[bass])[3..6], [100, 0, 0]);
        assert_eq!(pwv4(&[body])[3..6], [0, 80, 0]);
        assert_eq!(pwv4(&[hats])[3..6], [0, 0, 65]);
    }

    #[test]
    fn pwv5_colour_is_normalised_so_a_quiet_column_is_as_saturated_as_a_loud_one() {
        // The XDJ-AZ draws the three bits as they are, so the strongest band
        // must reach the top of its field however quiet the column is; only
        // the height says how loud it is.
        let loud = pwv5_fields(pwv5_word(BandColumn { low: 240, mid: 120, high: 40, peak: 250 }));
        let quiet = pwv5_fields(pwv5_word(BandColumn { low: 60, mid: 30, high: 10, peak: 80 }));
        assert_eq!(loud[0], 7);
        assert_eq!(loud[..3], quiet[..3]);
        assert!(quiet[3] < loud[3]);
    }

    #[test]
    fn detail_height_is_rekordboxs_squared_peak() {
        // rekordbox's median `PWV3`/`PWV5` height for a sample peak, read off
        // eight rekordbox-analysed tracks (issue #158): 56 -> 1, 104 -> 5,
        // 136 -> 9, 168 -> 13, 200 -> 19, 232 -> 26, 255 -> 31.
        for (peak, height) in [(0, 0), (56, 1), (104, 5), (136, 9), (168, 13), (200, 19), (232, 26), (255, 31)] {
            let column = BandColumn { low: peak / 2, mid: peak / 2, high: peak / 4, peak };
            assert_eq!(u16::from(pwv3(&[column])[0] & 0x1f), height, "PWV3 at peak {peak}");
            assert_eq!(pwv5_fields(pwv5_word(column))[3], height, "PWV5 at peak {peak}");
        }
    }

    #[test]
    fn pwv5_matches_rekordboxs_own_words_for_these_columns() {
        // Columns of two tracks rekordbox 7.2.11 analysed and this crate's
        // analysis did not see while its colour and height were chosen
        // ("Language (Sam WOLFE Remix)" and "YES BITCH (Sam WOLFE Remix)"):
        // the bands this analysis measures for the column, then the `PWV5`
        // word and `PWV3` height in rekordbox's own `.EXT` for it. These are
        // columns where the two agree exactly, picked to cover the colours;
        // across all columns the mean error is 0.7-0.8 of a step a channel,
        // not zero (issue #158).
        let rekordbox = [
            ((44, 102, 109, 186), 0x4fc0_u16, 16_u8),
            ((217, 94, 55, 198), 0xe9cc, 19),
            ((189, 45, 35, 222), 0xe55c, 23),
            ((179, 112, 106, 252), 0xef78, 30),
            ((233, 76, 21, 253), 0xe8fc, 31),
            ((176, 173, 127, 239), 0xd7ec, 27),
            ((162, 90, 57, 190), 0xee44, 17),
            ((41, 68, 149, 182), 0x2bc0, 16),
            ((173, 97, 41, 236), 0xed6c, 27),
            ((133, 216, 145, 253), 0x97fc, 31),
        ];
        for ((low, mid, high, peak), word, height) in rekordbox {
            let column = BandColumn { low, mid, high, peak };
            assert_eq!(pwv5_word(column), word, "PWV5 for {column:?}");
            assert_eq!(pwv3(&[column])[0] & 0x1f, height, "PWV3 height for {column:?}");
        }
    }

    #[test]
    fn pwv5_matches_a_rekordbox_usb_exports_words_for_these_columns() {
        // A second, independent sample (issue #288, CDJ-3000): columns of
        // four tracks on a rekordbox USB export ("esrr", "cotton eye joe",
        // "castles 138-160", "Flight 643 (TRIODE Remix)"), none of them used
        // to choose the colour or height model. The bands this analysis
        // measures for the column, then the `PWV5` word and `PWV3` height
        // in the stick's own `.EXT`. Columns where the two agree exactly,
        // picked to cover the colours; across all columns of those tracks
        // the mean error is 0.7-0.9 of a step a channel.
        let rekordbox = [
            ((205, 230, 93, 255), 0xd67c_u16, 31_u8),
            ((115, 55, 77, 170), 0xebb8, 14),
            ((90, 36, 45, 145), 0xeaa8, 10),
            ((77, 111, 152, 231), 0x4be4, 25),
            ((97, 173, 125, 245), 0x97f4, 29),
            ((36, 72, 140, 190), 0x2bc4, 17),
            ((95, 74, 120, 243), 0x8bf0, 28),
            ((88, 81, 30, 139), 0xf624, 9),
            ((112, 79, 111, 227), 0xabe4, 25),
        ];
        for ((low, mid, high, peak), word, height) in rekordbox {
            let column = BandColumn { low, mid, high, peak };
            assert_eq!(pwv5_word(column), word, "PWV5 for {column:?}");
            assert_eq!(pwv3(&[column])[0] & 0x1f, height, "PWV3 height for {column:?}");
            // What a CDJ-3000 or XDJ-AZ draws: the bits shifted up, so a
            // column is only as bright as its strongest channel.
            let strongest = (word >> 13 & 7).max(word >> 10 & 7).max(word >> 7 & 7);
            assert!(strongest >= 5, "rekordbox's {word:#06x} is drawn bright");
        }
    }

    #[test]
    fn pwv2_carries_the_height_alone_as_rekordbox_does() {
        // No PWV2 byte rekordbox writes is above 15 (1,590 of 1,590 files,
        // issue #278), and a Nexus player drops the whole preview when one
        // is. A treble-only column, which takes whiteness 7 in PWAV, is
        // still just its height here.
        let treble = BandColumn { low: 0, mid: 0, high: 255, peak: 255 };
        assert_eq!(pwv2(&[treble]), vec![15; TINY_COLUMNS]);
        assert_eq!(pwav(&[treble])[0], 0b111_11001, "PWAV keeps whiteness 7 over its height of 25");
        let columns = ramp(3000);
        assert!(pwv2(&columns).iter().all(|&b| b <= PWV2_MAX_BYTE));
        assert_eq!(pwv2(&columns).iter().max(), Some(&15));
        assert_eq!(pwv2(&[BandColumn::default()]), vec![1; TINY_COLUMNS], "a silent column at rekordbox's floor, not 0");
    }

    #[test]
    fn an_export_repairs_old_previews_and_leaves_rekordboxs_alone() {
        // Bytes this encoder wrote before issue #278: whiteness 2 over a
        // height of 8, whiteness 7 over 15, a silent column, whiteness 1 over 15.
        let ours = Section::new(b"PWV2", vec![0; 8], vec![0x48, 0xef, 0x00, 0x2f]);
        assert_eq!(with_device_preview(&ours).payload, [8, 15, 1, 15]);
        assert_eq!(with_device_preview(&ours).header, ours.header);
        // PWAV keeps its whiteness; only a height under rekordbox's floor moves.
        let pwav = Section::new(b"PWAV", vec![0; 8], vec![0xa0, 0x00, 0xe5, 0x21]);
        assert_eq!(with_device_preview(&pwav).payload, [0xa2, 0x02, 0xe5, 0x22]);
        // rekordbox's own previews (bytes from a rekordbox 7 USB export) are
        // in range already and come back byte for byte.
        let rekordbox_pwv2 = Section::new(b"PWV2", vec![0; 8], vec![0x08, 0x0a, 0x0a, 0x04, 0x0c, 0x0d, 0x0e, 0x01]);
        assert_eq!(with_device_preview(&rekordbox_pwv2), rekordbox_pwv2);
        let rekordbox_pwav = Section::new(b"PWAV", vec![0; 8], vec![0xa2, 0xa2, 0xa5, 0xa4, 0xa7]);
        assert_eq!(with_device_preview(&rekordbox_pwav), rekordbox_pwav);
        // Other sections are not touched.
        let pwv3 = Section::new(b"PWV3", vec![0; 12], vec![0x00, 0xe0]);
        assert_eq!(with_device_preview(&pwv3), pwv3);
        assert_eq!(device_tiny_preview_byte(0xff), 15);
    }

    #[test]
    fn device_rgb_overview_uses_export_fields_without_changing_its_waveform() {
        let mut builder = AnlzBuilder::new();
        builder.waveform_scroll(b"PWV4", 6, &[90, 180, 15, 60, 40, 20, 12, 250, 6, 9, 8, 7]);
        let local = crate::parse(&builder.finish()).unwrap().sections.remove(0);
        let exported = with_device_preview(&local);
        assert_eq!(exported.payload, [90, 255, 127, 60, 40, 20, 12, 255, 127, 9, 8, 7]);
        assert_eq!(exported.header, local.header);
        assert_eq!(local.payload, [90, 180, 15, 60, 40, 20, 12, 250, 6, 9, 8, 7]);
        assert_eq!(with_device_preview(&exported), exported);
        let unknown_stride = Section::new(b"PWV4", vec![0; 12], vec![1, 2, 3, 4]);
        assert_eq!(with_device_preview(&unknown_stride), unknown_stride);
        let mut truncated = local.clone();
        truncated.payload.pop();
        assert_eq!(with_device_preview(&truncated), truncated);
        let mut aligned_truncation = local.clone();
        aligned_truncation.payload.truncate(6);
        assert_eq!(with_device_preview(&aligned_truncation), aligned_truncation);
        let mut extra_column = local.clone();
        extra_column.payload.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(with_device_preview(&extra_column), extra_column);
        let mut wrong_count = local.clone();
        wrong_count.header[4..8].copy_from_slice(&3_u32.to_be_bytes());
        assert_eq!(with_device_preview(&wrong_count), wrong_count);
        let mut short_header = local.clone();
        short_header.header.truncate(4);
        assert_eq!(with_device_preview(&short_header), short_header);
        let mut unknown_header = local.clone();
        unknown_header.header.extend_from_slice(&[0; 4]);
        assert_eq!(with_device_preview(&unknown_header), unknown_header);
    }

    #[test]
    fn legacy_rgb_silence_is_white_with_zero_height() {
        assert_eq!(pwv5_fields(pwv5_word(BandColumn::default())), [7, 7, 7, 0]);
    }

    #[test]
    fn a_real_vbr_table_is_preserved_across_re_analysis_and_never_doubled() {
        let beats = beat_grid_of([(1, 12_800, 0)]);
        let columns = ramp(600);
        // A previous `.DAT` whose `PVBR` holds a real seek table (a nonzero
        // payload rekordbox derived from the file's frames), plus a section
        // this app cannot author.
        let mut previous = crate::parse(&author("/Music/track.mp3", &beats, &columns, Existing::default()).dat).unwrap();
        let pvbr = previous.sections.iter_mut().find(|s| s.tag == FourCc::new(b"PVBR")).unwrap();
        pvbr.payload.iter_mut().enumerate().for_each(|(i, b)| *b = u8::try_from(i % 251).unwrap_or(0));
        let real_table = previous.section(b"PVBR").unwrap().clone();
        previous.sections.push(Section::new(b"PVDI", vec![0; 8], vec![7, 7, 7]));

        let again = author("/Music/track.mp3", &beats, &columns, Existing { dat: Some(&previous), ..Existing::default() });
        let reread = crate::parse(&again.dat).unwrap();
        // Exactly one `PVBR`, and it is the real table carried through, not the
        // zero table nor a duplicate.
        assert_eq!(reread.sections.iter().filter(|s| s.tag == FourCc::new(b"PVBR")).count(), 1);
        assert_eq!(reread.section(b"PVBR"), Some(&real_table));
        assert!(reread.section(b"PVDI").is_some(), "sections this app cannot write are still carried");
    }

    #[test]
    fn authored_files_parse_and_carry_what_they_cannot_write() {
        let beats = beat_grid_of([(1, 12_800, 0), (2, 12_800, 469), (3, 12_800, 938), (4, 12_800, 1406)]);
        let columns = ramp(600);
        let fresh = author("/Music/track.mp3", &beats, &columns, Existing::default());
        let dat = crate::parse(&fresh.dat).unwrap();
        assert_eq!(dat.path().as_deref(), Some("/Music/track.mp3"));
        // rekordbox writes `PVBR` on every `.DAT` — between the path and the
        // grid — and rejects one that lacks it. A fresh file gets the zero
        // table (a zero header word and 401 zero words) rekordbox writes for a
        // track with no VBR frames to index.
        let tags: Vec<FourCc> = dat.sections.iter().map(|s| s.tag).collect();
        assert_eq!(tags[0], FourCc::new(b"PPTH"));
        assert_eq!(tags[1], FourCc::new(b"PVBR"));
        assert_eq!(tags[2], FourCc::new(b"PQTZ"));
        let pvbr = dat.section(b"PVBR").unwrap();
        assert_eq!(pvbr.len_header(), 16);
        assert_eq!(pvbr.len_tag(), 1620);
        assert!(pvbr.header.iter().chain(&pvbr.payload).all(|&b| b == 0));
        assert_eq!(dat.beat_grid().unwrap(), beats);
        assert_eq!(dat.waveform(b"PWAV").unwrap().1.len(), 400);
        assert_eq!(dat.sections.iter().filter(|s| s.is_cue_list()).count(), 2);
        let ext = crate::parse(&fresh.ext).unwrap();
        assert_eq!(ext.waveform(b"PWV5").unwrap(), (2, &pwv5(&columns)[..]));
        assert_eq!(ext.waveform(b"PWV4").unwrap().0, 6);
        let two = crate::parse(&fresh.two_ex).unwrap();
        assert_eq!(two.waveform(b"PWV7").unwrap(), (3, &pwv7(&columns)[..]));

        // A second analysis carries the phrase section through and drops the
        // stale extended grid, keeping the file's own header bytes.
        let mut previous = ext.clone();
        previous.header_extra = vec![9; 16];
        previous.sections.push(Section::new(b"PSSI", vec![0; 8], vec![1, 2, 3]));
        previous.sections.push(Section::new(b"PQT2", { let mut h = vec![0; 44]; h[36..44].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]); h }, vec![0; 8]));
        let again = author("/Music/track.mp3", &beats, &columns, Existing { ext: Some(&previous), ..Existing::default() });
        let reread = crate::parse(&again.ext).unwrap();
        assert!(reread.section(b"PSSI").is_some());
        assert!(!reread.has_extended_grid());
        // Documented drop: first-bar metadata (header[36..44], [UNKNOWN]) goes
        // with the section; see `author`.
        assert!(reread.section(b"PQT2").is_none());
        assert_eq!(reread.header_extra, vec![9; 16]);
        assert_eq!(reread.sections.iter().filter(|s| s.tag == FourCc::new(b"PWV3")).count(), 1);
    }

    /// rekordbox's own waveforms go in as given, and `PWVC` after `PWV6`
    /// once, in place of a carried one: a stale gain beside new waveforms
    /// would draw them at another.
    #[test]
    fn rekordbox_waves_are_written_as_given_with_their_own_gain() {
        let beats = beat_grid_of([(1, 12_800, 0), (2, 12_800, 469)]);
        let columns = ramp(600);
        let waves = RekordboxWaves {
            pwav: vec![0x52; 400],
            pwv2: vec![9; 100],
            pwvc: [123, 456, 289],
            pwv3: vec![7; 600],
            pwv4: vec![8; 1_200 * 6],
            pwv5: vec![9; 600 * 2],
            pwv6: vec![10; 1_200 * 3],
            pwv7: vec![11; 600 * 3],
        };
        let mut previous = crate::parse(&author("?/track.mp3", &beats, &columns, Existing::default()).two_ex).unwrap();
        previous.sections.push(Section::new(b"PWVC", vec![0; 2], vec![0, 80, 0, 80, 0, 80]));
        previous.sections.push(Section::new(b"PVDI", vec![0; 8], vec![1]));
        let files = author_with_rekordbox_waves(
            "?/track.mp3", &beats, &waves, Existing { two_ex: Some(&previous), ..Existing::default() },
        );

        assert_eq!(tags(&files.two_ex), ["PPTH", "PWV7", "PWV6", "PWVC", "PVDI"]);
        let two = crate::parse(&files.two_ex).unwrap();
        assert_eq!(two.section(b"PWVC").unwrap().payload, [0, 123, 1, 200, 1, 33]);
        assert_eq!(two.waveform(b"PWV6").unwrap(), (3, &waves.pwv6[..]));
        assert_eq!(two.waveform(b"PWV7").unwrap(), (3, &waves.pwv7[..]));
        let ext = crate::parse(&files.ext).unwrap();
        assert_eq!(ext.waveform(b"PWV3").unwrap(), (1, &waves.pwv3[..]));
        assert_eq!(ext.waveform(b"PWV4").unwrap(), (6, &waves.pwv4[..]));
        assert_eq!(ext.waveform(b"PWV5").unwrap(), (2, &waves.pwv5[..]));
        assert_eq!(crate::parse(&files.dat).unwrap().waveform(b"PWAV").unwrap().1, waves.pwav);
        assert_eq!(crate::parse(&files.dat).unwrap().waveform(b"PWV2").unwrap().1, waves.pwv2);
    }

    /// The tags of a file, in order.
    fn tags(bytes: &[u8]) -> Vec<String> {
        crate::parse(bytes).unwrap().sections.iter().map(|s| s.tag.to_string()).collect()
    }

    /// A section's header bytes after its 12-byte frame, as hex.
    fn header_hex(bytes: &[u8], tag: [u8; 4], nth: usize) -> String {
        use std::fmt::Write as _;
        let file = crate::parse(bytes).unwrap();
        let section = file.sections.iter().filter(|s| s.tag == FourCc::new(&tag)).nth(nth).unwrap();
        section.header.iter().fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
    }

    #[test]
    fn the_share_tree_path_is_the_file_name_after_a_question_mark() {
        // rekordbox's own share-tree `PPTH` (issue #323): 26 of 26 sampled
        // on a rekordbox 7.2.14 library, e.g. `?/99 funkytown.mp3`.
        assert_eq!(share_tree_ppth("/Users/dj/Music/99 funkytown.mp3"), "?/99 funkytown.mp3");
        assert_eq!(share_tree_ppth("C:/Users/dj/Music/Breaks1.wav"), "?/Breaks1.wav");
        assert_eq!(share_tree_ppth("C:\\Users\\dj\\Music\\House3.wav"), "?/House3.wav");
        assert_eq!(share_tree_ppth("track.flac"), "?/track.flac");
    }

    #[test]
    fn fresh_files_have_rekordboxs_share_tree_layout_and_headers() {
        // Section order and headers of the files rekordbox 7.2.19 wrote for
        // its demo track "MergeFX Sample Sound 209.wav" (issue #323):
        //   .DAT  PPTH PVBR PQTZ PWAV PWV2 PCOB PCOB
        //   .EXT  PPTH PWV3 PCOB PCOB PCO2 PCO2 PWV5 PWV4
        //   .2EX  PPTH PWV7 PWV6 PWVC
        // with each PCOB `0000000{1,0} 0000 0000 ffffffff` (hot cues first)
        // and each PCO2 `0000000{1,0} 0000 0000`. The `PWVC` is not
        // authored here: its values are [UNKNOWN].
        let beats = beat_grid_of([(1, 12_800, 0), (2, 12_800, 469)]);
        let fresh = author("?/track.wav", &beats, &ramp(600), Existing::default());
        assert_eq!(tags(&fresh.dat), ["PPTH", "PVBR", "PQTZ", "PWAV", "PWV2", "PCOB", "PCOB"]);
        assert_eq!(tags(&fresh.ext), ["PPTH", "PWV3", "PCOB", "PCOB", "PCO2", "PCO2", "PWV5", "PWV4"]);
        assert_eq!(tags(&fresh.two_ex), ["PPTH", "PWV7", "PWV6"]);
        for file in [&fresh.dat, &fresh.ext] {
            assert_eq!(header_hex(file, *b"PCOB", 0), "0000000100000000ffffffff");
            assert_eq!(header_hex(file, *b"PCOB", 1), "0000000000000000ffffffff");
        }
        assert_eq!(header_hex(&fresh.ext, *b"PCO2", 0), "0000000100000000");
        assert_eq!(header_hex(&fresh.ext, *b"PCO2", 1), "0000000000000000");
        assert_eq!(crate::parse(&fresh.ext).unwrap().path().as_deref(), Some("?/track.wav"));
    }

    #[test]
    fn re_analysis_repairs_the_old_shape_and_keeps_rekordboxs_sections() {
        let beats = beat_grid_of([(1, 12_800, 0)]);
        let columns = ramp(600);
        // What releases before issue #323 wrote: the full path, memory list
        // first with a zero last word, and only twelve-byte-header `PCO2`s
        // after the waveforms in the `.EXT`.
        let mut old_ext = AnlzBuilder::new();
        old_ext.path("/Music/track.wav").waveform_scroll(b"PWV3", 1, &[0; 4]).waveform_scroll(b"PWV4", 6, &[0; 6])
            .waveform_scroll(b"PWV5", 2, &[0; 2]).empty_cue_list_of(true, 0).empty_cue_list_of(true, 1);
        let old_ext = crate::parse(&old_ext.finish()).unwrap();
        let mut old_dat = AnlzBuilder::new();
        old_dat.path("/Music/track.wav").vbr_table_zero().beat_grid(&beats).empty_cue_list_of(false, 0).empty_cue_list_of(false, 1);
        let old_dat = crate::parse(&old_dat.finish()).unwrap();
        let again = author("?/track.wav", &beats, &columns, Existing { dat: Some(&old_dat), ext: Some(&old_ext), two_ex: None });
        assert_eq!(again, author("?/track.wav", &beats, &columns, Existing::default()), "the same files as a fresh analysis");

        // A rekordbox-analysed track keeps its phrases, vocals and `PWVC`,
        // after the authored sections as rekordbox orders them.
        let mut rb_ext = crate::parse(&again.ext).unwrap();
        rb_ext.sections.push(Section::new(b"PSSI", vec![0; 20], vec![1, 2, 3]));
        let mut rb_two = crate::parse(&again.two_ex).unwrap();
        rb_two.sections.push(Section::new(b"PWVC", vec![0; 2], vec![0, 0x50, 0, 0xd7, 1, 0xf4]));
        rb_two.sections.push(Section::new(b"PVDI", vec![0; 12], vec![7]));
        let kept = author("?/track.wav", &beats, &columns, Existing { ext: Some(&rb_ext), two_ex: Some(&rb_two), ..Existing::default() });
        assert_eq!(tags(&kept.ext), ["PPTH", "PWV3", "PCOB", "PCOB", "PCO2", "PCO2", "PWV5", "PWV4", "PSSI"]);
        assert_eq!(tags(&kept.two_ex), ["PPTH", "PWV7", "PWV6", "PWVC", "PVDI"]);

        // A cue list with cues in it is rekordbox's data and is carried as it is.
        let mut cued = crate::parse(&again.dat).unwrap();
        let hot = cued.sections.iter_mut().find(|s| s.tag == FourCc::new(b"PCOB")).unwrap();
        hot.payload = vec![b'P', b'C', b'P', b'T', 0, 0, 0, 0x1c];
        let carried = author("?/track.wav", &beats, &columns, Existing { dat: Some(&cued), ..Existing::default() });
        let reread = crate::parse(&carried.dat).unwrap();
        let lists: Vec<&Section> = reread.sections.iter().filter(|s| s.tag == FourCc::new(b"PCOB")).collect();
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[0].payload, vec![b'P', b'C', b'P', b'T', 0, 0, 0, 0x1c]);
    }
}
