# GitHub Actions and Hatchet

Hatchet runs RBXport PR validation and releases.

- `validate-pr` receives signed PR events from GitHub and reports
  `Hatchet / Validate` on the exact commit.
  Fast-forwarding `dev` requires an explicitly reviewed SHA.
- `rbxport-release` is the manual release workflow. On a clean, pushed
  `dev` checkout, `npm run deploy` submits the current SHA to it, using the
  Hatchet CLI's `development` profile. See [Releases](../../docs/development/releases.md).
- `rbxport-release-nightly` will publish the nightly channel
  (`npm run deploy -- --channel nightly`). It is not set up yet; see
  [Channels](../../docs/development/releases.md#channels).

- `rbxport-nix-update` refreshes the flake lock and source-build
  hashes at 06:00 UTC on the first day of each month. It smoke-tests the pinned
  package before pushing any changes to `dev`. The release workflow separately
  smoke-tests the new AppImage and updates the published pin.

- `scripts/publish-apt-repo.sh` is the release flow's final task that publishes
  the signed APT repository; see [Releases](../../docs/development/releases.md#apt-repository).

The remaining GitHub Actions workflows handle issue labels and event-driven
support sync.
