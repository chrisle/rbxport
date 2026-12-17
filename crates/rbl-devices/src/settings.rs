//! What a selected device's tabs read and write on the stick.
//!
//! Two files hold everything the tabs can change:
//!
//! - `PIONEER/DEVSETTING.DAT` — the display settings a player reads: waveform
//!   colour, current-position marker, overview waveform type, key display.
//! - `PIONEER/rekordbox/exportLibrary.db` — the device name, the browse
//!   categories and sort options, the sub-column, the colour comments and
//!   "Background Color : `OneLibrary`". Read and written by
//!   [`rbl_onelibrary::settings::StickSettings`].
//! - `PIONEER/rekordbox/export.pdb` — copies of the device name and colour
//!   comments, and "Background Color : Device Library" in its `property`
//!   row ([`rbl_pdb::rows::PdbProperty`]).
//!
//! `DEVSETTING.DAT` is 140 bytes and its layout was checked byte for byte
//! against the file on a real rekordbox 7.2.8 export [OBS], and against the
//! rekordcrate and pyrekordbox descriptions of it [REF]:
//!
//! ```text
//!   0x00  u32 LE  0x60          length of the three strings below
//!   0x04  [32]    "PIONEER DJ"  brand, NUL-padded
//!   0x24  [32]    "rekordbox"   software
//!   0x44  [32]    "7.2.11"      version, whatever wrote the file
//!   0x64  u32 LE  32            length of the body
//!   0x68  [32]    body, below
//!   0x88  u16 LE  CRC-16/XMODEM over the 32 body bytes
//!   0x8a  u16     0
//! ```
//!
//! The body: `78 56 34 12 01 00 00 00 01` then, at offsets 9 to 13, the
//! overview waveform type, the waveform colour, a byte that is always `01`,
//! the key display format and the current-position marker, then 18 zeros.
//! The real file read `01 04 01 01 01` there while rekordbox showed Half /
//! 3Band / Classic / CENTER for that stick, which is the check on the enum
//! values. The two `01` bytes whose meaning is not known are carried as read
//! and never changed; one of them may be Waveform Divisions (TIMESCALE on
//! that stick), which is `[UNKNOWN]` until a recording toggles it — so that
//! control is drawn and inert. Body bytes 14, 15 and 16 (file `0x76`–`0x78`)
//! were `01 01 01` after rekordbox 7.2.11 had applied a change on each of
//! its Category, Sort and Color tabs [OBS 2026-09-18 parity run], and `00`
//! from us; the 2026-09-17 run saw only byte 16 vary. [Hypothesis: one flag
//! per customised list.] Carried as read, never set.
//!
//! The CRC was checked against all four setting files on the stick: XMODEM
//! over the body alone reproduces the stored value in `DEVSETTING`,
//! `MYSETTING` and `MYSETTING2`; `DJMMYSETTING` covers the header too [OBS].

use std::{io, path::{Path, PathBuf}};

use rbl_onelibrary::settings::StickSettings;

/// "Waveform color": what a player paints the waveform in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaveformColor {
    #[default]
    Blue,
    Rgb,
    /// Named "3Band" in rekordbox.
    TriBand,
}

/// "Waveform Current Position": where the play marker sits on a CDJ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaveformPosition {
    #[default]
    Center,
    Left,
}

/// "Type of the Overview Waveform".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverviewWaveform {
    #[default]
    Half,
    Full,
}

/// "Key display format".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyDisplay {
    #[default]
    Classic,
    Alphanumeric,
}

/// USB jog-display modes observed in the current rekordbox writer.
/// Other stored values, including legacy zero, are preserved until explicit selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JogImage {
    Artwork,
    Custom,
}

/// The settings in `DEVSETTING.DAT`, with every byte not understood kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevSetting {
    pub overview: OverviewWaveform,
    pub color: WaveformColor,
    pub key_display: KeyDisplay,
    pub position: WaveformPosition,
    /// The version string the file carried, written back as read.
    pub version: String,
    /// The whole 32-byte body as read. The four known bytes are patched
    /// into this on write; everything else goes back out untouched.
    body: [u8; BODY_LEN],
}

const STRINGS_LEN: usize = 0x60;
const BODY_LEN: usize = 32;
/// The two lengths as the file spells them.
const STRINGS_LEN_LE: [u8; 4] = [0x60, 0, 0, 0];
const BODY_LEN_LE: [u8; 4] = [0x20, 0, 0, 0];
const FILE_LEN: usize = 4 + STRINGS_LEN + 4 + BODY_LEN + 4;
const BODY_AT: usize = 4 + STRINGS_LEN + 4;
const BRAND: &str = "PIONEER DJ";
const SOFTWARE: &str = "rekordbox";
/// The version the real stick carried [OBS]; what a file we create says.
// The rekordbox this file's layout was last checked against; what
// rekordbox 7.2.11 itself writes here [OBS 2026-09-18 parity run].
const VERSION: &str = "7.2.11";
/// The body of the real stick's file, defaults for a file we create: the
/// two unexplained `01` bytes as observed, and the four known ones at
/// rekordbox's defaults (Half, BLUE, Classic, CENTER) [OBS]/[REF].
const DEFAULT_BODY: [u8; BODY_LEN] = [
    0x78, 0x56, 0x34, 0x12, 0x01, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];
const OVERVIEW_AT: usize = 9;
const COLOR_AT: usize = 10;
const KEY_AT: usize = 12;
const POSITION_AT: usize = 13;

impl Default for DevSetting {
    fn default() -> Self {
        Self {
            overview: OverviewWaveform::default(),
            color: WaveformColor::default(),
            key_display: KeyDisplay::default(),
            position: WaveformPosition::default(),
            version: VERSION.to_owned(),
            body: DEFAULT_BODY,
        }
    }
}

/// CRC-16/XMODEM: polynomial 0x1021, no reflection, initial 0.
fn crc16_xmodem(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 { crc << 1 } else { (crc << 1) ^ 0x1021 };
        }
    }
    crc
}

fn padded_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

impl DevSetting {
    /// The current writer stores this at file offset 0x77 (body offset 15).
    #[must_use]
    pub fn jog_image(&self) -> Option<JogImage> {
        match self.body[15] {
            1 => Some(JogImage::Artwork),
            2 => Some(JogImage::Custom),
            _ => None,
        }
    }

    /// An explicit jog choice changes only its byte and the existing body CRC.
    /// Do not normalize unrelated settings, strings or trailing reserved bytes.
    #[must_use]
    pub fn patch_jog_image(bytes: &[u8], mode: JogImage) -> Option<Vec<u8>> {
        Self::parse(bytes)?;
        let mut next = bytes.to_vec();
        next[BODY_AT + 15] = match mode { JogImage::Artwork => 1, JogImage::Custom => 2 };
        let crc = crc16_xmodem(&next[BODY_AT..BODY_AT + BODY_LEN]);
        next[BODY_AT + BODY_LEN..BODY_AT + BODY_LEN + 2].copy_from_slice(&crc.to_le_bytes());
        Some(next)
    }

    /// Parses a file. `None` when it is not a `DEVSETTING.DAT` we understand:
    /// the wrong length, a body length other than 32, or a checksum that
    /// does not match — a file we cannot read faithfully is not one to
    /// write back.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != FILE_LEN {
            return None;
        }
        if bytes.get(0..4)? != STRINGS_LEN_LE
            || bytes.get(4 + STRINGS_LEN..BODY_AT)? != BODY_LEN_LE
        {
            return None;
        }
        let body: [u8; BODY_LEN] = bytes.get(BODY_AT..BODY_AT + BODY_LEN)?.try_into().ok()?;
        let stored = u16::from_le_bytes([bytes[BODY_AT + BODY_LEN], bytes[BODY_AT + BODY_LEN + 1]]);
        if stored != crc16_xmodem(&body) {
            return None;
        }
        let version = padded_string(bytes.get(0x44..0x64)?);
        Some(Self {
            overview: match body[OVERVIEW_AT] {
                0x02 => OverviewWaveform::Full,
                _ => OverviewWaveform::Half,
            },
            color: match body[COLOR_AT] {
                0x03 => WaveformColor::Rgb,
                0x04 => WaveformColor::TriBand,
                _ => WaveformColor::Blue,
            },
            key_display: match body[KEY_AT] {
                0x02 => KeyDisplay::Alphanumeric,
                _ => KeyDisplay::Classic,
            },
            position: match body[POSITION_AT] {
                0x02 => WaveformPosition::Left,
                _ => WaveformPosition::Center,
            },
            version,
            body,
        })
    }

    /// The file, ready to write.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut body = self.body;
        body[OVERVIEW_AT] = match self.overview {
            OverviewWaveform::Half => 0x01,
            OverviewWaveform::Full => 0x02,
        };
        body[COLOR_AT] = match self.color {
            WaveformColor::Blue => 0x01,
            WaveformColor::Rgb => 0x03,
            WaveformColor::TriBand => 0x04,
        };
        body[KEY_AT] = match self.key_display {
            KeyDisplay::Classic => 0x01,
            KeyDisplay::Alphanumeric => 0x02,
        };
        body[POSITION_AT] = match self.position {
            WaveformPosition::Center => 0x01,
            WaveformPosition::Left => 0x02,
        };

        let mut out = Vec::with_capacity(FILE_LEN);
        out.extend_from_slice(&STRINGS_LEN_LE);
        for text in [BRAND, SOFTWARE, self.version.as_str()] {
            let mut field = [0_u8; 32];
            let bytes = text.as_bytes();
            let n = bytes.len().min(31);
            field[..n].copy_from_slice(&bytes[..n]);
            out.extend_from_slice(&field);
        }
        out.extend_from_slice(&BODY_LEN_LE);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc16_xmodem(&body).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out
    }
}

/// Where a stick keeps its export: `PIONEER`, or `.PIONEER` when rekordbox
/// wrote it hidden, which a real stick was found to be [OBS]. Defaults to
/// `PIONEER` on a stick that holds neither.
#[must_use]
pub fn export_root(mount_point: &Path) -> PathBuf {
    for name in ["PIONEER", ".PIONEER"] {
        let root = mount_point.join(name);
        if root.join("rekordbox/export.pdb").is_file() || root.join("rekordbox/exportLibrary.db").is_file() || root.join("DEVSETTING.DAT").is_file() {
            return root;
        }
    }
    mount_point.join("PIONEER")
}

/// Everything the device tabs show for one stick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSettings {
    /// `DEVSETTING.DAT`, or `None` when the stick has none we can read.
    pub dev: Option<DevSetting>,
    /// `exportLibrary.db`'s settings, or `None` when the stick has none.
    pub library: Option<StickSettings>,
    /// Menu-only ownership when the SQL library is genuinely absent.
    pub legacy_menus: Option<rbl_export::DeviceMenus>,
    /// "Background Color : Device Library": byte 9 of `export.pdb`'s
    /// `property` row, 0 Default to 8 Purple. `None` when the stick has no
    /// `export.pdb` or the row cannot be read.
    pub device_library_background: Option<u8>,
    /// Whether `export.pdb` is there — "Device Library" in rekordbox's words.
    pub has_device_library: bool,
    /// Whether `exportLibrary.db` is there — "`OneLibrary`".
    pub has_one_library: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("could not update exportLibrary.db: {0}")]
    Library(#[from] rbl_onelibrary::Error),
    #[error(transparent)]
    Root(#[from] rbl_export::ExportError),
    #[error("The device settings changed. Reopen the device and try again.")]
    Changed,
    #[error("The Device Library menu settings could not be updated safely; its settings were left unchanged.")]
    Menus,
}

/// Reads what the stick holds. Never fails: a file that is missing or
/// unreadable is simply absent, and the tabs say so.
#[must_use]
pub fn read(mount_point: &Path) -> DeviceSettings {
    if let Err(e) = recover(mount_point) {
        tracing::error!(error = %e, "device recovery failed; settings unavailable");
        return DeviceSettings {
            dev: None,
            library: None,
            legacy_menus: None,
            device_library_background: None,
            has_device_library: false,
            has_one_library: false,
        };
    }
    read_files(mount_point)
}

// New legacy writes require plain descendants of the selected mount. The
// mount itself may be an OS alias, but no internal library path may redirect.
fn plain_legacy(root: &Path) -> bool {
    [root.to_path_buf(), root.join("rekordbox")].iter().all(|path|
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir()))
        && std::fs::symlink_metadata(root.join("rekordbox/export.pdb"))
            .is_ok_and(|meta| meta.file_type().is_file())
}

fn read_files(mount_point: &Path) -> DeviceSettings {
    read_root(&export_root(mount_point))
}

fn read_dev(root: &Path) -> Option<DevSetting> {
    std::fs::read(root.join("DEVSETTING.DAT"))
        .ok()
        .and_then(|bytes| DevSetting::parse(&bytes))
}

fn pdb_background(bytes: &[u8]) -> Option<u8> {
    rbl_pdb::Pdb::parse(bytes).ok()?.property().map(|property| property.background_color)
}

fn read_root(root: &Path) -> DeviceSettings {
    let dev = read_dev(root);
    let library_path = root.join("rekordbox/exportLibrary.db");
    let has_one_library = library_path.is_file();
    let library = if has_one_library {
        rbl_export::snapshot::read_stick_settings(&library_path)
            .map_err(|e| tracing::warn!(path = %library_path.display(), error = %e, "exportLibrary.db unreadable"))
            .ok()
    } else {
        None
    };
    let pdb_path = root.join("rekordbox/export.pdb");
    let has_device_library = pdb_path.is_file();
    let device_library_background = if has_device_library {
        std::fs::read(&pdb_path)
            .ok()
            .and_then(|bytes| pdb_background(&bytes))
    } else {
        None
    };
    let legacy_menus = if plain_legacy(root) && std::fs::symlink_metadata(&library_path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
        std::fs::read(&pdb_path).ok().and_then(|bytes| rbl_export::read_device_menus(&bytes).ok().flatten())
    } else { None };
    DeviceSettings { dev, library, legacy_menus, device_library_background, has_device_library, has_one_library }
}

/// Writes the settings back.
///
/// `DEVSETTING.DAT` is written whole (it is 140 bytes) and created when the
/// stick had none; `exportLibrary.db` is updated in place and only when the
/// stick has one — the tabs cannot invent a library.
pub fn write(mount_point: &Path, settings: &DeviceSettings) -> Result<(), SettingsError> {
    recover(mount_point)?;
    let root = export_root(mount_point);
    let current = read_root(&root);
    write_changes_recovered(mount_point, &root, &current, settings)
}

/// Writes only the settings groups that changed from a previously read stick.
///
/// Display choices live in `DEVSETTING.DAT`; list and colour-label choices
/// live in `exportLibrary.db`. Keeping those writes independent matters when
/// rekordbox has the USB database open: changing the waveform colour must not
/// touch, or be blocked by, an unchanged database.
pub fn write_changes(
    mount_point: &Path,
    current: &DeviceSettings,
    settings: &DeviceSettings,
) -> Result<(), SettingsError> {
    recover(mount_point)?;
    write_changes_recovered(mount_point, &export_root(mount_point), current, settings)
}

fn write_changes_recovered(
    mount_point: &Path,
    root: &Path,
    current: &DeviceSettings,
    settings: &DeviceSettings,
) -> Result<(), SettingsError> {
    if settings.dev.as_ref().is_none_or(|next| current.dev.as_ref() == Some(next))
        && settings.library.as_ref().is_none_or(|next| current.library.as_ref() == Some(next))
        && settings.device_library_background.is_none_or(|next| current.device_library_background == Some(next))
        && settings.legacy_menus.as_ref().is_none_or(|next| current.legacy_menus.as_ref() == Some(next))
    {
        return Ok(());
    }
    let publication = settings_publication(mount_point)?;
    write_changes_locked(mount_point, root, current, settings, &publication)
}

fn settings_publication(mount_point: &Path) -> Result<rbl_core::durable::Publication, SettingsError> {
    // An already-conflicted volume needs neither a staging directory nor a write lock.
    rbl_export::export_root_name(mount_point)?;
    Ok(rbl_core::durable::Publication::new(mount_point, ".rbxport-publication")?)
}

/// Applies a panel edit to the settings read after recovery and lock acquisition.
/// The caller's validation error is retained; no base is read before serialization.
pub fn edit<E>(
    mount_point: &Path,
    change: impl FnOnce(&DeviceSettings) -> Result<DeviceSettings, E>,
) -> Result<DeviceSettings, E>
where
    E: From<SettingsError>,
{
    recover(mount_point).map_err(SettingsError::from)?;
    let publication = settings_publication(mount_point)?;
    let root = mount_point.join(rbl_export::export_root_name(mount_point).map_err(SettingsError::from)?);
    let current = read_root(&root);
    let next = change(&current)?;
    write_changes_locked(mount_point, &root, &current, &next, &publication)?;
    Ok(read_root(&root))
}

fn write_changes_locked(
    mount_point: &Path,
    root: &Path,
    current: &DeviceSettings,
    settings: &DeviceSettings,
    publication: &rbl_core::durable::Publication,
) -> Result<(), SettingsError> {
    check_settings_root(mount_point, root)?;
    let staged = stage_settings(root, root.strip_prefix(mount_point).map_err(io::Error::other)?, current, settings, publication)?;
    publish_settings(mount_point, root, publication, staged)
}

#[derive(PartialEq, Eq)]
enum SettingsImage {
    Missing,
    Other,
    File(String),
}

fn settings_image(path: &Path) -> Result<SettingsImage, SettingsError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            let digest = rbl_export::incremental::content_digest(path)?.ok_or(SettingsError::Changed)?;
            Ok(SettingsImage::File(digest))
        }
        Ok(_) => Ok(SettingsImage::Other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(SettingsImage::Missing),
        Err(error) => Err(error.into()),
    }
}

#[derive(Default)]
struct StagedSettings {
    inputs: Vec<(&'static str, SettingsImage)>,
    files: Vec<PathBuf>,
}

fn check_settings_root(mount_point: &Path, root: &Path) -> Result<(), SettingsError> {
    if mount_point.join(rbl_export::export_root_name(mount_point)?) != root {
        return Err(SettingsError::Changed);
    }
    Ok(())
}

fn publish_settings(
    mount_point: &Path,
    root: &Path,
    publication: &rbl_core::durable::Publication,
    staged: StagedSettings,
) -> Result<(), SettingsError> {
    if staged.files.is_empty() {
        return Ok(());
    }
    rbl_export::catalogs::commit_player_catalogs_checked(publication, staged.files, || {
        check_settings_root(mount_point, root)?;
        for (path, original) in staged.inputs {
            if settings_image(&root.join(path))? != original {
                return Err(SettingsError::Changed);
            }
        }
        Ok(())
    })
}

fn stage_settings(
    root: &Path,
    relative: &Path,
    current: &DeviceSettings,
    settings: &DeviceSettings,
    publication: &rbl_core::durable::Publication,
) -> Result<StagedSettings, SettingsError> {
    const DEV: &str = "DEVSETTING.DAT";
    const LEGACY: &str = "rekordbox/export.pdb";
    const ONE: &str = "rekordbox/exportLibrary.db";
    const WAL: &str = "rekordbox/exportLibrary.db-wal";
    const CORE: &str = "rekordbox/exportSyncCore.db";
    const CORE_WAL: &str = "rekordbox/exportSyncCore.db-wal";
    let dev_changed = settings.dev.as_ref().is_some_and(|next| current.dev.as_ref() != Some(next));
    let library_changed = settings
        .library
        .as_ref()
        .is_some_and(|next| current.library.as_ref() != Some(next));
    let background_changed = settings.device_library_background.is_some()
        && settings.device_library_background != current.device_library_background;
    let menus_changed = settings.legacy_menus.as_ref().is_some_and(|next| current.legacy_menus.as_ref() != Some(next));
    let mut staged = StagedSettings::default();
    let one = root.join(ONE);
    let update_one = library_changed && one.is_file();
    if update_one {
        rbl_export::catalogs::require_no_catalog_rollback_journal(&root.join("rekordbox"))?;
    }
    let catalog_changed = library_changed || background_changed || menus_changed;
    let inputs = [DEV].into_iter().filter(|_| dev_changed)
        .chain([LEGACY].into_iter().filter(|_| catalog_changed))
        .chain([ONE].into_iter().filter(|_| library_changed || menus_changed))
        .chain([WAL, CORE, CORE_WAL].into_iter().filter(|_| update_one));
    for path in inputs {
        let image = settings_image(&root.join(path))?;
        if (path == DEV && image == SettingsImage::Other)
            || (path == ONE && library_changed && !update_one && image != SettingsImage::Missing)
        {
            return Err(SettingsError::Changed);
        }
        staged.inputs.push((path, image));
    }
    if staged.inputs.is_empty() {
        return Ok(staged);
    }
    if dev_changed && read_dev(root) != current.dev {
        return Err(SettingsError::Changed);
    }
    if library_changed && !update_one && current.library.is_some() {
        return Err(SettingsError::Changed);
    }
    let background = settings.device_library_background.filter(|_| background_changed);
    if background_changed && std::fs::read(root.join(LEGACY)).ok()
        .and_then(|bytes| pdb_background(&bytes)) != current.device_library_background
    {
        return Err(SettingsError::Changed);
    }
    let staged_root = publication.stage().join(relative);
    // Plan every requested legacy table before staging any settings group.
    // A failed second replacement cannot publish the first or DEVSETTING.
    let legacy_pdb = if menus_changed {
        let path = root.join("rekordbox/export.pdb");
        if !std::fs::symlink_metadata(root.join("rekordbox/exportLibrary.db"))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
            return Err(SettingsError::Menus);
        }
        if !plain_legacy(root) { return Err(SettingsError::Menus); }
        let mut bytes = std::fs::read(&path)?;
        let owned = rbl_export::read_device_menus(&bytes).map_err(|_| SettingsError::Menus)?;
        if owned != current.legacy_menus { return Err(SettingsError::Menus); }
        let menus = settings.legacy_menus.as_ref().ok_or(SettingsError::Menus)?;
        menus.validate_change(owned.as_ref().ok_or(SettingsError::Menus)?).map_err(|_| SettingsError::Menus)?;
        let menu_settings = StickSettings { categories: menus.categories.clone(), sorts: menus.sorts.clone(),
            sub_column: menus.sub_column, ..StickSettings::default() };
        let (categories, sorts) = rbl_export::menu_rows(&menu_settings);
        for (kind, rows) in [(17, categories), (18, sorts)] {
            bytes = rbl_pdb::build::replace_single_page_table(&bytes, kind, &rows).ok_or(SettingsError::Menus)?;
        }
        if background_changed {
            let current = rbl_pdb::Pdb::parse(&bytes).ok().and_then(|pdb| pdb.property()).ok_or(SettingsError::Menus)?;
            let mut property = current;
            property.background_color = settings.device_library_background.ok_or(SettingsError::Menus)?;
            let row = rbl_pdb::rows::property_row(&property).ok_or(SettingsError::Menus)?;
            bytes = rbl_pdb::build::replace_single_page_table(&bytes, 19, &[row]).ok_or(SettingsError::Menus)?;
        }
        Some(bytes)
    } else { None };
    // A selected device edits both formats. Preflight the PDB menus before
    // staging OneLibrary, so an unsupported sibling cannot leave a false save.
    let dual_menu_pdb = match current.library.as_ref().zip(settings.library.as_ref()) {
        Some((old, next)) if old.categories != next.categories || old.sorts != next.sorts || old.sub_column != next.sub_column => {
            prepare_dual_menu_pdb(root, next, background)?
        }
        _ => None,
    };
    rbl_core::durable::create_dir_all(staged_root.join("rekordbox"))?;
    if let Some(dev) = settings.dev.as_ref().filter(|_| dev_changed) {
        rbl_core::durable::write(&staged_root.join(DEV), &dev.encode())?;
        staged.files.push(relative.join(DEV));
    }
    if let Some(library) = settings.library.as_ref().filter(|_| update_one) {
        for (path, original) in staged.inputs.iter().filter(|(path, _)| [ONE, WAL].contains(path)) {
            let target = staged_root.join(path);
            match original {
                SettingsImage::File(_) => {
                    std::fs::copy(root.join(path), &target)?;
                    if settings_image(&target)? != *original {
                        return Err(SettingsError::Changed);
                    }
                }
                SettingsImage::Missing if *path == WAL => {}
                _ => return Err(SettingsError::Changed),
            }
        }
        let database = staged_root.join(ONE);
        if Some(&StickSettings::read(&database)?) != current.library.as_ref() {
            return Err(SettingsError::Changed);
        }
        library.write(&database)?;
        staged.files.extend([relative.join(WAL), relative.join("rekordbox/exportLibrary.db-shm"), relative.join(ONE)]);
    }
    if let Some(bytes) = legacy_pdb.or(dual_menu_pdb) {
        rbl_core::durable::write(&staged_root.join("rekordbox/export.pdb"), &bytes)?;
        staged.files.push(relative.join(LEGACY));
    } else if library_changed || background_changed {
        let pdb_path = root.join("rekordbox/export.pdb");
        if let Ok(bytes) = std::fs::read(&pdb_path) {
            let next = updated_pdb(&bytes, settings.library.as_ref().filter(|_| library_changed), background);
            if next != bytes {
                rbl_core::durable::write(&staged_root.join("rekordbox/export.pdb"), &next)?;
                staged.files.push(relative.join(LEGACY));
            }
        }
    }
    Ok(staged)
}

// Called only for an explicit menu edit, while publication owns the device.
fn prepare_dual_menu_pdb(root: &Path, next: &StickSettings, background: Option<u8>) -> Result<Option<Vec<u8>>, SettingsError> {
    let path = root.join("rekordbox/export.pdb");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
        Ok(_) => {
            if !plain_legacy(root) { return Err(SettingsError::Menus); }
            let bytes = std::fs::read(&path)?;
            let owned = rbl_export::read_device_menus(&bytes).map_err(|_| SettingsError::Menus)?.ok_or(SettingsError::Menus)?;
            let menus = rbl_export::DeviceMenus {
                categories: rbl_onelibrary::settings::renumbered(&next.categories),
                sorts: rbl_onelibrary::settings::renumbered(&next.sorts),
                sub_column: next.sub_column,
            };
            menus.validate_change(&owned).map_err(|_| SettingsError::Menus)?;
            let mut updated = updated_pdb_fields(&bytes, Some(next), background, false);
            let (categories, sorts) = rbl_export::menu_rows(next);
            for (kind, rows) in [(17, categories), (18, sorts)] {
                updated = rbl_pdb::build::replace_single_page_table(&updated, kind, &rows)
                    .or_else(|| rbl_pdb::build::replace_table(&updated, kind, &rows))
                    .ok_or(SettingsError::Menus)?;
            }
            Ok(Some(updated))
        }
    }
}

/// `export.pdb` with the device panel's changes applied.
///
/// The colour comments and the device name live in both databases.
/// rekordbox renames a colour comment in `export.pdb` too, and a player reads
/// its names from there [OBS 7.2.11]. A player that reads only `export.pdb`
/// takes its browse categories, sorts and right column from there too
/// (#619). The `property` row carries the device
/// name beside the Device Library background colour [OBS 7.2.14]. A table
/// that cannot be replaced is left as it was.
fn updated_pdb(bytes: &[u8], library: Option<&StickSettings>, background: Option<u8>) -> Vec<u8> {
    updated_pdb_fields(bytes, library, background, true)
}

fn updated_pdb_fields(bytes: &[u8], library: Option<&StickSettings>, background: Option<u8>, include_menus: bool) -> Vec<u8> {
    let mut next = bytes.to_vec();
    if let Some(library) = library {
        let colors: Vec<Vec<u8>> = library
            .colors
            .iter()
            .map(|c| rbl_pdb::rows::color_row(u16::try_from(c.id).unwrap_or(0), &c.name))
            .collect();
        let mut tables = vec![(6, colors)];
        if include_menus {
            let (categories, sorts) = rbl_export::menu_rows(library);
            tables.extend([(17, categories), (18, sorts)]);
        }
        for (page_type, rows) in tables {
            if let Some(replaced) = rbl_pdb::build::replace_single_page_table(&next, page_type, &rows) {
                next = replaced;
            }
        }
    }
    let property = rbl_pdb::Pdb::parse(&next).ok().and_then(|pdb| pdb.property());
    if let Some(current) = property {
        let mut property = current.clone();
        if let Some(library) = library {
            property.device_name.clone_from(&library.device_name);
        }
        if let Some(background) = background {
            property.background_color = background;
        }
        // An unchanged row keeps rekordbox's page as it was.
        if property == current {
            return next;
        }
        let replaced = rbl_pdb::rows::property_row(&property)
            .and_then(|row| rbl_pdb::build::replace_single_page_table(&next, 19, &[row]));
        if let Some(replaced) = replaced {
            next = replaced;
        }
    }
    next
}

/// Recover all device publication journals before exposing database files.
///
/// By path alone: [`read`], [`edit`] and the other settings entry points call
/// this and hold no volume. A workflow that captured the stick's volume first
/// uses [`recover_bound`].
pub fn recover(mount_point: &Path) -> std::io::Result<()> {
    rbl_export::recover(mount_point)
}

/// [`recover`] that refuses a `mount_point` that vanished or no longer names
/// the volume `volume` captured, before and while it takes the write lock.
pub fn recover_bound(mount_point: &Path, volume: &rbl_core::durable::VolumeIdentity) -> std::io::Result<()> {
    rbl_export::recover_bound(mount_point, volume)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// The real stick's file, byte for byte [OBS].
    const REAL: [u8; 140] = [
        0x60, 0x00, 0x00, 0x00, 0x50, 0x49, 0x4f, 0x4e, 0x45, 0x45, 0x52, 0x20, 0x44, 0x4a, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x72, 0x65, 0x6b, 0x6f, 0x72, 0x64, 0x62, 0x6f, 0x78, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x37, 0x2e, 0x32, 0x2e, 0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x78, 0x56, 0x34, 0x12, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x01, 0x04, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8f, 0x1a, 0x00, 0x00,
    ];

    #[test]
    fn explicit_jog_mode_changes_only_its_byte_and_crc() {
        let mut original = DevSetting::default().encode();
        original[0x44..0x48].copy_from_slice(b"test");
        original[BODY_AT + 10] = 0x7f;
        original[FILE_LEN - 1] = 0xa5;
        for old in [0, 1, 2, 0xff] {
            original[0x77] = old;
            let crc = crc16_xmodem(&original[BODY_AT..BODY_AT + BODY_LEN]);
            original[BODY_AT + BODY_LEN..BODY_AT + BODY_LEN + 2].copy_from_slice(&crc.to_le_bytes());
            for (mode, byte) in [(JogImage::Artwork, 1), (JogImage::Custom, 2)] {
                let next = DevSetting::patch_jog_image(&original, mode).unwrap();
                assert_eq!(next[0x77], byte);
                assert_eq!(DevSetting::parse(&next).unwrap().jog_image(), Some(mode));
                for index in 0..FILE_LEN {
                    if index != 0x77 && !(BODY_AT + BODY_LEN..BODY_AT + BODY_LEN + 2).contains(&index) {
                        assert_eq!(next[index], original[index], "byte {index}");
                    }
                }
                assert_eq!(DevSetting::patch_jog_image(&next, mode).unwrap(), next);
            }
        }
        original[0x77] ^= 1;
        assert!(DevSetting::patch_jog_image(&original, JogImage::Artwork).is_none());
    }

    #[test]
    fn the_crc_is_the_one_the_real_files_carry() {
        // Stored little-endian as 8f 1a.
        assert_eq!(crc16_xmodem(&REAL[BODY_AT..BODY_AT + BODY_LEN]), 0x1a8f);
        // The catalogue check value for CRC-16/XMODEM.
        assert_eq!(crc16_xmodem(b"123456789"), 0x31c3);
    }

    #[test]
    fn the_real_file_reads_as_rekordbox_showed_it() {
        let dev = DevSetting::parse(&REAL).expect("parses");
        assert_eq!(dev.overview, OverviewWaveform::Half);
        assert_eq!(dev.color, WaveformColor::TriBand);
        assert_eq!(dev.key_display, KeyDisplay::Classic);
        assert_eq!(dev.position, WaveformPosition::Center);
        // That stick was written by 7.2.8; a file this writes says 7.2.11.
        assert_eq!(dev.version, "7.2.8");
    }

    #[test]
    fn the_real_file_round_trips_byte_for_byte() {
        let dev = DevSetting::parse(&REAL).unwrap();
        assert_eq!(dev.encode(), REAL.to_vec());
    }

    #[test]
    fn a_change_touches_only_its_own_byte_and_the_checksum() {
        let mut dev = DevSetting::parse(&REAL).unwrap();
        dev.color = WaveformColor::Rgb;
        dev.position = WaveformPosition::Left;
        let out = dev.encode();
        assert_eq!(out.len(), REAL.len());
        let differing: Vec<usize> = (0..REAL.len()).filter(|&i| out[i] != REAL[i]).collect();
        assert_eq!(differing, vec![BODY_AT + COLOR_AT, BODY_AT + POSITION_AT, 0x88, 0x89]);
        assert_eq!(DevSetting::parse(&out).unwrap().encode(), out);
    }

    #[test]
    fn a_fresh_file_is_the_real_one_at_rekordboxs_defaults() {
        let out = DevSetting::default().encode();
        let parsed = DevSetting::parse(&out).expect("our own file parses");
        assert_eq!(parsed, DevSetting::default());
        // Same everywhere except the one setting that stick had changed and
        // the version, "7.2.8" there and "7.2.11" here (bytes 0x48, 0x49:
        // "8" against "11").
        let differing: Vec<usize> = (0..REAL.len()).filter(|&i| out[i] != REAL[i]).collect();
        assert_eq!(differing, vec![0x48, 0x49, BODY_AT + COLOR_AT, 0x88, 0x89]);
    }

    #[test]
    fn a_damaged_file_is_refused_rather_than_rewritten() {
        let mut bad = REAL;
        bad[BODY_AT + COLOR_AT] = 0x03; // without fixing the checksum
        assert!(DevSetting::parse(&bad).is_none());
        assert!(DevSetting::parse(&REAL[..100]).is_none());
        let mut wrong_len = REAL;
        wrong_len[4 + STRINGS_LEN] = 40;
        assert!(DevSetting::parse(&wrong_len).is_none());
    }

    #[test]
    fn a_stick_with_nothing_reads_as_nothing_and_a_written_file_reads_back() {
        let stick = tempfile::tempdir().unwrap();
        let empty = read(stick.path());
        assert_eq!(empty.dev, None);
        assert_eq!(empty.library, None);
        assert!(!empty.has_device_library);
        assert!(!empty.has_one_library);

        let dev = DevSetting { key_display: KeyDisplay::Alphanumeric, ..DevSetting::default() };
        write(stick.path(), &DeviceSettings { dev: Some(dev.clone()), ..empty }).unwrap();
        let back = read(stick.path()).dev.expect("a file now");
        assert_eq!(back.key_display, KeyDisplay::Alphanumeric);
        assert_eq!(back.encode(), dev.encode());
        assert!(stick.path().join("PIONEER/DEVSETTING.DAT").is_file());
    }

    #[test]
    fn a_display_change_does_not_touch_unchanged_library_settings() {
        let stick = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(stick.path().join("PIONEER")).unwrap();
        let current = DeviceSettings {
            dev: Some(DevSetting::default()),
            library: Some(StickSettings::default()),
            legacy_menus: None,
            device_library_background: None,
            has_device_library: true,
            has_one_library: true,
        };
        std::fs::write(
            stick.path().join("PIONEER/DEVSETTING.DAT"),
            current.dev.as_ref().unwrap().encode(),
        )
        .unwrap();
        let mut next = current.clone();
        next.dev.as_mut().unwrap().color = WaveformColor::Rgb;

        // There is deliberately no exportLibrary.db fixture. The unchanged
        // library half must not be opened merely to write DEVSETTING.DAT.
        write_changes(stick.path(), &current, &next).unwrap();

        let written = read(stick.path()).dev.expect("the display file remains readable");
        assert_eq!(written.color, WaveformColor::Rgb);
        assert!(!stick.path().join("PIONEER/rekordbox/exportLibrary.db").exists());
    }

    #[test]
    fn a_wal_commit_after_staging_blocks_both_settings_groups() {
        let stick = tempfile::tempdir().unwrap();
        let mount = stick.path();
        assert!(rbl_export::create_library(mount, None, &[], None).unwrap());
        let root = export_root(mount);
        let database = root.join("rekordbox/exportLibrary.db");
        let classic = root.join("rekordbox/export.pdb");
        let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
        let mode: String = writer.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)).unwrap();
        assert_eq!(mode, "wal");
        writer.execute_batch("PRAGMA wal_autocheckpoint=0").unwrap();
        let current = read_root(&root);
        let mut next = current.clone();
        next.library.as_mut().unwrap().device_name = "Panel name".into();
        next.dev.get_or_insert_default().color = WaveformColor::Rgb;
        let publication = settings_publication(mount).unwrap();
        let staged = stage_settings(&root, root.strip_prefix(mount).unwrap(), &current, &next, &publication).unwrap();

        writer.execute("UPDATE property SET deviceName='External name'", []).unwrap();
        let paths = [database.clone(), database.with_extension("db-wal"), classic];
        let before = paths.each_ref().map(|path| std::fs::read(path).unwrap());
        let error = publish_settings(mount, &root, &publication, staged).unwrap_err();
        assert!(error.to_string().contains("device settings changed"), "{error}");
        assert_eq!(paths.each_ref().map(|path| std::fs::read(path).unwrap()), before);
        assert!(!root.join("DEVSETTING.DAT").exists());
        assert!(!rbl_export::recovery_pending(mount));
    }

    #[test]
    fn both_background_colours_are_written_where_rekordbox_keeps_them() {
        let stick = tempfile::tempdir().unwrap();
        assert!(rbl_export::create_library(stick.path(), None, &[], None).unwrap());
        let current = read(stick.path());
        assert_eq!(current.device_library_background, Some(0));
        assert_eq!(current.library.as_ref().unwrap().background_color_type, 0);

        // OneLibrary Purple, Device Library Yellow, and a new name.
        let mut next = current.clone();
        let library = next.library.as_mut().unwrap();
        library.background_color_type = 8;
        library.device_name = "FRIDAY".to_owned();
        next.device_library_background = Some(4);
        write_changes(stick.path(), &current, &next).unwrap();

        let back = read(stick.path());
        assert_eq!(back.library.as_ref().unwrap().background_color_type, 8);
        assert_eq!(back.device_library_background, Some(4));
        let bytes = std::fs::read(stick.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
        let property = rbl_pdb::Pdb::parse(&bytes).unwrap().property().unwrap();
        assert_eq!(property.device_name, "FRIDAY");
        assert_eq!(property.background_color, 4);

        // Only the Device Library colour: exportLibrary.db is not rewritten.
        let library_path = stick.path().join("PIONEER/rekordbox/exportLibrary.db");
        let library_before = std::fs::read(&library_path).unwrap();
        let mut blue = back.clone();
        blue.device_library_background = Some(7);
        write_changes(stick.path(), &back, &blue).unwrap();
        assert_eq!(read(stick.path()).device_library_background, Some(7));
        assert_eq!(std::fs::read(&library_path).unwrap(), library_before);
    }

    // A valid menu can have more than one data page after another writer edits it.
    fn split_sort_pages(bytes: &[u8]) -> Vec<u8> {
        use rbl_pdb::build::{PageBuilder, PAGE_HEADER_LEN};
        let pdb = rbl_pdb::Pdb::parse(bytes).unwrap();
        let size = usize::try_from(pdb.page_size).unwrap();
        let table = pdb.table(rbl_pdb::PageType::Sorts).unwrap();
        let rows: Vec<_> = pdb.rows(table).iter().map(|row| bytes[row.offset..row.offset + 8].to_vec()).collect();
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let entry = (0..usize::try_from(word(8)).unwrap()).map(|i| 28 + i * 16).find(|at| word(*at) == 18).unwrap();
        let first = usize::try_from(word(entry + 8)).unwrap();
        let data = word(first * size + PAGE_HEADER_LEN + 4);
        let extra = u32::try_from(bytes.len() / size).unwrap();
        let candidate = extra + 1;
        let sequence = word(0x14);
        let mut out = bytes.to_vec();
        for (index, next, entries) in [(data, extra, &rows[..8]), (extra, candidate, &rows[8..])] {
            let mut page = PageBuilder::new(size, index, 18, next);
            for row in entries { page.push_row(row); }
            let at = usize::try_from(index).unwrap() * size;
            out.resize(out.len().max(at + size), 0);
            out[at..at + size].copy_from_slice(&page.finish_with(sequence));
        }
        for (at, value) in [(entry + 4, candidate), (entry + 12, extra), (0x0c, candidate + 1), (0x14, sequence + 1)] {
            out[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        assert!(rbl_export::read_device_menus(&out).unwrap().is_some());
        out
    }

    #[test]
    fn dual_menu_edit_updates_valid_split_sort_pages() {
        let stick = tempfile::tempdir().unwrap();
        rbl_export::create_library(stick.path(), None, &[], None).unwrap();
        let pdb_path = stick.path().join("PIONEER/rekordbox/export.pdb");
        let original = std::fs::read(&pdb_path).unwrap();
        let fragmented = split_sort_pages(&original);
        assert!(rbl_pdb::build::replace_single_page_table(&fragmented, 18, &[]).is_none());
        std::fs::write(&pdb_path, &fragmented).unwrap();
        let current = read(stick.path());
        let mut next = current.clone();
        let library = next.library.as_mut().unwrap();
        library.sub_column = Some(2);
        let playlist = library.categories.iter_mut().find(|slot| slot.menu_item == 17).unwrap();
        playlist.seq = 1;
        library.categories.iter_mut().find(|slot| slot.menu_item == 2).unwrap().seq = 5;
        write_changes(stick.path(), &current, &next).unwrap();
        let written = std::fs::read(&pdb_path).unwrap();
        let menus = rbl_export::read_device_menus(&written).unwrap().unwrap();
        assert_eq!(menus.sub_column, Some(2));
        let one = StickSettings::read(&stick.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
        let by_id = |mut slots: Vec<rbl_onelibrary::settings::MenuSlot>| { slots.sort_by_key(|slot| slot.id); slots };
        assert_eq!(by_id(menus.categories), by_id(one.categories));
        assert_eq!(by_id(menus.sorts), by_id(one.sorts));
        assert_eq!(one.sub_column, Some(2));
        // No other table's pages may change.
        let pdb = rbl_pdb::Pdb::parse(&fragmented).unwrap();
        for table in &pdb.tables {
            if matches!(table.page_type, rbl_pdb::PageType::Categories | rbl_pdb::PageType::Sorts) { continue; }
            let size = usize::try_from(pdb.page_size).unwrap();
            let pages: std::collections::BTreeSet<_> = pdb.rows(table).iter()
                .map(|row| row.offset / size).chain([usize::try_from(table.first_page).unwrap()]).collect();
            for page in pages {
                let at = page * size;
                assert_eq!(&written[at..at + size], &fragmented[at..at + size]);
            }
        }
    }

    #[test]
    fn dual_menu_edit_distinguishes_absent_from_unreadable_or_unsupported_pdb() {
        for kind in ["absent", "unreadable", "unsupported"] {
            let stick = tempfile::tempdir().unwrap();
            rbl_export::create_library(stick.path(), None, &[], None).unwrap();
            let path = stick.path().join("PIONEER/rekordbox/export.pdb");
            if kind == "unsupported" {
                let mut bytes = std::fs::read(&path).unwrap();
                let count = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
                for i in 0..usize::try_from(count).unwrap() {
                    let at = 28 + i * 16;
                    if bytes[at..at + 4] == 18_u32.to_le_bytes() { bytes[at..at + 4].copy_from_slice(&99_u32.to_le_bytes()); }
                }
                std::fs::write(&path, bytes).unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
                if kind == "unreadable" { std::fs::create_dir(&path).unwrap(); }
            }
            let current = read(stick.path());
            let one_path = stick.path().join("PIONEER/rekordbox/exportLibrary.db");
            let before_one = std::fs::read(&one_path).unwrap();
            let before_pdb = std::fs::read(&path).ok();
            let mut next = current.clone();
            next.library.as_mut().unwrap().sub_column = Some(2);
            let result = write_changes(stick.path(), &current, &next);
            if kind == "absent" {
                result.unwrap();
                assert_eq!(read(stick.path()).library.unwrap().sub_column, Some(2));
                assert!(!path.exists());
            } else {
                assert!(result.is_err(), "{kind} sibling must not falsely report a dual menu save");
                assert_eq!(std::fs::read(&one_path).unwrap(), before_one);
                assert_eq!(std::fs::read(&path).ok(), before_pdb);
                // An unrelated display edit does not request a menu rewrite.
                let mut display = current.clone();
                display.dev.get_or_insert_with(DevSetting::default).position = WaveformPosition::Left;
                write_changes(stick.path(), &current, &display).unwrap();
                assert_eq!(std::fs::read(&one_path).unwrap(), before_one);
                assert_eq!(std::fs::read(&path).ok(), before_pdb);
                let displayed = read(stick.path());
                let mut renamed = displayed.clone();
                renamed.library.as_mut().unwrap().device_name = "Menu unchanged".into();
                write_changes(stick.path(), &displayed, &renamed).unwrap();
                assert_eq!(read(stick.path()).library.unwrap().device_name, "Menu unchanged");
                if kind == "unsupported" {
                    let bytes = std::fs::read(&path).unwrap();
                    let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
                    assert!(pdb.table(rbl_pdb::PageType::Sorts).is_none());
                }
            }
        }
    }

    #[test]
    fn a_menu_change_is_written_into_export_pdb_too() {
        let stick = tempfile::tempdir().unwrap();
        assert!(rbl_export::create_library(stick.path(), None, &[], None).unwrap());
        let current = read(stick.path());

        // BPM shown as a category and chosen as the column beside the title.
        let mut next = current.clone();
        let library = next.library.as_mut().unwrap();
        let bpm = library.categories.iter_mut().find(|c| c.menu_item == 5).unwrap();
        bpm.visible = true;
        bpm.seq = 11;
        library.sub_column = Some(5);
        write_changes(stick.path(), &current, &next).unwrap();

        let bytes = std::fs::read(stick.path().join("PIONEER/rekordbox/export.pdb")).unwrap();
        let pdb = rbl_pdb::Pdb::parse(&bytes).unwrap();
        let rows = |kind| {
            let table = pdb.table(kind).unwrap();
            pdb.rows(table).iter().map(|row| bytes[row.offset..row.offset + 8].to_vec()).collect::<Vec<_>>()
        };
        let (categories, sorts) = rbl_export::menu_rows(next.library.as_ref().unwrap());
        assert_eq!(rows(rbl_pdb::PageType::Categories), categories);
        assert_eq!(rows(rbl_pdb::PageType::Sorts), sorts);
        // The bytes themselves, not only menu_rows' output: BPM shown eleventh,
        // BPM the right column, and COMMENTS no longer the right column.
        let categories_written = rows(rbl_pdb::PageType::Categories);
        let sorts_written = rows(rbl_pdb::PageType::Sorts);
        assert!(categories_written.contains(&vec![0x05, 0x00, 0x06, 0x00, 0x05, 0x00, 0x0b, 0x00]));
        assert!(sorts_written.contains(&vec![0x05, 0x00, 0x04, 0x00, 0x02, 0x05, 0x00, 0x00]));
        assert!(sorts_written.contains(&vec![0x15, 0x00, 0x07, 0x00, 0x01, 0x00, 0x00, 0x00]));
    }

    #[test]
    fn a_library_change_leaves_an_unchanged_property_page_alone() {
        let current = StickSettings::default();
        let property = rbl_pdb::rows::PdbProperty { created_date: "2026-05-08".to_owned(), ..Default::default() };
        let mut file = rbl_pdb::build::FileBuilder::new(4096);
        file.add_table(19, &[rbl_pdb::rows::property_row(&property).unwrap()]);
        let bytes = file.finish();
        assert_eq!(updated_pdb(&bytes, Some(&current), None), bytes);
        assert_eq!(updated_pdb(&bytes, None, Some(0)), bytes);
        assert_ne!(updated_pdb(&bytes, None, Some(5)), bytes);
    }

    #[test]
    fn a_hidden_export_root_is_found() {
        let stick = tempfile::tempdir().unwrap();
        assert_eq!(export_root(stick.path()), stick.path().join("PIONEER"));
        std::fs::create_dir_all(stick.path().join(".PIONEER/rekordbox")).unwrap();
        std::fs::write(stick.path().join(".PIONEER/rekordbox/export.pdb"), b"x").unwrap();
        assert_eq!(export_root(stick.path()), stick.path().join(".PIONEER"));
    }
}
