# Auto Relocate Search Folders

[Find missing tracks](../user/missing-files.md) · [Parity and evidence](auto-relocate-parity.md)

Open **Preferences → Advanced → Database → Auto Relocate Search Folders**
to include a second drive or a folder outside the standard locations.
This addresses #1348 and the settings gap described in #487. The original
report in #433 did not establish why each individual file was missed.

## Controls

[OBS] The 7.2.19 macOS `DetailAutoRelocate` constructor and settings handlers,
the 7.2.14 Windows display and the [rekordbox 7.3.0 manual, p. 23](https://cdn.rekordbox.com/files/20261125175011/rekordbox7.3.0_manual_EN.pdf#page=23)
inform these controls.

| Control | Default | RBXport preference |
| --- | --- | --- |
| Music | On | `advanced.relocateMusic` |
| Movies on macOS, Video on Windows | On | `advanced.relocateVideo` |
| Desktop | On | `advanced.relocateDesktop` |
| Specified user folders | Off | `advanced.relocateUserFolders` |
| Ordered folders | Empty | `advanced.relocateFolders` |

The last toggle enables the folder list, **Add** and **Del**. Add opens
a folder picker, puts a new entry first and selects it. An exact duplicate
selects the existing entry without changing its priority. Del removes the
currently displayed entry and selects the first remaining folder. Turning
off the toggle or resetting preferences retains the list. Folder changes
propagate across windows.

RBXport stores the paths as a JSON array. A semicolon in a path stays
part of that path. [OBS] The audited rekordbox settings use a single
semicolon-separated string. RBXport keeps its own preferences and does
not write to rekordbox settings.

## Search behavior

The manager, Track menu and browser use the same enabled folders. The
file-ID lookup runs even when every checkbox is off. After the folder of
the previous successful match, custom locations take priority over the
enabled standard folders. Search is recursive and stops at the first exact
stored filename. An unreadable location produces an incomplete-search
message. A different version with the same name can match, so choose
**Relocate** to select a specific file when names are ambiguous.

See `src/views/settings/AdvancedPane.tsx`, `src/store/usePreferences.ts`
and `src/app/App.tsx` for the controls and preference propagation.
`src-tauri/src/relocate.rs` and `src-tauri/src/relocate/search.rs` implement
root order and traversal. `e2e/relocation-search.spec.ts` covers persistence
across windows. The database fixture in `src-tauri/src/relocate/repair_tests.rs`
checks a multi-root move and the unresolved row after reload.
