# Documentation

New developers should follow the [developer reading path](../README.md#developer-reading-path).
Commands in these guides run from the repository root unless stated otherwise.

## Development

| Guide | Use it when |
| --- | --- |
| [Getting started](development/getting-started.md) | Setting up a checkout and choosing a safe run mode. |
| [Architecture](development/architecture.md) | Finding the owner of a feature or tracing a request. |
| [Analysis stages](development/analysis-stages.md) | Registering analysis extensions and controlling execution order. |
| [Conventions](development/conventions.md) | Writing code that fits the project. |
| [Product decisions](development/product-decisions.md) | Checking whether a feature fits RBXport's focused scope. |
| [Testing](development/testing.md) | Choosing checks and interpreting their results. |
| [Contributing](../CONTRIBUTING.md) | Reporting an issue or preparing a change for review. |
| [Debugging](development/debugging.md) | Diagnosing failures and managing local output. |
| [Releases](development/releases.md) | Understanding versions, CI, and release operations. |
| [Homebrew packaging](development/homebrew.md) | Generating, verifying and submitting the macOS cask. |
| [Sentry](development/sentry.md) | Configuring crash reporting for a build. |

## Using the app

[Find missing tracks](user/missing-files.md) explains how to reconnect moved music, set search folders and repair a batch.

- [Track analysis settings](user/analysis-settings.md): choosing stages and queuing a batch.
- [USB export](user/usb-export.md): compatibility conversion and playlist cleanup.
- [Updates](user/updates.md): update settings, and the Stable and Nightly channels.
- [Backups](user/backups.md): backup contents, storage, and restoration.
- [Waveform scrubbing](user/waveform-scrubbing.md): drag behavior and its audio filter.
- [AppleScript](user/applescript.md): macOS automation, objects, commands, and examples.
- [Linux](user/linux.md): starting a library from scratch without rekordbox, importing, and exporting to a USB stick.
- [Homebrew](user/homebrew.md): installing and removing RBXport on macOS with a cask.
- [APT repository](user/apt.md): installing and updating the Debian/Ubuntu package with `apt`.
- [Nix](user/nix.md): installing, running, developing, and removing the flake.
- [FAQ](user/faq.md): what RBXport is for, and why DJ controllers are not registered or mapped.

## Technical references

- [Library location](reference/library-location.md): which rekordbox library opens, switching it in Database management, and missing drives.
- [USB export format](reference/usb-export-db.md): files, binary records, implementation, verification, and unknowns.
- [USB export pipeline](reference/usb-export-pipeline.md): how an export and selective sync run from the Sync Manager to the stick, their safety checks and recovery, what has been validated, and where to change it.
- [Library backups](reference/backups.md): how backups are created and restored, and why.
- [Keyboard commands](reference/shortcut-commands.md): how a key, a menu item and a button run one shared command, and the audit of every bound action against rekordbox's menu bar.
- [Auto Relocate search folders](reference/auto-relocate-search-folders.md) compares the search settings and behavior with rekordbox.
- [Library Undo coverage](reference/library-undo.md): which library actions Edit › Undo reverses, which are permanent or external, and the follow-up tickets.
- [LINK behavior and hardware coverage](reference/link-testing.md): device dialects, behavior catalog, and physical checks.
- [Analysis crate](../crates/rbl-analysis/README.md): algorithm reading path and evaluation tools.
- [Waveform calibration](reference/waveform-analysis.md): measured overview behavior and its limits.
- [Audio timeline](reference/audio-timeline.md): where decoded audio starts and ends for MP3, AAC `.m4a`, Ogg Vorbis and Opus, and what is not known.
- [Waveform hover destinations](reference/waveform-hover.md): independent seek feedback and unchanged detail-waveform gestures.
- [Layout switches and the hidden deck](reference/layout-hidden-decks.md): what rekordbox does to the deck a layout hides, the static evidence, and the pause RBXport copies (#548).
- [Playback crate](../crates/rbl-deck/README.md): thread model, code map, and test workflow.
- [Playback test fixtures](../crates/rbl-deck/tests/fixtures/README.md): generated audio and regeneration.
- [Licensing](../LICENSING.md): bundled library terms.

- [Device grid edits](reference/device-grid-edits.md): loaded-row identity,
  USB publication guards, fixture coverage and remaining evidence limits.
- [Audio formats plan](plans/audio-formats.md): missing audio formats inventory,
  Ogg Vorbis/Opus implementation, deferred formats and evidence limits.

## Internal material

The sibling `rbxport-private` checkout contains firmware harnesses, private test
assets, captures, and investigations. Run registered suites through
`npm run tests:private` in this checkout. The private repository's README
explains its layout; its `verification/` directory holds local run evidence.
Keep credentials, installed library backups, and copyrighted test audio out
of the public repository.

## Brand assets

`assets/brand/` contains the app icons, graphics, wordmarks, combined logos,
and reference board. See its `README.txt` for format details. The centered
README logo uses the existing color/white lockup.
