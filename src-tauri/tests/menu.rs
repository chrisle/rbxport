//! The native menu, built against a mock app.
//!
//! The packaged window cannot be screenshotted on this machine, so "the menu
//! is there" would otherwise be an assumption. A mock app builds the real
//! menu with no window at all, which settles the part that actually breaks:
//! whether it constructs, and whether the ids the frontend switches on are
//! the ids the items carry.
#![allow(
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]
// No harness means no test runner to report to; printing is the report.
#![allow(clippy::print_stdout)]

fn main() {
    // Not `#[test]`: on macOS a menu item can only be built on the main
    // thread, and the default harness runs every test on a spawned one.
    #[cfg(target_os = "macos")]
    {
        the_menu_builds_and_carries_the_ids_the_frontend_switches_on();
        the_menu_offers_the_clipboard_items_a_text_field_needs();
        the_menu_rebuilds_with_translated_labels();
        preset_switches_keep_menu_actions_and_dynamic_history();
        println!("4 menu checks passed");
    }
    #[cfg(not(target_os = "macos"))]
    println!("skipped: the menu bar is macOS-shaped and untested elsewhere");
}

/// Every id the menu emits, in the order the menus are laid out.
#[cfg(target_os = "macos")]
fn ids(app: &tauri::AppHandle<tauri::test::MockRuntime>) -> Vec<String> {
    let menu = rbxport_lib::menu::build(app).expect("the menu builds");
    let mut out = Vec::new();
    for item in menu.items().expect("top level") {
        let Some(submenu) = item.as_submenu() else {
            continue;
        };
        for child in submenu.items().expect("submenu items") {
            out.push(child.id().0.clone());
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn the_menu_builds_and_carries_the_ids_the_frontend_switches_on() {
    let app = tauri::test::mock_app();
    let found = ids(&app.handle().clone());

    // These three are the contract with src/lib/menu.ts. A rename on either
    // side turns a menu item into one that silently does nothing.
    for id in [
        "settings",
        "import",
        "import-folder",
        "missing",
        "info",
        "sub",
        "fullscreen",
    ] {
        assert!(
            found.iter().any(|f| f == id),
            "no item with id {id}; got {found:?}"
        );
    }
}

#[cfg(target_os = "macos")]
fn the_menu_offers_the_clipboard_items_a_text_field_needs() {
    // Without a predefined Edit menu the standard shortcuts never reach the
    // webview on macOS, and renaming a playlist stops accepting paste.
    let app = tauri::test::mock_app();
    let menu = rbxport_lib::menu::build(&app.handle().clone()).expect("the menu builds");
    let titles: Vec<String> = menu
        .items()
        .expect("top level")
        .iter()
        .filter_map(|item| item.as_submenu().and_then(|s| s.text().ok()))
        .collect();
    assert!(
        titles.iter().any(|t| t == "Edit"),
        "no Edit menu; got {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t == "File"),
        "no File menu; got {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t == "View"),
        "no View menu; got {titles:?}"
    );
}

#[cfg(target_os = "macos")]
fn the_menu_rebuilds_with_translated_labels() {
    use std::collections::HashMap;

    let app = tauri::test::mock_app();
    app.set_menu(rbxport_lib::menu::build(&app.handle().clone()).expect("English menu builds"))
        .expect("English menu installs");
    let labels = HashMap::from([
        ("File".to_owned(), "Datei".to_owned()),
        ("Edit".to_owned(), "Bearbeiten".to_owned()),
        ("View".to_owned(), "Ansicht".to_owned()),
        ("Help".to_owned(), "Hilfe".to_owned()),
    ]);
    rbxport_lib::menu::set_menu_labels(app.handle().clone(), labels, Vec::new())
        .expect("translated menu installs");

    let menu = app.menu().expect("installed menu");
    let titles: Vec<String> = menu
        .items()
        .expect("top level")
        .iter()
        .filter_map(|item| item.as_submenu().and_then(|submenu| submenu.text().ok()))
        .collect();
    for translated in ["Datei", "Bearbeiten", "Ansicht", "Hilfe"] {
        assert!(
            titles.iter().any(|title| title == translated),
            "no {translated} menu; got {titles:?}"
        );
    }
}

#[cfg(target_os = "macos")]
fn preset_switches_keep_menu_actions_and_dynamic_history() {
    use std::collections::HashMap;
    fn item(app: &tauri::AppHandle<tauri::test::MockRuntime>, wanted: &str) -> tauri::menu::MenuItem<tauri::test::MockRuntime> {
        fn find(items: Vec<tauri::menu::MenuItemKind<tauri::test::MockRuntime>>, wanted: &str) -> Option<tauri::menu::MenuItem<tauri::test::MockRuntime>> {
            for kind in items {
                if let Some(item) = kind.as_menuitem() {
                    if item.id().0 == wanted { return Some(item.clone()); }
                }
                if let Some(sub) = kind.as_submenu() {
                    if let Some(found) = find(sub.items().unwrap(), wanted) { return Some(found); }
                }
            }
            None
        }
        find(app.menu().unwrap().items().unwrap(), wanted).expect("menu action remains present")
    }
    fn native_key(wanted: &str) -> String {
        fn find(menu: &objc2_app_kit::NSMenu, wanted: &str) -> Option<String> {
            for item in menu.itemArray().iter() {
                if item.title().to_string() == wanted { return Some(item.keyEquivalent().to_string()); }
                if let Some(sub) = item.submenu() {
                    if let Some(found) = find(&sub, wanted) { return Some(found); }
                }
            }
            None
        }
        let application = objc2_app_kit::NSApplication::sharedApplication(objc2::MainThreadMarker::new().unwrap());
        find(&application.mainMenu().expect("actual AppKit menu installed"), wanted).expect("actual native item present")
    }
    fn native_keys(performance1: bool, import_title: &str) {
        for (title, key) in [(import_title, "o"), ("1 Player", "7"), ("2 Players", "8"), ("Simple Player", "9"), ("Full Browser", "0")] {
            assert_eq!(native_key(title), if performance1 { "" } else { key }, "native key equivalent for {title}");
        }
        assert_eq!(native_key("Information Window"), "i", "unaffected key stays installed");
    }
    let app = tauri::test::mock_app();
    let handle = app.handle().clone();
    rbxport_lib::menu::set_menu_labels(handle.clone(), HashMap::new(), Vec::new()).unwrap();
    native_keys(false, "Import");
    rbxport_lib::menu::set_history_menu(handle.clone(), Some("Rename Playlist".into()), None).unwrap();
    rbxport_lib::menu::set_menu_enabled(handle.clone(), HashMap::from([("reload-tag".into(), false)])).unwrap();
    let released = ["import", "layout-one", "layout-two", "layout-simple", "layout-browser"]
        .map(str::to_owned).to_vec();
    for performance1 in [true, false, true] {
        rbxport_lib::menu::set_menu_labels(handle.clone(), HashMap::new(), if performance1 { released.clone() } else { Vec::new() }).unwrap();
        native_keys(performance1, "Import");
        assert_eq!(item(&handle, "undo").text().unwrap(), "Undo Rename Playlist");
        assert!(!item(&handle, "reload-tag").is_enabled().unwrap());
        assert!(item(&handle, "import").is_enabled().unwrap());
        for id in ["import", "layout-one", "layout-two", "layout-simple", "layout-browser"] {
            assert_eq!(item(&handle, id).id().0, id);
        }
    }
    let translated = HashMap::from([("Import".into(), "Importieren".into())]);
    rbxport_lib::menu::set_menu_labels(handle.clone(), translated.clone(), released).unwrap();
    native_keys(true, "Importieren");
    assert_eq!(item(&handle, "undo").text().unwrap(), "Undo Rename Playlist");
    assert_eq!(item(&handle, "import").text().unwrap(), "Importieren");
    rbxport_lib::menu::set_menu_labels(handle.clone(), translated, Vec::new()).unwrap();
    native_keys(false, "Importieren");
    assert_eq!(item(&handle, "undo").text().unwrap(), "Undo Rename Playlist");
    assert_eq!(item(&handle, "import").text().unwrap(), "Importieren");
    assert!(!item(&handle, "reload-tag").is_enabled().unwrap());
    assert!(item(&handle, "import").is_enabled().unwrap());
}
