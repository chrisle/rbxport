# Keyboard commands

[Documentation](../README.md) · [Conventions](../development/conventions.md)

This reference covers how a keyboard shortcut reaches the code that runs it,
and lists every bound action with its other entry points and what rekordbox
exposes for it. It started as the audit in #431, which found commands whose
behavior could only be reached by pressing their key.

| Area | Code |
| --- | --- |
| The key map, as rows | `src/lib/shortcuts.ts` (`BINDINGS`), `src/lib/keyPresets.ts` |
| The command registry | `src/lib/commands.ts`, `src/store/useCommands.ts` |
| Shell commands (search, master volume, Analyze Track, Sort Items) | `src/app/App.tsx` |
| Track list commands (selection, cursor, Renumber Track Order) | `src/views/browser/TrackTable.tsx` |
| Locate track loaded on deck | `src/lib/locateLoaded.ts`, `src/views/browser/TrackTable.tsx` |
| Deck commands | `src/views/player/Player.tsx` |
| EQ kill commands | `src/views/player/MixerStrip.tsx` |
| Native menu items | `src-tauri/src/menu.rs`, `src/lib/menu.ts`, `src/lib/nativeMenu.ts` |

## How a key runs a command

```mermaid
flowchart LR
    Key[keydown] --> Handler[component key handler]
    Handler -->|dispatch: key map, focus| Action[Action]
    Action --> Run[runCommand]
    Menu[native menu item] --> Run
    Other[button, script, test] --> Run
    Run --> Registry[(commands.ts registry)]
    Registry --> Owner[handler registered by the owning component]
```

An `Action` in `shortcuts.ts` is a command. The component that owns the
state the command acts on registers its handler with `useCommands` while it
is mounted. It registers in a scope when there are several of that thing:
`a` and `b` for the decks, `main` and `sub` for the main browser's and the
sub-browser's track lists. A key handler only decides whether a press is
the command: the key map, where the focus is, and which deck or list it is
for. It then calls `runCommand(action, { scope, repeat })` and swallows the
key only when the command applied. A menu item or anything else calls the
same `runCommand`, so it gets exactly what the key gets.

A handler returns false when the command does not apply right now: the deck
is empty, the list has no rows, nothing is selected to load. The key then
falls through to the webview and the OS, as an unbound key does. `repeat`
is true for a held key's auto-repeat. A command that runs once per press
(Set Hot Cue, Memory Cue, SYNC, Mute) ignores repeats; a menu item never
sends one.

rekordbox is built the same way. Its keys are `juce::ApplicationCommandManager`
command ids, and its menu bar's items are `PopupMenu::addCommandItem` calls
on the same ids, so a key and a menu item reach the same
`MainComponent::perform` [OBS static, rekordbox 7.2.19 macOS arm64,
`MainComponent::getMenuForIndex` @0x100964638].

## What rekordbox puts in its menu bar

[OBS static] rekordbox 7.2.19's menu bar outside the project/lighting
branch is File, View, Track, Playlist and Help
(`MainComponent::getMenuBarNames` @0x1009643d8). It has no Edit menu. The
command id of every `addCommandItem` call in `getMenuForIndex`, with its
Keyboard-pane name, is in
`rbxport-worktrees/parity/issue-431/values-rekordbox-menubar-command-items.tsv`
next to the main checkout. None of the deck commands, Search (7003), Volume,
Volume Down or Mute (3003-3005), or Locate track loaded on deck (b139) is a
menu item. Command b139 is referenced only by `MainComponent::perform` and
`rb::KeyMappingEditorComponent::needModifier`.

## The audit

"Entry points" lists every way into the command after #431. "Menu bar"
says whether rekordbox 7.2.19's menu bar lists the command [OBS static, see
above]. Player B's rows are Player A's with shift and run the same commands
in the `b` scope. Keys are the Export preset's.

### Browser and shell

The Track and Playlist menu items are greyed by `src/lib/menuBar.ts`, which
follows rekordbox's `ListViewer::isActiveCommand` @0x1003dc540 and
`TreeViewer::isActiveCommand` @0x10155c434: nothing is live until a track list
or the tree has been clicked (`src/lib/browserFocus.ts`), the Track menu
answers the clicked list only, and the Playlist menu the tree on that side.
The shell keeps the states (`set_menu_enabled`).

| Command | Key | rekordbox id | rekordbox menu bar | Entry points | Owner, scope |
| --- | --- | --- | --- | --- | --- |
| Search (`focusSearch`) | command + F | 7003 | no | key; clicking the search box | App, none |
| Clear Search (`clearSearch`) | esc | none (RBXport's own) | no | key | App, none |
| Analyze Track (`analyseSelection`) | shift + command + A (RBXport's own key; rekordbox's Export preset binds none) | 4000 | Track › Analyze Track | key; Track › Analyze Track (added in #431); list context menu | App, none |
| Select All (`selectAll`) | command + A | none (list built-in) | no | key | TrackTable, `main`/`sub` |
| Cursor Up, Down, Page Up, Page Down, to Top, to Bottom | cursor keys, page up/down, home, end, command + cursor up/down | none (list built-in) | no | key | TrackTable, `main`/`sub` |
| Extend Selection Up/Down (`extendUp`, `extendDown`) | shift + cursor up/down | none (list built-in: `CustomListBox::keyPressed`, #514) | no | key | TrackTable, `main`/`sub` |
| Load on Player 1 (`loadPlayer1`) | enter | none | no | key; double-click a row; drag to the deck | Player, `a` |
| Load on Player 2 (`loadPlayer2`) | shift + enter (RBXport's own) | none | no | key; list context menu; drag to the deck | Player, `b` (2 PLAYER layout only) |
| Locate track loaded on deck (`locateLoaded`) | command + L | b139 | no | key; Track › Locate track loaded on deck (#430) | TrackTable (main browser), none |
| Show in Finder (`showInFinder`) | command + R (rbxport default) | 400d | Track › Show in Finder | key; list context menu; Track menu | TrackTable, `main`/`sub` |
| Renumber Track Order (`renumberTrackOrder`) | unbound | 500e | Playlist › Renumber Track Order | key once bound; column header menu; Playlist › Renumber Track Order (#513) | TrackTable, `main`/`sub` |
| Import To Collection, Analysis Lock On/Off, Reload Tag, Remove from Collection, Auto Relocate, Relocate (`importToCollection`, `analysisLockOn`, `analysisLockOff`, `reloadTag`, `removeFromCollection`, `autoRelocate`, `relocate`) | unbound in Export; configurable in Keyboard | 400f, 4012, 4013, 4003, 400b, 4014, 400e | Track › the same names | list context menu; Track menu (#513) | TrackTable, `main`/`sub` |
| Create New Playlist / Intelligent Playlist / Folder, Delete Playlist, Export a playlist to a file (*.txt / *.m3u8) (`createPlaylist`, `createIntelligentPlaylist`, `createFolder`, `deletePlaylist`, `exportPlaylistTxt`, `exportPlaylistM3u8`) | unbound in Export; configurable in Keyboard | 500a-500c, 5004, 5005, 5006 | Playlist › the same names | Playlist menu (#513), on the selected node; the tree menu calls the same handlers on the node it opened on | TreeView, `main`/`sub` |
| Import Playlist (`importPlaylist`) | unbound in Export; configurable in Keyboard | 5009 | Playlist › Import Playlist | key once bound; native menu; device playlist context menu | TreeView, `main`/`sub` |
| Sort Items (`sortItems`) | unbound | 500d | Playlist › Sort Items | key once bound; tree context menu on a folder or the Playlists heading (#443); native Playlist menu (#513) | App (the folder selected in the tree), none |
| Volume, Volume Down (`volumeUp`, `volumeDown`) | command + F12, command + F11 | 3003, 3004 | no | key; the master knob sets the level directly | App, none |
| Mute (`mute`) | command + F10 | 3005 | no | key | App, none |

An explicit Load also reloads a track already on that deck, using the ordinary load behavior: restart at the beginning and retain the deck's play/pause intent. A layout remount or a row metadata refresh does not reload it. A missing-file refusal leaves the previous track loaded.

### Deck

| Command | Key (Player A) | rekordbox id | rekordbox menu bar | On-screen control that calls the same function |
| --- | --- | --- | --- | --- |
| Play/Pause | spacebar | 3006 | no | PLAY |
| Cue | C (held) | 3007 | no | CUE (held) |
| Quantize | Q | 301c | no | Q button |
| Jump Forward, Jump Reverse | cursor right, cursor left | 3008, 3009 | no | jump buttons |
| Memory Cue | M | 3024 | no | the memory store button |
| Call Previous/Next Memory Cue | B, N | 303a, 3039 | no | memory call buttons |
| Delete Memory Cue | X | 303b | no | the memory delete button |
| Memory Cue 1-10 | A to ; | 3025-302e | no | none |
| Loop In, Loop Out, Exit/Reloop | I, O, R | 300a-300c | no | loop buttons |
| 1 to 32 Beat Loop | 4 to 9 | 3012-3017 | no | the beat loop length and its start |
| Loop /2, Loop x2 | /, option + \ | 3018, 3019 | no | loop steps |
| Set Hot Cue A-H, Clear Hot Cue A-H | 1-3, command + 1-3; D-H unbound | 301e-3023, 3054/3055, 307f-308e | no | hot cue pads and their clear buttons |
| Show Memory Cues, Show Hot Cues, Show Information | F10, F11, F12 | 303f-3041 | no | panel tabs |
| Change Metronome sound | F9 | 3042 | no | none; the metronome menu picks a sound directly |
| SYNC, Master Tempo, Tempo Reset | F1, F2, F3 | 304b, 304d, 304e | no | SYNC, MASTER TEMPO, RST |
| BPM +, BPM - | F7, F6 | 3051, 3052 | no | none (the tempo slider) |
| Adjust BPM/BeatGrid | command + G | 303e | no | GRID pad mode |
| Shift Beatgrid left/right | command + cursor left/right | 3044, 3043 | no | grid shift buttons |
| Shift Beatgrid to the center | option + command + \ | 3045 | no | none |
| Mark the downbeat here (`markDownbeat`, Make playhead beat 1) | unbound (RBXport's own) | none established | no | existing GRID downbeat button |
| Low, Mid, High Kill (`eqKill*`) | unbound (RBXport's own) | none | no | mixer kill buttons (MixerStrip, `a`/`b`) |

Every deck command is registered by `Player` for its deck, and its key
handler only checks the deck and calls `runCommand`. A command on the
deck's track does not apply while the deck is empty (`playback.idle`), as
before. Quantize is a deck setting, so Q and its button both apply before a
track loads. Jump, Load on Player 1 and 2, the panel tabs and the metronome
sound apply to an empty deck too.

The assignable downbeat action is app-owned and starts without a key in every
preset. Player A and B have separate rows. It calls the existing button action
once per press; an empty/hidden deck, locked or protected grid, or active partial
grid scope cannot edit. This adds no native command ID/default and does not
change the button's grid transformation or reuse TAP/Shift Beatgrid to center.

### Keys that are not in the key map

- Delete and backspace in a track list run the same removal the list's
  context menu runs (`deleteKeyAction` in `src/lib/contextMenus.ts`).
  With the primary modifier held (Command on macOS) the playlist, history
  and Tag List removals skip their confirmation, as rekordbox's alert
  promises: "Press Command + Delete to remove immediately" (#1054). The
  confirmation's second line says so. Remove from Collection still asks,
  because it is permanent. A key bound to something else in the Keyboard
  pane wins first. [OBS] static analysis of the missing-file list's
  `deleteKeyPressed` (`alphatheta-docs/platform/rekordbox-auto-relocate.md`).
  [UNKNOWN] whether the main list's handler skips the prompt on Command,
  and the Windows/Linux modifier ([ASSUME] Ctrl).
- In the [Missing File Manager](../user/missing-files.md), Delete and
  Backspace ask before removing selected tracks from the collection. The
  primary modifier skips this prompt for the manager's undoable removal.
  Command+A or Ctrl+A selects every row in the scan. Escape dismisses a
  row menu and leaves the manager open. Use OK to close the manager.
- Releasing Cue's key, or the window losing focus, lets go of a held CUE
  (`dropCue`), as releasing the CUE button does.
- The menu accelerator rows (`menu.*` in `BINDINGS`) are the native menu's
  own items. On Windows, `menuAccelerator` turns the keystroke into the
  item's id and runs it as a click.

## Decisions and differences

- No command is left shortcut-only by a product decision. Commands with no
  rekordbox menu item and no on-screen control (the cursor keys, Mute, BPM
  + and -, Change Metronome sound, Shift Beatgrid to the center, Memory Cue
  1-10) are registered commands that any entry point can run. They get no
  new visible control, because rekordbox's menu bar has none for them and
  RBXport does not add features rekordbox lacks.
- Locate track loaded on deck is in RBXport's Track menu by the decision
  in #430, although rekordbox's menu bar does not list it [OBS static].
- Track › Analyze Track has no accelerator, as in rekordbox. On macOS a
  menu accelerator would take the key before the webview sees it, which
  would ignore a key changed in the Keyboard pane.
- Holding Shift Beatgrid left/right on the keyboard shifts the grid one
  normal step per repeat. Holding the on-screen button uses the larger held
  step. This predates #431 and was kept as it was. [UNKNOWN] What a held key
  does in rekordbox.
- Track Add To Playlist / Export Track and Playlist Export Playlist use live
  destinations from the focused browser. Import Playlist acts on a selected
  device playlist. Their native and context entries run the same guarded
  commands; removed destinations are refused. Export Playlist is also live on
  the Playlists heading while something is under it, and writes each top-level
  playlist and folder to the chosen device in turn through the folder export
  path. It is live on a selected History session (not a year or month, which
  hold no tracks) [OBS static, `TreeViewer::isActiveCommand` @0x10155c434,
  rekordbox 7.2.19]: the session's tracks, in play order, are written as a
  plain playlist named for the session, with no library id, at the stick's
  root, sent as `history:<id>` so it never collides with a library playlist
  id; it is matched again by name on the next export and kept when other
  playlists or tracks are exported. [ASSUME] The name and play-order
  membership match rekordbox's own export. [UNKNOWN] Physical-device and
  rekordbox-written-stick behavior. Dynamic destination commands
  have no invented destination-picker shortcut. The established static
  Track/Playlist commands are configurable in Keyboard, unbound in Export;
  Performance presets keep their existing source-derived keys.
- Native menu state and language-rebuild acceptance on macOS, Windows and
  Linux remains separate from descriptor, fixture and browser-mock coverage.
  Root Delete / root or folder file-export reference questions remain tracked
  in #513. Cloud and sharing commands remain excluded.
- Track › Analyze Track (0x4000) and Analysis Lock On (0x4012) share one
  enable predicate. [OBS static, rekordbox 7.2.19]
  `BrowseBasicView::isActiveCommand` @0x1003153cc sends 0x4000-0x49ff to the
  focused component cast to a `ListViewer`; `ListViewer::isActiveCommand`
  @0x1003dc540 (arm @0x1003dc5c8, per-row loop 0x1003dccd8..0x1003dce10,
  `RowDataTrack::isAnalysisEnabled` @0x100ce3f00) answers only for its own
  list box, so the focused list answers, main or sub. Both items are enabled
  only when some selected eligible row is not analysis-locked (the bit
  Analysis Lock Off 0x4013 tests, `djmdContent.Analysed & 128`), so both are
  greyed when every eligible selected row is locked. RBXport enables them for
  the focused list (`lists[menuBarSide(focus)]`) with a nonempty selection of
  collection-backed rows, at least one treated as present, at least one
  unlocked (`any_analysis_unlocked`, the complement of Lock Off's
  `any_analysis_locked`), and a registered command. The keyboard commands
  re-check the same query and do nothing on an all-locked selection. Explorer
  keeps its folder fallback (lock state not read); device lists stay greyed.
  [UNKNOWN] The meaning of the other row flags the routine tests (bits 1, 5,
  24, 27) and of row types 1 and 6; RBXport does not model them. Native menu
  and keyboard behaviour on physical hardware and live macOS/Windows menus
  is UNKNOWN.

Show in Finder (`showInFinder`): rbxport defaults to Command+R on macOS and Ctrl+R on Windows. Select one track in the active browser or playlist to reveal and highlight its audio file in the system file manager. Change or remove the shortcut in Preferences › Keyboard › Track. Missing files and multiple selections are not revealed; typing in a field does not trigger it. This default is an rbxport choice. Performance presets retain their own mappings: Performance 1 leaves reveal unbound so Command/Ctrl+R still runs Jump Reverse; Performance 2 binds reveal to Command/Ctrl+R.

Ordinary Create New Playlist selects the saved row in the tree that initiated
the command, after that row has been refreshed. The result carries its exact
database ID, so another same-name creation cannot receive the selection.
Later navigation, input, library replacement or closing the secondary browser
retires that pending selection. Creation does not force keyboard focus or
start renaming. Existing generation-only creation callers remain supported.

Create New Intelligent Playlist selects the made node the same way, but only
after the criteria dialog is confirmed and the write has landed: cancelling,
or a refused write, selects nothing. The new node is the single intelligent
playlist the refreshed tree has that the tree at the confirmed save did not
(never a name match), selected in the tree (main or secondary) that issued
the command. Typing or clicking inside the dialog does not retire the pending
selection; input elsewhere does. It starts no inline rename (the name is
entered in the dialog) and does not take keyboard focus. Editing an existing
intelligent playlist (rule or name) never changes the selection.
[OBS static] rekordbox 7.2.19 (macOS arm64): `TreeViewer::treeMessageAddItem`
@0x1015703d0 opens `CriteriaWindowManager` (call @0x101570fe8);
`CriteriaCallback::willHideWindow` @0x101588b54, when not cancelled, finds
the child whose listId equals the new id and calls `TreeViewer::setSelectItem`
@0x10155d2b4; there is no `startEdit` and no `grabKeyboardFocus` call.
[UNKNOWN] live behavior and Windows were not observed; no physical-device or
native-input coverage is claimed.

## Keyboard audit (#412)

[OBS static] rekordbox 7.2.19 (macOS arm64) Export (Preset) and the two
Performance presets, against `BINDINGS` in `src/lib/shortcuts.ts`.
`src/lib/exportAudit.test.ts` recomputes the Export numbers and checks that
every command below is listed. [UNKNOWN] Windows native key capture and stock
rekordbox's own pane: no Windows binary or rekordbox install was read, and
Windows keys are the macOS keys with `command` as ctrl and `option` as alt
[ASSUME]. Physical key events on Windows stay a native acceptance gate.

**Export tree** (rekordbox's 10 groups, 206 rows): 110 are built on
rekordbox's own default chord; 68 are built and unbound, as rekordbox binds
no key to them by default; two are built unbound here on a different chord
because Command/Ctrl+cursor down/up already navigate the browser; 26 rows are
not built, listed here as the follow-up set. Each is a command whose
underlying feature RBXport lacks, or an action it has not yet exposed;
RBXport shows none of them as a working shortcut.

This slice binds `301a`/`301b` to Player A's existing list skip controls,
`3057`/`3157` to seek to the start, `30ac`/`30ad` to the editable GRID
halve/double controls (rekordbox's Deck 2 group has no counterpart [OBS
static, 7.2.19], so Player B's halve/double rows are app-owned and unbound), and `3000`/`3001`/`3002` to the shared
waveform zoom controls. They retain the Performance preset keys and per-key
overrides. Their Export defaults remain unbound except that `301a`/`301b`
would use Command/Ctrl+cursor down/up, which already runs Cursor to Bottom/Top;
the conflict is recorded as two different-chord rows. Player B has no list
continuation callback, so `311a`/`311b` remain unavailable.

| Group | Not built (rekordbox command id) |
| --- | --- |
| Browse | `7000` Search for tracks in Collections, `7005` Search playlists/folders, `7001` Preview Play/Stop, `7002` Preview Skip |
| Player A / B | `301d`/`311d` Time Mode, `303c` Loop/Cue, `3046` Expand and `3047` Shrink beat intervals, the 1/64 to 1/2 and 64 beat loops (`u1/64`, `u1/32`, `u1/16`, `u1/8`, `u1/4`, `u1/2`, `u64`: rows with no key and no rekordbox id in the capture) |
| General | `1001` Quit rekordbox (the app's own Quit item takes the key) |
| Track | `b137` Undo track load (Command+Z is the History menu's Undo), `b138` Display in bold |

**Performance presets** (191 rows): the commands below have no binding here,
so the Performance panes list them without a working key. They are the
follow-up set for tickets that need a feature RBXport lacks (stems and
sampler, sequencer, recording, tempo-range and slicer modes, Split Screen,
Tag List switch, deck zoom) or an action not yet exposed on an existing
control. Tickets for them are to be filed by the maintainer with `[OBS]`
evidence; this change files none.

| Group | Not built (rekordbox command id) |
| --- | --- |
| Deck 1 | `304c` Beat Sync Master, `305a` `305b` `305d` `305e` tempo steps, `3060` Reverse, `3061` Slip Reverse, `30a5` Auto Beat Loop, `300f` `3010` `3011` 1/8, 1/4, 1/2 beat loops, `30a7` Metronome Volume, `3046` `3047` beat intervals, `30af` Show GRID Panel, `30b2` `30b3` `30b4` `30b5` tempo range modes |
| Deck 2 | the same commands at `31xx` (`314c` `315a` `315b` `315d` `315e` `3160` `3161` `311a` `311b` `31a5` `310f` `3110` `3111` `31a7` `3146` `3147` `31af` `31b2` `31b3` `31b4` `31b5`) |
| General | `7000`, `7005` |
| View | `b04d` Toggle the layout, `b05a` Hide Title, Artist, and Artwork on Decks |
| Browse | `b12f` `b130` `b133` `b134` Instant Doubles, `b137`, `b11b` Switch to Tag List, `b04c` Show Split Screen, `b138` |
| Sampler | Playback slots `f000` `f001` `f002` `f003` `f004` `f005` `f008` `f009` `f00a` `f00b`; Pause slots `f010` `f011` `f012` `f013` `f014` `f015` `f018` `f019` `f01a` `f01b`; `f03d` Playback Sequence, `f03f` Previous Sequence, `f040` Next Sequence |
| Recordings | `d0f0` Start/Pause REC |
| File | `1001` Exit |

**Menu shortcuts and presets.** The native menu releases an accelerator when
the selected preset or a saved action override uses its chord, and restores it
when that action moves away. This includes Performance 1's Import and four
layout keys (Command/Ctrl+O, 7, 8, 9, 0) from #952; Import Folder's
Command/Ctrl+Shift+O also yields to an explicit action override. Menu clicks
remain available. Edit-history and OS text shortcuts stay with the native menu.
Performance 2 and None keep the menu keys unless an override claims one.
[UNKNOWN] whether stock
rekordbox's None preset also clears its own menu accelerators; RBXport keeps
the menu's, so the app's menus stay reachable by key.

## Follow-up ticket drafts (#412)

These are drafts for the maintainer; no ticket was filed. Each needs its own
feature scope and observed default before a working shortcut can be claimed.
Windows native key capture remains [UNKNOWN].

| Draft | Commands and required feature |
| --- | --- |
| Library search and preview | `7000` collection search, `7005` playlist search, `7001`/`7002` preview transport; define matching UI and focus behavior. |
| Deck transport and loops | `300f`/`3010`/`3011` and `310f`/`3110`/`3111` fractional beat loops, `30a5`/`31a5` auto beat loop, `304c`/`314c` Beat Sync Master, `3060`/`3160` Reverse and `3061`/`3161` Slip Reverse; implement the underlying controls first. |
| Deck views | `303c` Loop/Cue, `3046`/`3047` and `3146`/`3147` beat intervals, `b04c` Split Screen, `b11b` Tag List, and `311a`/`311b` Player B list continuation; establish the actual view or list behavior first. |
| Mixer and recording | `30a7`/`31a7` metronome volume, `f000` sampler playback family, `f010` sampler pause family, `d0f0` recording transport; add the absent feature before mapping keys. |
| Remaining preset-only actions | `b04d`, `b05a`, `b12f`, `b130`, `b133`, `b134`, `b137`, `b138`, `30b2`–`30b5`, `31b2`–`31b5`, `f03d`, `f03f`, `f040`, and `1001`; investigate each feature and platform behavior before implementation. |
