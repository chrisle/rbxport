# Releases

[Documentation](../README.md) · [Contributing](../../CONTRIBUTING.md)

The release entry point is `npm run deploy` from a clean, pushed `dev` checkout.
It needs the Hatchet CLI with a `development` profile (`hatchet login`). A normal push does not publish a release.

## Channels

| | Stable | Nightly |
| --- | --- | --- |
| Command | `npm run deploy` | `npm run deploy -- --channel nightly` |
| Hatchet workflow | `rbxport-release` | `rbxport-release-nightly` |
| Version | `X.Y.Z` | `X.Y.Z-nightly.YYYYMMDDHHMM` (UTC) |
| Update feed | `latest.json` | `nightly/latest.json` |
| Installers | bucket root | `nightly/`, with fixed links to the newest |
| `dev` and `main` | cut commit on `dev`, `main` fast-forwarded | unchanged |
| APT, Homebrew, Nix, Microsoft Store, Discord | yes | never |

Everything below this section describes the stable channel unless it says
otherwise.

The Hatchet cron `rbxport-nightly` starts a nightly at 3am Pacific when `dev`
has a change no release carries. Stable releases are only started by hand. Until
the first nightly is published, `nightly/latest.json` is not served: a copy set
to Nightly still gets stable updates, but its check fails when there is none.

### Versions

`X.Y.Z` in a nightly is the version its commits would be released as. SemVer
then orders `1.13.0` < `1.14.0-nightly.202612190300` <
`1.14.0-nightly.202612200300` < `1.14.0`, which is the updater's order.

- NSIS and the Windows file version keep only `X.Y.Z`. The updater and the
  protected Windows update helper compare the full version. No MSI is built,
  so its numeric-only version rule does not apply.
- MSIX also keeps only `X.Y.Z`, so a nightly MSIX must not go to the Store.
- dpkg orders `X.Y.Z-nightly.N` above `X.Y.Z`. The in-app updater installs with
  `dpkg -i`, which still moves on to `X.Y.Z`, but `apt` would not.
  `publish-apt-repo.sh` and `apt-repo.mjs` refuse nightlies.

### What the nightly workflow runs

It shares the stable release's concurrency limit, and validates the `dev`
commit it was given. All the scripts are in this repository:

1. `node scripts/nightly.mjs status` prints `publish=true` when `dev` has a
   change that no nightly or stable release has. The cron stops on `false`; an
   explicit run ignores it.
2. In a clean checkout of the `dev` commit, `node scripts/nightly.mjs cut`
   commits the version and generated notes and prints `source_sha` and
   `release_tag`. After validation, push only the tag. The commit never goes to
   `dev` or `main`, so stable versions and notes are unaffected.
3. The normal installer builds run on that commit.
4. `scripts/publish-nightly.sh`, with the installers in `out/`, uploads them
   and the notes the app's "What's new" opens, writes and checks the feed, then points the fixed
   [download links](../user/updates.md#stable-or-nightly) at them. It keeps the
   five newest nightlies in the bucket. Its inputs are listed at the top of the script. It refuses a stable version and a nightly
   older than the published one.

### In the app

Preferences › About › Update channel is Stable unless the user changes it.
`src-tauri/src/update.rs` decides what is offered:

- Stable asks `latest.json` and refuses any prerelease, even from that feed.
- Nightly asks both feeds and takes the newer version, so nightly users also
  get each stable release that passes their build.
- Neither channel installs an older version. A nightly switched to Stable stays
  installed until a newer stable version is out, and the app says so. A nightly
  that was downloaded but not yet installed is dropped. A library may already
  have been opened by the newer build, and the Windows helper refuses
  downgrades. Someone who wants to go back sooner can install the stable
  download by hand.

## Versions and release notes

The version is recorded in `Cargo.toml` (`[workspace.package]`), `package.json`,
and `src-tauri/tauri.conf.json`. `node scripts/sync-version.mjs --version X.Y.Z`
updates these files and workspace crate versions in `Cargo.lock`.
`release-notes.json` contains app-visible notes prefixed with `(New)`,
`(Improved)`, or `(Fixed)`.

Credit community contributions in the note describing their change, for example
`(New) Saved Active Loops engage automatically during playback. Thanks @username.`
Record a verified GitHub username in a `Release-Credit: @username` commit trailer,
including when integrating a contributor's commits on another branch. An explicit
`Release-Note:` trailer can supply the complete credited wording for the fallback
generator. Curated and fallback notes must retain every credit in the release
range; generation fails if one is omitted. Credits travel inside the existing
change strings to the website, updater and release announcements. Do not infer
GitHub handles from names or email addresses.

`pnpm dev` first synchronizes the version from the newest merged `v*` tag.
It can reset an untagged version bump, so review incidental version changes
before committing them. Existing release tags are immutable.

## Validation and release sequence

Same-repository PRs to `dev` and `main` use the `validate-pr` Hatchet workflow.
GitHub sends it signed events. PRs to `dev` run
affected unit suites by default. A manual PR run with `full: true` enables
the other checks selected by the changed paths. Hatchet reports
`Hatchet / Validate` on the exact commit. Fork PRs do not run on the self-hosted
fleet.

The manual release workflow, `rbxport-release`, requires full validation
on the exact release commit, including desktop checks, before it fast-forwards
`main`. See [Testing](testing.md) for local checks and their evidence boundaries.

The deployment script checks that the local `dev` tip is clean and pushed,
and that `main` is its ancestor. It sends that SHA to Hatchet. The release
runner uses Codex to curate notes. To add instructions for one release, run
`npm run deploy -- --notes-instructions "…"` or set `RELEASE_NOTES_INSTRUCTIONS`.

When it starts, the workflow records the version and notes in a
`chore(release): cut X.Y.Z` commit on `dev` and validates that exact commit.
Merges may keep landing on `dev` while it runs. After validation it tags the
release commit (tags are immutable) and fast-forwards `main` to it, leaving
later `dev` commits for the next release. Installer jobs build from that
promoted commit. Validation failure creates no tag; the next release reverts
the untagged cut before choosing its version.

Installers and update feeds are published to R2; the stable workflow does not
create a GitHub Release. Payloads precede the `latest.json` update. When `CDN_BASE_URL`
is configured, publication checks the live feeds' versions and installer URLs.
Only after publication succeeds does it prune old versioned artifacts, keeping
the five newest versions, and announce the notes on Discord.

After publication is verified, a separate task writes
`packaging/nix/pin.json` (the published Linux AppImage's version and SRI hash,
preserving the source-build hashes) and pushes `chore(nix): seed <version>` to
`dev`, so the Nix package ships that release. That pin is the only way a Nix
install updates: the built-in updater is unavailable under Nix (#177).

## macOS installer

One universal app covers Intel and Apple silicon. People download it as an
installer package, and the updater and Homebrew use the same app as
`.app.tar.gz`.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
pnpm tauri build --target universal-apple-darwin --bundles app
app=target/universal-apple-darwin/release/bundle/macos/rbxport.app
scripts/macos-pkg.sh build "$app" rbxport.pkg
scripts/macos-pkg.sh verify rbxport.pkg
```

For a local build without updater credentials, add
`--config '{"bundle":{"createUpdaterArtifacts":false}}'`.

- `minimumSystemVersion` in `src-tauri/tauri.conf.json` is the only place the
  minimum macOS is set. `macos-pkg.sh` copies it from the built app into the
  installer, which refuses older systems. Apple silicon code always targets
  11.0, the first macOS those Macs can run.
- `build` signs with `APPLE_INSTALLER_SIGNING_IDENTITY`, a **Developer ID
  Installer** certificate. The app itself uses Developer ID Application.
  Without the variable the package is unsigned and only good for local use.
- The installer always writes to `/Applications` and asks to quit a running
  copy. It can replace a newer version with an older one.
- Its `postinstall` gives the app to the logged-in user. Otherwise root would
  own it and every in-app update would need an administrator password.
- `darwin-aarch64` and `darwin-x86_64` in the update feeds both name the
  universal files. Keep both keys: installed copies look up their own
  architecture.

Describe High Sierra support as **experimental** until the
[native tests](../plans/older-macos-support.md) pass. Check the app with the
SDK audit before release.

## Homebrew Cask

The macOS installer step also checks the app archive for the Homebrew Cask,
which installs that same file. Updating and submitting the cask is described
in [Homebrew packaging](homebrew.md).

## APT repository

`scripts/publish-apt-repo.sh` republishes the release `.deb` as a signed APT
repository under `apt/` in the download bucket (user steps:
[APT](../user/apt.md)). Add it as the last task in the release workflow, after feed verification
and the Nix pin update. A failure in that task leaves the feed and announcement
available. See the release-owner steps below.

- Layout: `pool/main/r/rbxport/rbxport_<version>_<arch>.deb`,
  `dists/stable/main/binary-<arch>/Packages(.gz)`, and `dists/stable/Release`,
  `InRelease` and `Release.gpg`; the public key is `apt/rbxport.asc`.
- `scripts/apt-repo.mjs` does the work: `add` copies the `.deb` into the pool
  (an existing version with different bytes is refused), `build` keeps the five
  newest versions per architecture and regenerates the indexes, and `sign`
  writes `InRelease` and `Release.gpg` with `gpg`. `Date` comes from the
  release commit time (`SOURCE_DATE_EPOCH`), so the same pool gives
  byte-identical metadata.
- The script downloads the existing pool first. It uploads pool files, then
  `Packages`, then the signed `Release` files, and deletes pool files beyond the
  retention window last. It verifies `InRelease` and `Release.gpg` against the
  exported public key before uploading and, when `CDN_BASE_URL` is set,
  re-fetches the published `InRelease` and the new pool file.
- Inputs are environment variables documented at the top of the script:
  `RELEASE_VERSION`, `BUCKET`, `ENDPOINT`, the `AWS_*` credentials used for the
  feed, optional `DEB` (default `out/rbxport-<version>-linux-x86_64.deb`),
  `APT_SIGNING_KEY` and optional `APT_SIGNING_PASSPHRASE`. The key is imported
  into a temporary `GNUPGHOME` removed on exit and never appears in arguments or
  output. Without `APT_SIGNING_KEY` the script warns and publishes nothing.
- The runner needs `gpg`, `dpkg-deb`, `aws` and `node`.

`scripts/apt-repo.test.mjs` covers the metadata, reproducibility, retention and
signing arguments, and runs the real `apt-get`/`apt-cache` against a disposable
signed `file:` repository to check install, upgrade, older-version pinning and
refusal of unsigned or tampered indexes. It uses only generated fixtures and
skips the signed APT case when `dpkg-deb`, `apt-get`, or `gpg` is missing.

Release-owner steps before the first publication (not done by automation):
create a dedicated signing key offline; store its armored secret as
`APT_SIGNING_KEY` (and `APT_SIGNING_PASSPHRASE` if protected) in the release
runner's protected environment; publish the key fingerprint; add a final task to
`rbxport-release` that runs the script with the release's version,
`.deb`, bucket and credentials and the two secrets; make sure the worker has
the tools above; and confirm `apt/` is served at `download.rbxport.com`.
Rotating the key means publishing the new public key and re-running a release;
users replace `/etc/apt/keyrings/rbxport.asc`.

## Linux AppImage GTK hook

The AppImage's AppRun hook exports `GTK_THEME=Adwaita:light` or
`Adwaita:dark`, and that alone decides whether the native menu bar is light or
dark. The hook comes from linuxdeploy-plugin-gtk, which `@tauri-apps/cli` 2.11
downloads once per host and then keeps. The Linux build therefore runs
`node scripts/appimage-gtk-hook.mjs install` to put the pinned copy in
`packaging/appimage/` there, then `verify` checks the built AppImage carries
its hook (#448). That copy reads the desktop's color-scheme preference from the
settings portal. Change the hook only in that file, and keep
`scripts/appimage-gtk-hook.test.mjs` passing. CLI 2.12 and later embed their
own copy and overwrite this one on every build, so `verify` fails after that
upgrade: check the embedded hook's theme handling, then remove the pin.

## Linux WebKitGTK baseline

The AppImage bundles the WebKitGTK of the build host (`libwebkit2gtk-4.1-dev`,
installed by `.github/actions/setup-builder`); the deb depends on the user's
own. Releases before 2.54 can crash at exit (#566). `setup-builder` reports the
build host's version and only warns, because a failure after the tag is cut
leaves a half-published release. Moving the build host to 2.54+ (a newer image
or a WebKitGTK build) is a runner change outside this repository, and a newer
base raises the AppImage's glibc floor; do both deliberately, then make the
check fail.

## Microsoft Store

After R2 publication and verification, the release workflow submits the verified MSIX to
Microsoft Partner Center in parallel with the Nix pin update. The release
runner uses the Microsoft Store Developer CLI to submit the package for
certification and query its status. Certification is asynchronous.

## Operation and verification

Read `node scripts/deploy.mjs --help` for supported inputs. `--build-only` builds
and signs every installer without publishing or changing a branch or tag.
`SKIP_VERSION_BUMP=true` reuses the current tagged version.

Report local checks, CI, public-download verification, and Store certification
separately. A workflow dispatch is the start of a release; confirm the exact
published version and downloads before reporting completion.

Production frontend builds obfuscate app JavaScript and omit source maps.
Development builds remain readable. Obfuscation provides no protection for
secrets; keep credentials out of the frontend.

## Linux AppImage blank window

The AppImage bundles the build host's `libwayland-client`. On rolling-release
distributions the host's Mesa needs its own copy, and WebKitGTK shows a blank
window with `Could not create default EGL display: EGL_BAD_PARAMETER` (#337).
`src-tauri/src/appimage_wayland.rs` re-executes the app once with the host's
`libwayland-client` in `LD_PRELOAD` on any AppImage launch (Wayland, KDE and
Xorg/i3 all reported, #337) and sets `DESKTOPINTEGRATION=1` (a reporter found
mouse and focus broken without it), keeping any value the user already set.
Set `RBXPORT_WAYLAND_PRELOAD=1` to skip it.
