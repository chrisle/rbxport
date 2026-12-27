# Sentry crash reporting

[Documentation](../README.md) · [Debugging](debugging.md)

Crash reporting is optional for local builds. The renderer uses the build-time
`VITE_SENTRY_DSN`; native Rust uses `SENTRY_DSN`. Each client needs its own DSN.
The renderer skips initialization in Vite development mode.

## Reported data

The app reports unhandled renderer errors, native panics, and internal backend
errors. Backend error messages are omitted because they can contain library
paths or track metadata. User/request context and breadcrumbs are removed;
performance tracing and session replay are not enabled.

For new native internal-error events, `backend_site` names the Rust source file
relative to `src-tauri/src/` plus line and column. Repeated reports from the
same site group together; the full error text stays in the local application.
Use the event release (or `build_sha` if provided by CI), `build_os`, and
`build_arch` to locate the call. A call site identifies where the application
reported the error, not necessarily its cause. Unknown paths are omitted;
existing events cannot be retroactively attributed this way.

A panic that a command catches (`run_command`) is reported as one such event
with two more tags: `command`, the command's compile-time name, and
`panic_site`, where the panic was raised. The site is `file:line:column`
relative to `src-tauri/src/` or to the workspace (`crates/<crate>/src/...`);
a panic raised in a dependency or the standard library is tagged `external`,
and one whose site was not recorded is tagged `unknown`. These events group by
command and panic site. The panic message and the command's arguments are not
included in that event.

The implementations are `src/lib/sentry.ts` and `src-tauri/src/sentry.rs`.
Check them when changing telemetry; do not broaden collection incidentally.

## Configure a packaged build

Supply `VITE_SENTRY_DSN` and `SENTRY_DSN` from an external secrets vault in the
build environment. Source-map uploads also require `SENTRY_AUTH_TOKEN`.
Then build the desktop app:

```sh
pnpm tauri build
```

Public contributor builds do not require these values. The source-map auth
token is used by Vite at build time and must not be included in the frontend
bundle or committed to the repository.

## Source maps

Vite uploads hidden maps for `rbxport@<version>`, then deletes them before
Tauri packages `dist/`. Keep the build version synchronized; see [Releases](releases.md).
