# GitHub Actions and Kestra

Kestra runs RBXport PR validation and releases.

- `projects.rbxport.validate_pr` receives signed PR events through the shared
  receiver and reports `Kestra / Validate` on the exact GitHub commit.
  Fast-forwarding `dev` requires an explicitly reviewed SHA.
- `projects.rbxport.release` is the manual release flow. On a clean, pushed
  `dev` checkout, `npm run deploy` submits the current SHA to this flow.
  Set `KESTRACTL_HOST` to the RBXport Kestra instance and configure its
  authentication in `kestractl`. See [Releases](../../docs/development/releases.md).

- `projects.rbxport.nix_update` refreshes the flake lock and source-build
  hashes at 06:00 UTC on the first day of each month. It smoke-tests the pinned
  package before pushing any changes to `dev`. The release flow separately
  smoke-tests the new AppImage and updates the published pin.

- `scripts/publish-apt-repo.sh` is the release flow's final task that publishes
  the signed APT repository; see [Releases](../../docs/development/releases.md#apt-repository).

The remaining GitHub Actions workflows handle issue labels and event-driven
support sync.
