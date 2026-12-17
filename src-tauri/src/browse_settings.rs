//! Read-only access to rekordbox's browser layout and view colours for
//! startup import.

#[tauri::command]
pub fn rekordbox_browse_settings() -> Option<String> {
    let file = rbl_core::paths::rekordbox_settings_dir()?.join("browseSetting.xml");
    // A normal file is small. Cap a corrupt or unexpected file before passing
    // it to the webview's XML parser.
    if std::fs::metadata(&file).ok()?.len() > 4 * 1024 * 1024 {
        return None;
    }
    std::fs::read_to_string(file).ok()
}

/// rekordbox's Preferences › View › Color, as `rekordbox3.settings` stores
/// it, for the window to follow.
///
/// [OBS rekordbox 7.3.0, M2 test login, 17 Dec 2026] Each choice was written
/// at once: HOT CUE color CDJ set `HotCueColorType` to 1 (COLORFUL is 4);
/// Waveform color BLUE, RGB and 3Band set `ColorTypeV600` to 0, 1 and 3. A
/// settings file without `ColorTypeV600` showed 3Band. COLD1 and COLD2 are 2
/// and 3 [OBS static, rekordbox 7.2.19: `ListViewer` picks the COLD1 and
/// COLD2 tables for 2 and 3].
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RekordboxViewColours {
    pub hot_cue_color_type: Option<i64>,
    pub waveform_color_type: Option<i64>,
}

fn view_colours(settings: &str) -> RekordboxViewColours {
    let number = |name| rbl_core::paths::setting_value(settings, name).and_then(|value| value.trim().parse().ok());
    RekordboxViewColours {
        hot_cue_color_type: number("HotCueColorType"),
        waveform_color_type: number("ColorTypeV600"),
    }
}

fn read_settings() -> Option<String> {
    let file = rbl_core::paths::rekordbox_settings_file()?;
    // A normal file is tens of kilobytes.
    if std::fs::metadata(&file).ok()?.len() > 4 * 1024 * 1024 {
        return None;
    }
    std::fs::read_to_string(file).ok()
}

#[tauri::command]
pub fn rekordbox_view_colours() -> RekordboxViewColours {
    read_settings().map(|settings| view_colours(&settings)).unwrap_or_default()
}

/// Records the window's HOT CUE color (`cdj`, `cold1`, `cold2` or
/// `colorful`) for the exports that follow. Anything else is ignored.
#[tauri::command]
#[allow(clippy::needless_pass_by_value, reason = "Tauri injects the State extractor and the argument by value")]
pub fn set_hot_cue_colour(state: tauri::State<'_, std::sync::Arc<crate::state::AppState>>, colour: String) {
    use rbl_anlz::cues::HotCueColourType;
    let value = match colour.as_str() {
        "cdj" => HotCueColourType::Cdj,
        "cold1" => HotCueColourType::Cold1,
        "cold2" => HotCueColourType::Cold2,
        "colorful" => HotCueColourType::Colorful,
        _ => return,
    };
    state.set_hot_cue_colour(value);
}

/// rekordbox's HOT CUE color, when it is installed and has one.
pub fn rekordbox_hot_cue_colour() -> Option<rbl_anlz::cues::HotCueColourType> {
    rekordbox_view_colours().hot_cue_color_type.and_then(rbl_anlz::cues::HotCueColourType::from_setting)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_view_colours_rekordbox_wrote() {
        // The lines rekordbox 7.3.0 wrote with CDJ and RGB chosen.
        let settings = r#"<PROPERTIES>
  <VALUE name="ColorType" val="3"/>
  <VALUE name="HotCueColorType" val="1"/>
  <VALUE name="ColorTypeV600" val="1"/>
</PROPERTIES>"#;
        assert_eq!(view_colours(settings), RekordboxViewColours { hot_cue_color_type: Some(1), waveform_color_type: Some(1) });
        assert_eq!(view_colours("<PROPERTIES/>"), RekordboxViewColours::default());
    }
}
