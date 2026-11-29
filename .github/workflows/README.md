# GitHub Actions and Kestra

Kestra runs RBXport PR validation and releases.

- `projects.rbxport.validate_pr` receives signed PR events through the shared
  receiver and reports `Kestra / Validate` on the exact GitHub commit.
  Fast-forwarding `dev` requires an explicitly reviewed SHA.
- `projects.rbxport.release` is the manual release flow. On a clean, pushed
  `dev` checkout, `npm run deploy` submits the current SHA to this flow.
  Set `KESTRACTL_HOST` to the RBXport Kestra instance and configure its
  authentication in `kestractl`. See [Releases](../../docs/development/releases.md).

The remaining GitHub Actions workflows handle issue labels, event-driven
support sync, and the scheduled refresh of Nix dependency locks and source-build
hashes. Kestra handles release-time Nix smoke checks and AppImage pin updates.
