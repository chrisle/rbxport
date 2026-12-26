# Homebrew packaging

[Documentation](../README.md) · [Releases](releases.md) · [User guide](../user/homebrew.md)

RBXport is distributed on macOS through a Homebrew Cask (#789). The cask
installs the DMGs the release workflow already built, signed and notarized:
`https://download.rbxport.com/rbxport-<version>-darwin-<aarch64|x86_64>.dmg`.
It never builds or re-signs the app, and nothing in it relaxes the signing or
notarization steps in `.github/actions/verify-installer`.

## Files

- `scripts/homebrew-cask.mjs`: generates and verifies the cask.
- `packaging/homebrew/Casks/rbxport.rb`: the generated cask for the latest
  published version. Do not hand-edit it; `check` rejects edits.
- `scripts/homebrew-cask.test.mjs`: focused tests
  (`node --test scripts/homebrew-cask.test.mjs`).

Published versions through 1.14.1 require Big Sur on both architectures.
For subsequent releases, the generator scopes Big Sur to ARM. Homebrew
disables the High Sierra version symbol, so the Intel app enforces 10.13.6
via its plist. Verify the packaged app before updating the cask. High
Sierra users should download the Intel DMG directly.

The cask pins one version with per-architecture SHA-256 values, installs
`rbxport.app` (bundle identifier `com.rbxport.app`), quits
the app on uninstall, and has a `livecheck` on `latest.json`. `zap` removes
only caches, preferences, saved window state and
`~/Library/Application Support/rbxport/logs`. The rest of that folder
(backups, grid edits) and every rekordbox library are user data and are never
listed.

## Release workflow integration

The macOS `verify-installer` step runs, on the DMGs it just verified:

```sh
node scripts/homebrew-cask.mjs check
node scripts/homebrew-cask.mjs verify-dmg out/rbxport-<version>-darwin-<arch>.dmg --version <version>
```

`verify-dmg` fails if a DMG is not named exactly as the cask URL expects or
is not the release version, and records its SHA-256 in the job summary.

## Updating the cask after a release

Only after publication is verified (installers and `latest.json` live):

```sh
node scripts/homebrew-cask.mjs generate --version X.Y.Z --download \
  --out packaging/homebrew/Casks/rbxport.rb
node scripts/homebrew-cask.mjs check --remote
```

`--dmg-dir DIR` computes the checksums from local release DMGs instead, and
`--arm-sha`/`--intel-sha` accept them directly. `check --remote` downloads
the published DMGs and compares checksums. Commit the cask with
`chore(homebrew): X.Y.Z`. Wiring this into the post-publication release tasks
(as the Nix pin is) is a release-owner follow-up outside this repository.

## External submission (release owner)

Not done by the dev implementation PR. After merge and the next verified
release:

1. Regenerate the cask for the published version (above) and run
   `brew audit --cask --new --online ./packaging/homebrew/Casks/rbxport.rb`,
   `brew style --cask` on it, and `brew install --cask` /
   `brew uninstall --cask --zap` on a clean Mac. Confirm the installed app
   passes `spctl --assess --type execute -vv /Applications/rbxport.app` and
   `xcrun stapler validate`.
2. Submit it to `Homebrew/homebrew-cask` as `Casks/r/rbxport.rb`, or host a
   tap (`chrisle/homebrew-rbxport`) if Homebrew declines (notability
   thresholds may apply to a new cask).
3. Subsequent releases are bumped by Homebrew's autobump or
   `brew bump-cask-pr` using the `livecheck`.
4. Announce `brew install --cask rbxport` only once accepted.

## Validation status of this change

Verified: generator and cask unit tests, Ruby syntax (`ruby -c`), published
1.11.0 checksums matching the live DMGs. Not verified in the authoring
environment: `brew audit`/`brew style` (Homebrew could not run there),
`brew install`, and Gatekeeper assessment of the installed app. These remain
release-owner steps above.
