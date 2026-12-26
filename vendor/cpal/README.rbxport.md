# CPAL in RBXport

Source is the published CPAL 0.18.2 crate (Apache-2.0, see LICENSE).
The crates.io archive SHA-256 is
`6f02e8d0327b42d3e2e4ab2119af397344eb9fc54a34bf0ddeaa1277af8681f1`.
Only the build inputs, manifests, README, examples and license are included.

The macOS backend keeps an optional process tap on every stream. Its drop
code imports `AudioHardwareDestroyProcessTap` even when RBXport only opens
an output stream. Intel builds target macOS 10.13.6, which lacks that API.

In `src/host/coreaudio/macos/{mod,device}.rs`, omit the loopback module and
stream field on x86_64. Reject input on output-only devices before changing
the hardware format. Regular input and playback remain available. Apple
Silicon retains the upstream loopback path.

When upgrading, check for an upstream opt-out and run the packaged app
audit in docs/plans/older-macos-support.md before removing the patch.
