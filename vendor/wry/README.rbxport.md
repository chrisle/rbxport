# WebView2 object-message dispatch backport

This directory retains the complete normalized `wry` 0.57.0 crate as
published on crates.io, including its original MIT/Apache licenses.
Published crate SHA-256:
`a819957a01b3119af85e638a38d242af76dbc87d130dca67bfd0441072e21ff0`.

Only `src/webview2/mod.rs` differs from that published crate. Wry's IPC
`WebMessageReceived` handler reads every message with
`TryGetWebMessageAsString`, which fails with `E_INVALIDARG` for a message
that is not a string. Upstream returns that failure from the handler, which
keeps the WebView2 bridge in `src-tauri/src/file_drop.rs` from receiving the
JSON-object request it posts with the dropped `File`s. The change returns
`Ok(())` for `E_INVALIDARG` alone, so Tauri's IPC never sees the object
message and other listeners still receive it. Every other error is returned
as before.

The same change was previously carried on wry 0.55.1 as a git patch
(`chrisle/wry` rev `ccd50e685b7d0ee6775a8e6c5021afcd9a0c4e2e`). It is
proposed upstream as tauri-apps/wry#1969, which was still open when this
copy was made. It moved here because Tauri 2.12.1's runtime requires wry
0.57, so the 0.55 git patch no longer applied.

Remove the root `[patch.crates-io]` entry and this directory together once
a wry release that Tauri's runtime accepts contains an equivalent fix. The
nested Cargo.lock is retained from the published package and does not govern
the app build.
