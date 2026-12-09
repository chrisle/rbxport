//! #466: browse settings edited on a device, in the Devices panel, survive a
//! later sync made with different defaults, in both catalogs.
#![allow(clippy::pedantic, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rbl_onelibrary::settings::StickSettings;

const ARTIST: i64 = 2;
const PLAYLIST: i64 = 17;
const KEY: i64 = 11;
const COMMENTS: i64 = 21;

fn track(dir: &std::path::Path) -> rbl_export::SourceTrack {
    let path = dir.join("one.mp3");
    std::fs::write(&path, vec![1u8; 1024]).unwrap();
    rbl_export::SourceTrack { id: 1, source_path: path, title: "One".into(), ..Default::default() }
}

fn shown(categories: &[rbl_onelibrary::settings::MenuSlot]) -> Vec<i64> {
    let mut visible: Vec<_> = categories.iter().filter(|slot| slot.visible).collect();
    visible.sort_by_key(|slot| slot.seq);
    visible.iter().map(|slot| slot.menu_item).collect()
}

/// Both catalogs of the stick, as a player reads them: visible categories in order, and the column.
type BrowseSettings = (Vec<i64>, Option<i64>);

fn both(stick: &std::path::Path) -> (BrowseSettings, BrowseSettings) {
    let library = StickSettings::read(&stick.join("PIONEER/rekordbox/exportLibrary.db")).unwrap();
    let bytes = std::fs::read(stick.join("PIONEER/rekordbox/export.pdb")).unwrap();
    let menus = rbl_export::read_device_menus(&bytes).unwrap().expect("export.pdb menus");
    ((shown(&library.categories), library.sub_column), (shown(&menus.categories), menus.sub_column))
}

#[test]
fn a_device_settings_edit_is_kept_by_a_sync_made_with_other_defaults() {
    let source = tempfile::tempdir().unwrap();
    let stick = tempfile::tempdir().unwrap();
    let tracks = [track(source.path())];
    rbl_export::export_with(stick.path(), &tracks, &[], None).unwrap();
    let before = both(stick.path());
    assert_eq!(before.0, before.1);
    assert_eq!(before.0.1, None, "a fresh stick has no column chosen");

    // The Devices panel: Playlist first, Key second, ARTIST as the column.
    let edited = rbl_devices::settings::edit(stick.path(), |current| -> Result<_, rbl_devices::settings::SettingsError> {
        let mut next = current.clone();
        let library = next.library.as_mut().expect("exportLibrary.db");
        let mut rank = 0;
        for wanted in [PLAYLIST, KEY] {
            rank += 1;
            library.categories.iter_mut().find(|slot| slot.menu_item == wanted).unwrap().seq = rank;
        }
        for slot in library.categories.iter_mut().filter(|slot| slot.visible && ![PLAYLIST, KEY].contains(&slot.menu_item)) {
            rank += 1;
            slot.seq = rank;
        }
        library.sub_column = Some(ARTIST);
        Ok(next)
    });
    edited.expect("the edit is accepted");
    let after_edit = both(stick.path());
    assert_eq!(after_edit.0, after_edit.1, "the edit reaches both catalogs");
    assert_eq!(&after_edit.0.0[..2], &[PLAYLIST, KEY]);
    assert_eq!(after_edit.0.1, Some(ARTIST));
    assert_ne!(after_edit.0.1, Some(COMMENTS));

    // The app's defaults then differ (reference rows, no column, then a stored column).
    let other = StickSettings { sub_column: Some(COMMENTS), ..StickSettings::default() };
    for defaults in [Some(&StickSettings::default()), Some(&other), None] {
        rbl_export::export_with(stick.path(), &tracks, &[], defaults).unwrap();
        assert_eq!(both(stick.path()), after_edit, "a later sync leaves the edited order and column");
    }
}
