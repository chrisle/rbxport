# Auto Relocate parity with the rekordbox audit (#454)

Audit: alphatheta-docs `platform/rekordbox-auto-relocate.md` @ `bd41ac35`
(static analysis of rekordbox 7.2.19 macOS arm64, view-only 7.2.14 Windows).
Auto Relocate stays hidden from the UI (#415, no-unhide decision stands); only
backend and data behaviour is covered here. Physical device and firmware
coverage is UNKNOWN: nothing below was observed on hardware.

| Audit item | State |
|---|---|
| `FileNameL` untouched by manual Relocate | Fixed (#765). |
| ANLZ `PPTH` rewrite in `.DAT`/`.EXT`/`.2EX`, `FolderPath` form | Fixed (#1255). |
| `rb_data_status = case when usn != 0 then 257 else 0 end` | Fixed (#1298). |
| Windows file-ID lookup (`OpenFileById`) | Fixed (#433, `volfs::path_of`). |
| Search Cancel keeps what was found | Fixed here: `Walks::with_cancel`, `plan` returns `cancelled`, command `cancel_auto_relocate`. No UI is wired. |
| Search bound | Deliberate difference: rekordbox has none. rbx keeps `MAX_ENTRIES` so a search folder that is a disk root cannot run unbounded; Cancel now exists too. |
| End-of-run report | Deliberate difference, hidden UI: the report DTO carries found/unresolved counts rekordbox does not show. Revisit with #415. |
| `ContentLink` bit `0x80` | Not written. The audit says the bit is written only when it changes but does not give its direction or the Windows value, so a guess could corrupt a row. rbx preserves the stored value and treats a row that has it as exempt from the base-drive namespace (`SPECIAL_PATH_LINKS`). [UNKNOWN] needs an observed Rekordbox relocate onto/off the mapped drive. |
| Cloud share state (`shareOnCloud`) | Not implemented: needs Dropbox/Google Drive service state rbx does not hold. Cloud-shared rows keep their existing path policy. |
| Track kinds (browse type 1 and 6) | Equivalent: rbx relocates only live `djmdContent` rows, which are collection and video tracks. |
| Missing scan writes nothing | Already true: `relocate::scan` reads the in-memory index (`is_missing`) and has no writer. |
| Preferences pane | Out of scope here (UI); see `src/lib/preferences.ts`. |
