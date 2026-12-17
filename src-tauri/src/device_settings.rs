//! The device tabs: reading a stick's settings and writing them back.
//!
//! Wire shape and commands together, kept out of `commands.rs` because they
//! share nothing with the library. What is on the stick and what each field
//! means is `rbl_devices::settings`' business; this only translates.

pub(crate) mod catalog_backups;
pub(crate) mod device_backups;

use std::path::Path;

use rbl_devices::settings::{
    DevSetting, DeviceSettings, KeyDisplay, OverviewWaveform, WaveformColor, WaveformPosition,
};
use rbl_onelibrary::settings::{ColorName, MenuSlot, StickSettings};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult, ErrorKind};

/// One browse category or sort option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuSlotDto {
    pub id: i64,
    pub menu_item: i64,
    pub name: String,
    pub seq: i64,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorNameDto {
    pub id: i64,
    pub name: String,
}

/// Everything the six tabs show. A few kilobytes at most: 22 categories, 17
/// sorts, 8 colours.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
// Presence/capability flags describe optional device files, not a state machine.
#[allow(clippy::struct_excessive_bools)]
pub struct DeviceSettingsDto {
    /// Whether `export.pdb` is on the stick — "Device Library".
    pub has_device_library: bool,
    /// Whether `exportLibrary.db` is on the stick — "`OneLibrary`".
    pub has_one_library: bool,
    /// Whether `DEVSETTING.DAT` was read. When false the four display
    /// settings below are rekordbox's defaults and a write creates the file.
    pub has_dev_setting: bool,
    /// `blue` | `rgb` | `3band`
    pub waveform_color: String,
    /// `center` | `left`
    pub waveform_position: String,
    /// `half` | `full`
    pub overview_waveform: String,
    /// `classic` | `alphanumeric`
    pub key_display: String,
    /// Whether the library settings below were read; when false the stick
    /// has no `exportLibrary.db` and they are not written.
    pub has_library_settings: bool,
    /// Category, sort and column rows can be written without a SQL library.
    #[serde(default)]
    pub has_menu_settings: bool,
    pub device_name: String,
    /// "Background Color : `OneLibrary`": `property.backGroundColorType`,
    /// 0 Default, 1 Pink .. 8 Purple.
    pub background_color_type: i64,
    /// "Background Color : Device Library", from `export.pdb`'s `property`
    /// row, same values. `None` when the stick has no such row.
    pub device_library_background_color_type: Option<i64>,
    pub categories: Vec<MenuSlotDto>,
    pub sorts: Vec<MenuSlotDto>,
    pub sub_column: Option<i64>,
    pub colors: Vec<ColorNameDto>,
}

fn slot_dto(slot: &MenuSlot) -> MenuSlotDto {
    MenuSlotDto {
        id: slot.id,
        menu_item: slot.menu_item,
        name: slot.name.clone(),
        seq: slot.seq,
        visible: slot.visible,
    }
}

fn slot_from(dto: &MenuSlotDto) -> MenuSlot {
    MenuSlot {
        id: dto.id,
        menu_item: dto.menu_item,
        name: dto.name.clone(),
        seq: dto.seq,
        visible: dto.visible,
    }
}

pub fn to_dto(settings: &DeviceSettings) -> DeviceSettingsDto {
    let default_dev = DevSetting::default();
    let dev = settings.dev.as_ref().unwrap_or(&default_dev);
    let default_library = StickSettings::default();
    let library = settings.library.as_ref().unwrap_or(&default_library);
    let menus = settings.legacy_menus.as_ref().filter(|_| settings.library.is_none());
    DeviceSettingsDto {
        has_device_library: settings.has_device_library,
        has_one_library: settings.has_one_library,
        has_dev_setting: settings.dev.is_some(),
        waveform_color: match dev.color {
            WaveformColor::Blue => "blue",
            WaveformColor::Rgb => "rgb",
            WaveformColor::TriBand => "3band",
        }
        .to_owned(),
        waveform_position: match dev.position {
            WaveformPosition::Center => "center",
            WaveformPosition::Left => "left",
        }
        .to_owned(),
        overview_waveform: match dev.overview {
            OverviewWaveform::Half => "half",
            OverviewWaveform::Full => "full",
        }
        .to_owned(),
        key_display: match dev.key_display {
            KeyDisplay::Classic => "classic",
            KeyDisplay::Alphanumeric => "alphanumeric",
        }
        .to_owned(),
        has_library_settings: settings.library.is_some(),
        has_menu_settings: settings.library.is_some() || settings.legacy_menus.is_some(),
        device_name: library.device_name.clone(),
        background_color_type: library.background_color_type,
        device_library_background_color_type: settings.device_library_background.map(i64::from),
        categories: menus.map_or(&library.categories, |m| &m.categories).iter().map(slot_dto).collect(),
        sorts: menus.map_or(&library.sorts, |m| &m.sorts).iter().map(slot_dto).collect(),
        sub_column: menus.map_or(library.sub_column, |m| m.sub_column),
        colors: library
            .colors
            .iter()
            .map(|c| ColorNameDto { id: c.id, name: c.name.clone() })
            .collect(),
    }
}

/// What to write, given what the stick currently holds.
///
/// The unexplained bytes of `DEVSETTING.DAT` come from the file as read, so
/// the current settings are the base and the wire values are applied over
/// them. A stick without the file gets the defaults plus the changes.
pub fn apply(current: &DeviceSettings, dto: &DeviceSettingsDto) -> AppResult<DeviceSettings> {
    let mut dev = current.dev.clone().unwrap_or_default();
    dev.color = match dto.waveform_color.as_str() {
        "blue" => WaveformColor::Blue,
        "rgb" => WaveformColor::Rgb,
        "3band" => WaveformColor::TriBand,
        other => return Err(bad_value("Waveform color", other)),
    };
    dev.position = match dto.waveform_position.as_str() {
        "center" => WaveformPosition::Center,
        "left" => WaveformPosition::Left,
        other => return Err(bad_value("Waveform Current Position", other)),
    };
    dev.overview = match dto.overview_waveform.as_str() {
        "half" => OverviewWaveform::Half,
        "full" => OverviewWaveform::Full,
        other => return Err(bad_value("Type of the Overview Waveform", other)),
    };
    dev.key_display = match dto.key_display.as_str() {
        "classic" => KeyDisplay::Classic,
        "alphanumeric" => KeyDisplay::Alphanumeric,
        other => return Err(bad_value("Key display format", other)),
    };

    // Library settings only go to a stick that has a library to hold them.
    let library = match current.library.as_ref() {
        Some(existing) => Some(StickSettings {
            device_name: dto.device_name.trim().to_owned(),
            background_color_type: background(
                "Background Color : OneLibrary",
                dto.background_color_type,
                existing.background_color_type,
            )?,
            categories: dto.categories.iter().map(slot_from).collect(),
            sorts: dto.sorts.iter().map(slot_from).collect(),
            sub_column: dto.sub_column,
            colors: dto
                .colors
                .iter()
                .map(|c| ColorName { id: c.id, name: c.name.clone() })
                .collect(),
            property_7_3: existing.property_7_3.clone(),
        }),
        None => None,
    };
    let legacy_menus = match current.legacy_menus.as_ref().filter(|_| current.library.is_none()) {
        Some(existing) => {
            let next = rbl_export::DeviceMenus {
                categories: dto.categories.iter().map(slot_from).collect(),
                sorts: dto.sorts.iter().map(slot_from).collect(),
                sub_column: dto.sub_column,
            };
            next.validate_change(existing).map_err(|_| AppError::new(ErrorKind::Malformed, rbl_devices::settings::SettingsError::Menus.to_string()))?;
            Some(next)
        }
        None if dto.has_menu_settings && current.library.is_none() => return Err(AppError::new(ErrorKind::Malformed, rbl_devices::settings::SettingsError::Menus.to_string())),
        None => None,
    };
    // Only a stick whose `export.pdb` has a `property` row can hold it.
    let device_library_background =
        match (current.device_library_background, dto.device_library_background_color_type) {
            (Some(existing), Some(wanted)) => {
                let value =
                    background("Background Color : Device Library", wanted, i64::from(existing))?;
                Some(u8::try_from(value).unwrap_or(existing))
            }
            (existing, _) => existing,
        };

    Ok(DeviceSettings {
        dev: Some(dev),
        library,
        legacy_menus,
        device_library_background,
        has_device_library: current.has_device_library,
        has_one_library: current.has_one_library,
    })
}

fn stale_settings() -> AppError {
    rbl_devices::settings::SettingsError::Changed.into()
}

fn merge_setting<T: Eq>(latest: &mut T, observed: &T, requested: T) -> AppResult<()> {
    if *observed != requested {
        if *latest != *observed && *latest != requested {
            return Err(stale_settings());
        }
        *latest = requested;
    }
    Ok(())
}

fn apply_panel_edit(
    current: &DeviceSettings,
    observed: &DeviceSettingsDto,
    requested: DeviceSettingsDto,
) -> AppResult<DeviceSettings> {
    let mut latest = to_dto(current);
    let menus_changed = observed.categories != requested.categories
        || observed.sorts != requested.sorts
        || observed.sub_column != requested.sub_column;
    let name_changed = observed.device_name != requested.device_name;
    let library_changed = name_changed
        || observed.colors != requested.colors
        || observed.background_color_type != requested.background_color_type;
    if (menus_changed && (!latest.has_menu_settings || latest.has_one_library != observed.has_one_library))
        || (library_changed && !latest.has_library_settings)
        || (observed.device_library_background_color_type != requested.device_library_background_color_type
            && latest.device_library_background_color_type.is_none())
    {
        return Err(stale_settings());
    }

    macro_rules! merge {
        ($($field:ident),+ $(,)?) => {
            $(merge_setting(&mut latest.$field, &observed.$field, requested.$field)?;)+
        };
    }
    merge!(
        waveform_color, waveform_position, overview_waveform, key_display,
        device_name, background_color_type, device_library_background_color_type,
        categories, sorts, sub_column, colors,
    );
    let mut next = apply(current, &latest)?;
    if let Some(library) = next.library.as_mut().filter(|_| !name_changed) {
        library.device_name = latest.device_name;
    }
    if current.dev.is_none() && next.dev.as_ref() == Some(&DevSetting::default()) {
        next.dev = None;
    }
    Ok(next)
}

/// What a stick with no settings of its own is given on export: the
/// Preferences window's DJ System pane. Null rows mean the reference rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickDefaultsDto {
    pub waveform_color: String,
    pub waveform_position: String,
    pub overview_waveform: String,
    pub key_display: String,
    pub categories: Option<Vec<MenuSlotDto>>,
    pub sorts: Option<Vec<MenuSlotDto>>,
    pub sub_column: Option<i64>,
}

/// The reference rows a fresh `exportLibrary.db` starts from.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceStickSettingsDto {
    pub categories: Vec<MenuSlotDto>,
    pub sorts: Vec<MenuSlotDto>,
}

/// rekordbox's reference browse categories and sort options: what the DJ
/// System pane edits against when nothing has been stored.
#[tauri::command]
pub fn reference_stick_settings() -> ReferenceStickSettingsDto {
    let reference = StickSettings::default();
    ReferenceStickSettingsDto {
        categories: reference.categories.iter().map(slot_dto).collect(),
        sorts: reference.sorts.iter().map(slot_dto).collect(),
    }
}

/// The library rows a fresh stick's export starts from, given the defaults
/// and the library's eight colour names, 1 to 8. rekordbox seeds a new
/// stick's colour comments from the library's (Preferences › Advanced ›
/// Browse › Color); a stick that has its own keeps them, and the device
/// panel's Color tab edits those.
pub fn library_defaults(dto: Option<&StickDefaultsDto>, color_names: &[String]) -> StickSettings {
    let mut settings = StickSettings::default();
    if let Some(dto) = dto {
        if let Some(categories) = &dto.categories {
            settings.categories = categories.iter().map(slot_from).collect();
        }
        if let Some(sorts) = &dto.sorts {
            settings.sorts = sorts.iter().map(slot_from).collect();
        }
        settings.sub_column = dto.sub_column;
    }
    for color in &mut settings.colors {
        let named = usize::try_from(color.id).ok().and_then(|id| id.checked_sub(1)).and_then(|at| color_names.get(at));
        if let Some(name) = named.filter(|name| !name.is_empty()) {
            color.name.clone_from(name);
        }
    }
    settings
}

/// The `DEVSETTING.DAT` a fresh stick is given: rekordbox's file at the
/// defaults, with the four choices applied over it.
pub fn dev_defaults(dto: &StickDefaultsDto) -> AppResult<DevSetting> {
    let mut dev = DevSetting::default();
    dev.color = match dto.waveform_color.as_str() {
        "blue" => WaveformColor::Blue,
        "rgb" => WaveformColor::Rgb,
        "3band" => WaveformColor::TriBand,
        other => return Err(bad_value("Waveform color", other)),
    };
    dev.position = match dto.waveform_position.as_str() {
        "center" => WaveformPosition::Center,
        "left" => WaveformPosition::Left,
        other => return Err(bad_value("Waveform Current Position", other)),
    };
    dev.overview = match dto.overview_waveform.as_str() {
        "half" => OverviewWaveform::Half,
        "full" => OverviewWaveform::Full,
        other => return Err(bad_value("Type of the Overview Waveform", other)),
    };
    dev.key_display = match dto.key_display.as_str() {
        "classic" => KeyDisplay::Classic,
        "alphanumeric" => KeyDisplay::Alphanumeric,
        other => return Err(bad_value("Key display format", other)),
    };
    Ok(dev)
}

/// Gives a stick that holds an export but no `DEVSETTING.DAT` the defaults,
/// when the device panel opens on it — which is when rekordbox writes one
/// too. A stick that has one keeps it; a stick with no export gets nothing.
#[tauri::command]
pub async fn write_device_defaults(path: String, defaults: StickDefaultsDto) -> AppResult<DeviceSettingsDto> {
    crate::commands::blocking("write_device_defaults", move || {
        let mount = Path::new(&path);
        if !mount.is_dir() {
            return Err(AppError::new(ErrorKind::NotFound, "That device is no longer connected."));
        }
        initialize_device_defaults(mount, &defaults)
    })
    .await
}

fn initialize_device_defaults(mount: &Path, defaults: &StickDefaultsDto) -> AppResult<DeviceSettingsDto> {
    // The Devices tree reports competing roots. General can still show the
    // settings it read while the optional initialization skips that device.
    if rbl_export::export_root_name(mount).is_ok() && rbl_devices::inspect(mount).is_some() {
        write_dev_defaults(mount, defaults)?;
    }
    Ok(to_dto(&rbl_devices::settings::read(mount)))
}

/// Gives a stick that has no `DEVSETTING.DAT` the defaults. A stick that
/// has one keeps it. Called from inside a `blocking` closure, which is
/// `spawn_blocking` with a name; never from the async thread.
pub fn write_dev_defaults(mount: &Path, dto: &StickDefaultsDto) -> AppResult<()> {
    // Existing leaves need no writable stage, including on read-only media.
    // If absent here, recheck under the publication lock before creating it.
    rbl_devices::settings::recover(mount)
        .map_err(|error| AppError::new(ErrorKind::Internal, error.to_string()))?;
    let root = rbl_export::export_root_name(mount).map_err(|error| crate::device_library::device_error(&error))?;
    match std::fs::symlink_metadata(mount.join(root).join("DEVSETTING.DAT")) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => return Err(AppError::new(ErrorKind::Internal, error.to_string())),
    }
    rbl_devices::settings::edit(mount, |current| -> AppResult<DeviceSettings> {
        let root = rbl_export::export_root_name(mount).map_err(|error| crate::device_library::device_error(&error))?;
        match std::fs::symlink_metadata(mount.join(root).join("DEVSETTING.DAT")) {
            Ok(_) => return Ok(current.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(AppError::new(ErrorKind::Internal, error.to_string())),
        }
        Ok(DeviceSettings { dev: Some(dev_defaults(dto)?), library: None, ..current.clone() })
    }).map(|_| ())
}

/// The highest background colour: 0 Default, 1 Pink .. 8 Purple.
const MAX_BACKGROUND: i64 = 8;

/// A background colour from the wire. A value the stick already holds is
/// kept even when it is not one of the nine, so a newer rekordbox's value
/// survives a save that did not touch it.
fn background(field: &str, wanted: i64, existing: i64) -> AppResult<i64> {
    if wanted == existing || (0..=MAX_BACKGROUND).contains(&wanted) {
        Ok(wanted)
    } else {
        Err(bad_value(field, &wanted.to_string()))
    }
}

fn bad_value(field: &str, value: &str) -> AppError {
    AppError::new(ErrorKind::Malformed, format!("{field}: {value:?} is not a choice."))
}

/// Gives a stick that holds no database the folders rekordbox creates the
/// moment a drive is connected, then reads its settings.
///
/// The DJ System pane's "create music database folders" switch decides
/// whether the device panel asks for this; the panel asks when it opens a
/// device whose settings came back without a Device Library. The empty
/// database starts from `defaults` (the pane's choices) so the Category,
/// Sort, Column and Color tabs have rows to edit before any export. A
/// stick that already has a database is read and left as it is. The stick
/// is written as the loaded library's, so a library that is not loaded or
/// has no readable id is refused first.
#[tauri::command]
pub async fn ensure_device_library(
    state: tauri::State<'_, std::sync::Arc<crate::state::AppState>>,
    path: String,
    defaults: Option<StickDefaultsDto>,
) -> AppResult<DeviceSettingsDto> {
    let state = std::sync::Arc::clone(&state);
    crate::commands::blocking("ensure_device_library", move || ensure_library(&state, Path::new(&path), defaults.as_ref())).await
}

/// [`ensure_device_library`] without the command wrapper.
///
/// The stick is written as the loaded library's: its sync record, manifest
/// owner and tags name the library by id. A library that is not loaded, or
/// has no id, or whose id cannot be read, owns nothing, so it is refused
/// before the stick is touched, whether the stick is blank or already holds a
/// database. Writing as owner 0 would let any other library without an id
/// take the stick over (#774).
fn ensure_library(state: &crate::state::AppState, mount: &Path, defaults: Option<&StickDefaultsDto>) -> AppResult<DeviceSettingsDto> {
    if !mount.is_dir() {
        return Err(AppError::new(
            ErrorKind::NotFound,
            "That device is no longer connected. It may have been unplugged or renamed.",
        ));
    }
    let color_names: Vec<String> = state.library().map(|library| {
        library.color_names().iter().map(|&name| name.to_owned()).collect()
    }).unwrap_or_default();
    let library = library_defaults(defaults, &color_names);
    // The library's tags go on the blank stick, as rekordbox puts them
    // there the moment a drive is connected.
    let (my_tags, db_id, cloud_db_id) = state
        .read_db(|db| {
            let conn = db.connection();
            Ok((rbl_db::export_info::my_tags(conn)?, rbl_db::export_info::owner_db_id(conn)?, rbl_db::export_info::cloud_db_id(conn)?))
        })
        .map_err(crate::commands::write_error)?;
    let my_tags: Vec<rbl_export::SourceMyTag> = my_tags.iter().map(crate::commands::source_my_tag).collect();
    let sync = rbl_export::SyncSource { db_id, tree: Vec::new(), automatic: false, cloud_db_id };
    let preferred_root = rbl_devices::list()
        .into_iter()
        .find(|device| device.mount_point == mount)
        .and_then(|device| rbl_export::ExportRoot::for_file_system(&device.file_system));
    rbl_export::create_library_with_root(mount, Some(&library), &my_tags, Some(&sync), preferred_root)
        .map_err(|e| AppError::new(ErrorKind::Internal, e.to_string()))?;
    if let Some(defaults) = defaults {
        write_dev_defaults(mount, defaults)?;
    }
    Ok(to_dto(&rbl_devices::settings::read(mount)))
}

/// Reads a stick's settings. Never fails on a stick that holds nothing:
/// every part is optional and the tabs say what is missing.
#[tauri::command]
pub async fn device_settings(path: String) -> AppResult<DeviceSettingsDto> {
    crate::commands::blocking("device_settings", move || {
        Ok(to_dto(&rbl_devices::settings::read(Path::new(&path))))
    })
    .await
}

/// Diagnostic read only. Never settles pending publication or initializes defaults.
#[tauri::command]
pub async fn inspect_device_catalogs(
    path: String, review_migration: Option<bool>, volume_id: Option<String>,
) -> AppResult<rbl_export::catalogs::CatalogInspection> {
    crate::commands::blocking("inspect_device_catalogs", move || {
        let path = Path::new(&path);
        if review_migration != Some(true) {
            return Ok(rbl_export::catalogs::inspect(path));
        }
        let mut report = rbl_export::catalogs::inspect_with_migration_review(path);
        if let Some(id) = volume_id.as_deref() {
            let volume = catalog_backups::mounted_volume(path, id)?;
            if report.state == rbl_export::catalogs::CatalogState::BeforeSyncCore
                && report.differences.contains(&rbl_export::catalogs::CatalogDifference::PlayerPlaylists)
            {
                if let Ok(preview) = rbl_export::device_library::review_playlist_migration(path, &volume) {
                    report.migration_conflicts = preview.conflicts;
                    report.migration_revision = Some(preview.revision);
                }
            }
        }
        Ok(report)
    })
    .await
}

/// Writes a stick's settings back, and returns what the stick now holds.
#[tauri::command]
pub async fn save_device_settings(
    path: String,
    settings: DeviceSettingsDto,
    observed: DeviceSettingsDto,
) -> AppResult<DeviceSettingsDto> {
    crate::commands::blocking("save_device_settings", move || {
        let mount = Path::new(&path);
        if !mount.is_dir() {
            return Err(AppError::new(ErrorKind::NotFound, "That device is no longer connected."));
        }
        let saved = rbl_devices::settings::edit(mount, |current| apply_panel_edit(current, &observed, settings))?;
        Ok(to_dto(&saved))
    })
    .await
}

impl From<rbl_devices::settings::SettingsError> for AppError {
    fn from(error: rbl_devices::settings::SettingsError) -> Self {
        match error {
            rbl_devices::settings::SettingsError::Root(error) => crate::device_library::device_error(&error),
            rbl_devices::settings::SettingsError::Changed => Self::new(ErrorKind::Conflict, error.to_string()),
            error => Self::new(ErrorKind::Internal, error.to_string()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_panel_edit_preserves_unrelated_settings_changed_since_the_panel_read() {
        let stick = tempfile::tempdir().unwrap();
        assert!(rbl_export::create_library(stick.path(), None, &[], None).unwrap());
        let path = stick.path().to_string_lossy().into_owned();
        let observed = tauri::async_runtime::block_on(device_settings(path.clone())).unwrap();
        let database = stick.path().join("PIONEER/rekordbox/exportLibrary.db");
        let writer = rbl_onelibrary::playlists::open_read_write(&database).unwrap();
        writer.execute("UPDATE property SET deviceName='External name '", []).unwrap();
        drop(writer);

        let mut display_edit = observed.clone();
        display_edit.waveform_color = "rgb".to_owned();
        let updated = tauri::async_runtime::block_on(save_device_settings(path.clone(), display_edit, observed.clone())).unwrap();
        assert_eq!(updated.device_name, "External name ");
        assert_eq!(updated.waveform_color, "rgb");

        let mut name_edit = observed.clone();
        name_edit.device_name = "Panel name".to_owned();
        let error = tauri::async_runtime::block_on(save_device_settings(path, name_edit, observed)).unwrap_err();
        assert!(matches!(error.kind, ErrorKind::Conflict));
    }

    #[test]
    fn a_stick_with_nothing_shows_defaults_and_writes_no_library() {
        let empty = DeviceSettings {
            dev: None,
            library: None,
            legacy_menus: None,
            device_library_background: None,
            has_device_library: false,
            has_one_library: false,
        };
        let dto = to_dto(&empty);
        assert!(!dto.has_dev_setting);
        assert!(!dto.has_library_settings);
        assert_eq!(dto.waveform_color, "blue");
        assert_eq!(dto.waveform_position, "center");
        // The reference rows, so the tabs have something to draw, disabled.
        assert_eq!(dto.categories.len(), 22);

        let mut changed = dto.clone();
        changed.waveform_color = "rgb".to_owned();
        changed.device_name = "FRIDAY".to_owned();
        let next = apply(&empty, &changed).unwrap();
        assert_eq!(next.dev.unwrap().color, WaveformColor::Rgb);
        assert!(next.library.is_none(), "no exportLibrary.db to write a name into");
    }

    #[test]
    fn the_library_settings_round_trip_through_the_wire_shape() {
        let stick = DeviceSettings {
            dev: Some(DevSetting::default()),
            library: Some(StickSettings::default()),
            legacy_menus: None,
            device_library_background: Some(0),
            has_device_library: true,
            has_one_library: true,
        };
        let mut dto = to_dto(&stick);
        assert_eq!(dto.categories.len(), 22);
        assert_eq!(dto.sorts.len(), 17);
        assert_eq!(dto.colors.len(), 8);
        dto.colors[0].name = "Vocal".to_owned();
        dto.categories[0].visible = true;
        dto.categories[0].seq = 11;
        dto.sub_column = Some(2);
        dto.key_display = "alphanumeric".to_owned();
        assert_eq!(dto.device_library_background_color_type, Some(0));
        dto.background_color_type = 8;
        dto.device_library_background_color_type = Some(4);

        let next = apply(&stick, &dto).unwrap();
        assert_eq!(next.device_library_background, Some(4));
        let library = next.library.unwrap();
        assert_eq!(library.background_color_type, 8);
        assert_eq!(library.colors[0].name, "Vocal");
        assert!(library.categories[0].visible);
        assert_eq!(library.sub_column, Some(2));
        assert_eq!(next.dev.unwrap().key_display, KeyDisplay::Alphanumeric);
    }

    #[test]
    fn rekordbox_7_3_property_metadata_survives_settings_rebuild() {
        use rbl_onelibrary::settings::PropertyMetadata73;
        for meta in [
            Some(PropertyMetadata73 { app_name: Some("rekordbox".into()), app_version: Some("7.3.0".into()) }),
            Some(PropertyMetadata73 { app_name: None, app_version: None }),
            None,
        ] {
            let stick = DeviceSettings {
                dev: Some(DevSetting::default()),
                library: Some(StickSettings { property_7_3: meta.clone(), ..StickSettings::default() }),
                legacy_menus: None,
                device_library_background: Some(0),
                has_device_library: true,
                has_one_library: true,
            };
            let mut dto = to_dto(&stick);
            dto.device_name = "FRIDAY".to_owned();
            let next = apply(&stick, &dto).unwrap().library.unwrap();
            assert_eq!(next.device_name, "FRIDAY");
            assert_eq!(next.property_7_3, meta);
        }
        // A fresh default carries none: no invented application values.
        assert_eq!(StickSettings::default().property_7_3, None);
    }

    #[test]
    fn a_value_that_is_not_a_choice_is_refused() {
        let stick = DeviceSettings {
            dev: None,
            library: None,
            legacy_menus: None,
            device_library_background: None,
            has_device_library: false,
            has_one_library: false,
        };
        let mut dto = to_dto(&stick);
        dto.waveform_color = "plaid".to_owned();
        assert!(apply(&stick, &dto).is_err());
    }

    #[test]
    fn a_background_colour_outside_the_nine_is_refused_unless_the_stick_has_it() {
        let stick = DeviceSettings {
            dev: None,
            library: Some(StickSettings { background_color_type: 12, ..StickSettings::default() }),
            legacy_menus: None,
            device_library_background: Some(0),
            has_device_library: true,
            has_one_library: true,
        };
        let dto = to_dto(&stick);
        // The stick's own value goes back as it was.
        assert_eq!(apply(&stick, &dto).unwrap().library.unwrap().background_color_type, 12);

        let mut bad = dto.clone();
        bad.background_color_type = 9;
        assert!(apply(&stick, &bad).is_err());
        let mut bad = dto.clone();
        bad.device_library_background_color_type = Some(-1);
        assert!(apply(&stick, &bad).is_err());

        // A stick without the row is not given one.
        let no_row = DeviceSettings { device_library_background: None, ..stick };
        let mut dto = to_dto(&no_row);
        dto.device_library_background_color_type = Some(3);
        assert_eq!(apply(&no_row, &dto).unwrap().device_library_background, None);
    }

    fn defaults() -> StickDefaultsDto {
        StickDefaultsDto {
            waveform_color: "rgb".to_owned(),
            waveform_position: "left".to_owned(),
            overview_waveform: "full".to_owned(),
            key_display: "alphanumeric".to_owned(),
            categories: None,
            sorts: None,
            sub_column: Some(5),
        }
    }

    fn write_catalog(stick: &Path, name: &str) -> (std::path::PathBuf, Vec<u8>) {
        let catalog_dir = stick.join(name).join("rekordbox");
        std::fs::create_dir_all(&catalog_dir).unwrap();
        let mut builder = rbl_pdb::build::FileBuilder::new(4096);
        let property = rbl_pdb::rows::PdbProperty {
            created_date: "2026-11-30".to_owned(),
            background_color: 3,
            ..Default::default()
        };
        builder.add_table(19, &[rbl_pdb::rows::property_row(&property).unwrap()]);
        let catalog = catalog_dir.join("export.pdb");
        let bytes = builder.finish();
        std::fs::write(&catalog, &bytes).unwrap();
        (catalog, bytes)
    }

    #[test]
    fn ambiguous_roots_refuse_automatic_device_defaults() {
        let stick = tempfile::tempdir().unwrap();
        let catalogs = ["PIONEER", ".PIONEER"].map(|name| write_catalog(stick.path(), name));
        assert!(rbl_devices::inspect(stick.path()).is_some());
        assert!(rbl_devices::settings::read(stick.path()).dev.is_none());

        let displayed = initialize_device_defaults(stick.path(), &defaults()).unwrap();
        assert!(displayed.has_device_library);
        assert_eq!(displayed.device_library_background_color_type, Some(3));
        assert!(!displayed.has_dev_setting);

        let error = write_dev_defaults(stick.path(), &defaults()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Malformed);
        assert!(error.message.contains("Both PIONEER and .PIONEER"));
        for (catalog, bytes) in catalogs {
            assert_eq!(std::fs::read(catalog).unwrap(), bytes);
        }
        for name in ["PIONEER", ".PIONEER"] {
            assert!(!stick.path().join(name).join("DEVSETTING.DAT").exists());
        }
        assert!(!stick.path().join(".rbxport-publication").exists());
        assert!(!stick.path().join(".rbxport-write.lock").exists());
    }

    #[test]
    fn ambiguous_roots_refuse_manual_device_settings_edits() {
        let stick = tempfile::tempdir().unwrap();
        let catalogs = ["PIONEER", ".PIONEER"].map(|name| write_catalog(stick.path(), name));
        let setting = stick.path().join("PIONEER/DEVSETTING.DAT");
        let original = DevSetting::default().encode();
        std::fs::write(&setting, &original).unwrap();
        let shown = rbl_devices::settings::read(stick.path());
        assert_eq!(shown.device_library_background, Some(3));
        assert_eq!(shown.dev.as_ref().unwrap().color, WaveformColor::Blue);
        let mut next = to_dto(&shown);
        next.waveform_color = "rgb".to_owned();

        let result = rbl_devices::settings::edit(stick.path(), |current| apply(current, &next));
        let error = result.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Malformed);
        assert!(error.message.contains("Both PIONEER and .PIONEER"));
        assert_eq!(std::fs::read(setting).unwrap(), original);
        for (catalog, bytes) in catalogs {
            assert_eq!(std::fs::read(catalog).unwrap(), bytes);
        }
        assert!(!stick.path().join(".PIONEER/DEVSETTING.DAT").exists());
        assert!(!stick.path().join(".rbxport-publication").exists());
        assert!(!stick.path().join(".rbxport-write.lock").exists());
    }

    #[test]
    fn defaults_are_written_to_the_only_catalog_root() {
        for (name, other) in [("PIONEER", ".PIONEER"), (".PIONEER", "PIONEER")] {
            let stick = tempfile::tempdir().unwrap();
            let (catalog, bytes) = write_catalog(stick.path(), name);
            let displayed = initialize_device_defaults(stick.path(), &defaults()).unwrap();

            assert!(displayed.has_dev_setting);
            assert_eq!(displayed.waveform_color, "rgb");
            assert!(stick.path().join(name).join("DEVSETTING.DAT").is_file());
            assert!(!stick.path().join(other).exists());
            assert_eq!(std::fs::read(catalog).unwrap(), bytes);
        }
    }

    #[test]
    fn a_fresh_stick_is_given_a_devsetting_and_a_stick_with_one_keeps_it() {
        let stick = crate::test_stick::stick();
        // perf-ok: a test's fixture, not a command.
        std::fs::create_dir_all(stick.path().join("PIONEER")).unwrap();

        write_dev_defaults(stick.path(), &defaults()).unwrap();
        let read = rbl_devices::settings::read(stick.path());
        let dev = read.dev.expect("the file was written");
        assert_eq!(dev.color, WaveformColor::Rgb);
        assert_eq!(dev.position, WaveformPosition::Left);
        assert_eq!(dev.overview, OverviewWaveform::Full);
        assert_eq!(dev.key_display, KeyDisplay::Alphanumeric);

        // A second export with other choices leaves the stick's own file alone.
        let mut other = defaults();
        other.waveform_color = "blue".to_owned();
        write_dev_defaults(stick.path(), &other).unwrap();
        assert_eq!(rbl_devices::settings::read(stick.path()).dev.unwrap().color, WaveformColor::Rgb);
    }

    #[test]
    fn the_library_defaults_start_from_the_reference_rows() {
        let library = library_defaults(Some(&defaults()), &[]);
        assert_eq!(library.categories.len(), StickSettings::default().categories.len());
        assert_eq!(library.sub_column, Some(5));
        assert_eq!(library.colors, StickSettings::default().colors);

        let mut with_rows = defaults();
        with_rows.categories = Some(vec![MenuSlotDto {
            id: 1, menu_item: 1, name: "GENRE".to_owned(), seq: 1, visible: true,
        }]);
        assert_eq!(library_defaults(Some(&with_rows), &[]).categories.len(), 1);

        // The library's colour names, whatever else the defaults say.
        let mut names = rbl_db::COLOR_NAMES.map(str::to_owned).to_vec();
        names[0] = "Opener".to_owned();
        for library in [library_defaults(None, &names), library_defaults(Some(&defaults()), &names)] {
            let colors: Vec<&str> = library.colors.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(colors, ["Opener", "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple"]);
        }

        let mut bad = defaults();
        bad.key_display = "roman".to_owned();
        assert!(dev_defaults(&bad).is_err());
    }

    #[test]
    fn legacy_only_menus_are_read_and_saved_by_the_normal_command() {
        let root = tempfile::tempdir().unwrap();
        let defaults = StickSettings { sub_column: Some(21), ..StickSettings::default() };
        rbl_export::create_library(root.path(), Some(&defaults), &[], None).unwrap();
        let sql = root.path().join("PIONEER/rekordbox/exportLibrary.db");
        std::fs::remove_file(&sql).unwrap();
        let path = root.path().to_string_lossy().into_owned();
        let mut dto = tauri::async_runtime::block_on(device_settings(path.clone())).unwrap();
        assert!(!dto.has_one_library && !dto.has_library_settings);
        assert_eq!(dto.sub_column, Some(21));
        assert!(dto.has_menu_settings);
        let pdb = root.path().join("PIONEER/rekordbox/export.pdb");
        let before = std::fs::read(&pdb).unwrap();
        let property = rbl_pdb::Pdb::parse(&before).unwrap().property();
        let observed = dto.clone();
        dto.sub_column = Some(5);
        let category_seq = i64::try_from(dto.categories.iter().filter(|slot| slot.visible).count()).unwrap() + 1;
        let category = dto.categories.iter_mut().find(|slot| !slot.visible).unwrap();
        category.visible = true; category.seq = category_seq;
        let sort_seq = i64::try_from(dto.sorts.iter().filter(|slot| slot.visible).count()).unwrap() + 1;
        let sort = dto.sorts.iter_mut().find(|slot| !slot.visible).unwrap();
        sort.visible = true; sort.seq = sort_seq;
        let ordered = |slots: &[MenuSlotDto]| { let mut values: Vec<_> = slots.iter().map(|s| (s.id, s.menu_item, s.seq, s.visible)).collect(); values.sort_unstable(); values };
        let expected_categories = ordered(&dto.categories);
        let expected_sorts = ordered(&dto.sorts);
        let saved = tauri::async_runtime::block_on(save_device_settings(path.clone(), dto, observed)).unwrap();
        assert_eq!(saved.sub_column, Some(5));
        assert_eq!(ordered(&saved.categories), expected_categories);
        assert_eq!(ordered(&saved.sorts), expected_sorts);
        let after = std::fs::read(&pdb).unwrap();
        assert_eq!(rbl_pdb::Pdb::parse(&after).unwrap().property(), property);
        for (before, after) in before.chunks_exact(4096).zip(after.chunks_exact(4096)).skip(1) {
            let kind = u32::from_le_bytes(before[8..12].try_into().unwrap());
            if kind != 17 && kind != 18 { assert_eq!(after, before, "unowned page type {kind}"); }
        }
        assert!(!saved.has_one_library && !saved.has_library_settings && !sql.exists());
        assert_eq!(tauri::async_runtime::block_on(device_settings(path)).unwrap().sub_column, Some(5));
    }

    #[test]
    fn unreplaceable_requested_legacy_tables_refuse_all_settings_changes() {
        for fragmented in [17, 18] {
            let root = tempfile::tempdir().unwrap();
            rbl_export::create_library(root.path(), None, &[], None).unwrap();
            let path = root.path().to_string_lossy().into_owned();
            let observed = tauri::async_runtime::block_on(device_settings(path.clone())).unwrap();
            let mut value = serde_json::to_value(&observed).unwrap();
            value["hasMenuSettings"] = true.into();
            value["subColumn"] = 5.into();
            value["waveformColor"] = "3band".into();
            let requested: DeviceSettingsDto = serde_json::from_value(value).unwrap();
            let (categories, sorts) = rbl_export::menu_rows(&StickSettings::default());
            let mut file = rbl_pdb::build::FileBuilder::new(4096);
            for (kind, mut rows) in [(17, categories), (18, sorts)] {
                if kind == fragmented { for row in &mut rows { row.resize(4008, 0); } }
                file.add_table(kind, &rows);
            }
            let pdb = root.path().join("PIONEER/rekordbox/export.pdb");
            std::fs::write(&pdb, file.finish()).unwrap();
            std::fs::remove_file(root.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
            let before = std::fs::read(&pdb).unwrap();
            let dev = root.path().join("PIONEER/DEVSETTING.DAT");
            let dev_before = std::fs::read(&dev).ok();
            assert!(tauri::async_runtime::block_on(save_device_settings(path, requested, observed)).is_err(), "table {fragmented}");
            assert_eq!(std::fs::read(&pdb).unwrap(), before);
            assert_eq!(std::fs::read(&dev).ok(), dev_before);
            assert!(!root.path().join("PIONEER/rekordbox/exportLibrary.db").exists());
        }
    }

    #[test]
    fn legacy_menu_capability_never_borrows_from_an_unreadable_present_sql_library() {
        let root = tempfile::tempdir().unwrap();
        rbl_export::create_library(root.path(), None, &[], None).unwrap();
        let sql = root.path().join("PIONEER/rekordbox/exportLibrary.db");
        std::fs::write(&sql, b"not a supported library").unwrap();
        let dto = to_dto(&rbl_devices::settings::read(root.path()));
        assert!(!dto.has_menu_settings && !dto.has_library_settings);
        std::fs::remove_file(&sql).unwrap();
        std::fs::create_dir(&sql).unwrap();
        assert!(!to_dto(&rbl_devices::settings::read(root.path())).has_menu_settings);
    }

    #[test]
    fn malformed_requested_legacy_menus_refuse_before_any_publication() {
        for invalid in 0..4 {
            let root = tempfile::tempdir().unwrap();
            rbl_export::create_library(root.path(), None, &[], None).unwrap();
            std::fs::remove_file(root.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
            let path = root.path().to_string_lossy().into_owned();
            let mut dto = tauri::async_runtime::block_on(device_settings(path.clone())).unwrap();
            let observed = dto.clone();
            match invalid {
                0 => dto.categories.push(dto.categories[0].clone()),
                1 => dto.sorts[0].menu_item = 999,
                2 => dto.sub_column = Some(999),
                _ => dto.sorts[0].seq = 999,
            }
            dto.waveform_color = "3band".into();
            let pdb = root.path().join("PIONEER/rekordbox/export.pdb");
            let before = std::fs::read(&pdb).unwrap();
            let dev = root.path().join("PIONEER/DEVSETTING.DAT");
            let dev_before = std::fs::read(&dev).ok();
            assert!(tauri::async_runtime::block_on(save_device_settings(path, dto, observed)).is_err());
            assert_eq!(std::fs::read(&pdb).unwrap(), before);
            assert_eq!(std::fs::read(&dev).ok(), dev_before);
        }
    }

    /// What a stick holds, as every file's path and bytes, to prove a refused
    /// command wrote nothing.
    fn stick_contents(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    out.insert(path.clone(), Vec::new());
                    walk(&path, out);
                } else {
                    out.insert(path.clone(), std::fs::read(&path).unwrap());
                }
            }
        }
        let mut out = std::collections::BTreeMap::new();
        walk(root, &mut out);
        out
    }

    /// An app with the fixture library loaded after `prepare` edits its
    /// `djmdProperty.DBID`.
    fn app_with_library_id(dir: &Path, stored: Option<&str>) -> tauri::App<tauri::test::MockRuntime> {
        use tauri::Manager;
        let location = rbl_db::fixture::build(dir, rbl_db::fixture::Shape::default()).unwrap();
        if let Some(sql) = stored {
            let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadWrite).unwrap();
            db.connection().execute_batch(sql).unwrap();
        }
        let db = rbl_db::Library::open(location.clone(), rbl_db::OpenMode::ReadOnly).unwrap();
        let (library, _) = rbl_index::load(&db).unwrap();
        let state = std::sync::Arc::new(crate::state::AppState::with_backups(dir.join("backups")));
        state.set_library(library, false, db.schema().db_version, 0, location);
        let app = tauri::test::mock_app();
        app.manage(state);
        app
    }

    fn ensure(app: &tauri::App<tauri::test::MockRuntime>, stick: &Path) -> AppResult<DeviceSettingsDto> {
        use tauri::Manager;
        tauri::async_runtime::block_on(ensure_device_library(app.state(), stick.to_string_lossy().into_owned(), None))
    }

    /// #774: the command writes a stick as the loaded library's. A library
    /// that is not loaded, has no id (no row, or NULL) or has an unreadable
    /// id owns nothing: every one of them is refused, blank or populated
    /// stick, and the stick is untouched, not written as owner 0.
    #[test]
    fn a_library_without_a_readable_id_cannot_create_or_convert_a_stick() {
        use tauri::Manager;
        let populated = |legacy_only: bool| {
            let stick = tempfile::tempdir().unwrap();
            rbl_export::create_library(stick.path(), None, &[], None).unwrap();
            if legacy_only {
                std::fs::remove_file(stick.path().join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
            }
            stick
        };
        let sticks = |dir: &Path| {
            let blank = dir.join("blank");
            std::fs::create_dir(&blank).unwrap();
            [blank, populated(false).keep(), populated(true).keep()]
        };

        // No library loaded at all.
        let unloaded = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        app.manage(std::sync::Arc::new(crate::state::AppState::with_backups(unloaded.path().join("backups"))));
        for stick in sticks(unloaded.path()) {
            let before = stick_contents(&stick);
            assert!(ensure(&app, &stick).is_err(), "unloaded {}", stick.display());
            assert_eq!(stick_contents(&stick), before, "unloaded {}", stick.display());
        }

        for (label, edit) in [
            ("no row", "DELETE FROM djmdProperty"),
            ("NULL", "UPDATE djmdProperty SET DBID = NULL"),
            ("zero", "UPDATE djmdProperty SET DBID = 0"),
            ("text", "UPDATE djmdProperty SET DBID = 'abc'"),
            ("2^53 real", "UPDATE djmdProperty SET DBID = 9007199254740992.0"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let app = app_with_library_id(dir.path(), Some(edit));
            for stick in sticks(dir.path()) {
                let before = stick_contents(&stick);
                assert!(ensure(&app, &stick).is_err(), "{label}: {}", stick.display());
                assert_eq!(stick_contents(&stick), before, "{label}: {}", stick.display());
            }
        }

        // A library with an id still gives a blank stick its database.
        let dir = tempfile::tempdir().unwrap();
        let app = app_with_library_id(dir.path(), None);
        let blank = dir.path().join("blank");
        std::fs::create_dir(&blank).unwrap();
        assert!(ensure(&app, &blank).unwrap().has_device_library);
        assert!(blank.join("PIONEER/rekordbox/exportLibrary.db").is_file());
    }

}
