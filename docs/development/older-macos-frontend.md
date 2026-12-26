# Older macOS frontend candidate

The experimental frontend target is Safari 13.1 on fully patched Intel macOS
10.13.6 with WebKit 13.1.2. Apple Silicon retains macOS 11. The [native build and
verification plan](../plans/older-macos-support.md) covers both Intel packages.
High Sierra support remains experimental pending tests on that OS.

## Compatibility checks for the Intel build

- The playlist editor parses decimal tag and color IDs one digit at a time
  with signed 32-bit wrapping, matching `rbl_index::smart::my_tag_key`.
  The build rejects BigInt calls and literals. The browser test removes
  BigInt and chooses two numeric tags from the built mock application.
- On Intel macOS before 11, the artwork handler converts WebP bytes to
  PNG for display, including cached covers and covers with misleading
  extensions. It limits input to 4096 pixels per side and previews to
  1024 pixels per side. It never rewrites the source artwork.
- If report verification fails or stays silent for 20 seconds, the user
  can retry with the draft intact or open the public GitHub bug form.
  The external link contains no draft, email, logs or private receipt.
  Automated tests use a local verification fixture and intercept the link.

## Architecture

- Every window starts in `src/main.tsx`. Keep vendor and app evaluation behind
  the dynamic import. The startup error path uses the existing catalog directly
  because even the React translation provider can fail to load.
- `config/compatibility.json` defines browser targets and the list of APIs
  requiring review. Terser compresses the obfuscated chunks within the existing
  JavaScript budget. The initial size includes both bootstrap and application.
- `pnpm lint` runs ESLint and Stylelint. `pnpm build` parses all emitted
  scripts, including vendor and lazy chunks, and inspects final styles.
  ES2020 is a syntax check. A clean scan cannot verify browser API behavior,
  computed property access, dynamically constructed regexps or native IPC.
- `postcss.config.mjs` emits a preflight for engines without cascade layers
  and keeps the original layers on capable engines. The only important rule
  in the reset is hidden content. New layers and important declarations need
  a precedence review. The SVG view boxes supply intrinsic ratios for stars
  and records. Native controls retain their system colors without accent-color.
- Archived WebKitLegacy 610.1.12+ lacked ResizeObserver and failed at the
  first waveform ref. Load the pinned Apache-2.0 @juggle/resize-observer
  chunk only when needed, before importing the application. The license
  ships under public/licenses. The pane test removes the native observer
  before loading the built app. Older WebKit also paints raised or opaque
  controls over the playlist title and search fields, so their legacy
  styles switch off native appearance.
- A one-pixel layout probe enables margin fallbacks only when flex gap is
  missing. Grid gap is independent. Wrap anonymous text next to icons and
  checkboxes in a span so spacing has a real element to act on. Check custom
  margins, order, pseudo-elements and wrapping at narrow widths when adding
  layouts. A flex fallback can require an explicit adjustment such as
  `--flex-start` on a dual-deck control.
- Use `Modal` for modal dialogs. The fallback portals into the body and
  isolates siblings for the active stack entry. Browser tests cover keyboard
  handling, late-mounted content and focus restoration. VoiceOver and older
  WebKit still need direct verification.

## Reproduce

From a clean reference checkout build the mock frontend with
`pnpm install --frozen-lockfile && pnpm build:mock`. Keep that dist-mock as
the first argument to the comparison. From the candidate checkout run

```sh
pnpm install --frozen-lockfile
pnpm lint
pnpm build
pnpm budget
pnpm test
pnpm e2e
node scripts/frontend-inventory.mjs > /tmp/frontend-inventory.json
node scripts/check-compatibility.mjs dist
node scripts/compare-macos-ui.mjs /path/to/reference/dist-mock dist-mock /tmp/ui
node scripts/compare-macos-ui.mjs /path/to/reference/dist-mock dist-mock /tmp/fallback --fallback
swift scripts/desktop/webkit-frontend.swift dist-mock
```

The inventory resolves TypeScript signatures to distinguish local functions
from platform calls and omits tests and mock fixtures. For dependency review,
pass the locked Tauri crate's scripts directory as the optional second argument
to `check-compatibility.mjs`. Set `RBXPORT_INVENTORY=1` for per-chunk API
locations. Template parsing precedes native substitutions.

The visual comparison saves before and after PNGs at 1600×980, freezes the
clock and FPS readout, blocks external resources and reports every pixel
difference, including minor rasterization noise. It exits nonzero on any
difference. Inspect each difference before accepting it. Use `UI_CASES` with
comma-separated names to repeat a subset and `UI_METRICS=1` for element boxes.
The fallback comparison removes selected browser APIs and CSS capabilities
in a modern engine. It cannot emulate a specific Safari release.

The Mac smoke test loads the built mock app in isolated WKWebViews through a
local tauri:// handler with the configured CSP. It checks visible-size content
in the main, Preferences, Sync, Report and Log views. It does not invoke the
installed desktop app or access a rekordbox library. The real shell, signed
assets, IPC payloads, update path and physical Intel performance still require
the plan's target-machine tests before lowering the minimum.
