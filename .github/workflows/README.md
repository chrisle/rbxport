# GitHub Actions layout

The entry-point workflows describe orchestration. Reusable workflows and local
composite actions own implementation details.

Pull requests use a focused validation profile selected from changed paths.
Manual full validation and the release workflow keep every input at its default
and therefore run the exhaustive cross-platform, browser, budget, MSRV, and
workspace test gates before deployment.

## Kestra migration

| Deprecated GitHub Actions workflows | Kestra replacement |
| --- | --- |
| `ci.yml`, `validation.yml`, and `validate-*.yml` | `projects.rbxport.validate_pr` |
| `release.yml`, `build-installer.yml`, `release-publish.yml`, and `release-store.yml` | `projects.rbxport.release` |

GitHub pull-request events enter Kestra through the signed shared webhook
receiver. Kestra reports `Kestra / Validate` on the exact commit. A webhook
run validates and reports the result. Fast-forwarding `dev` requires an
explicitly reviewed SHA supplied to Kestra.

To release, start `projects.rbxport.release` manually with `publish_release=true`
and the current `dev` SHA. From a clean checkout of the pushed `dev` tip,
`npm run deploy` starts the same flow using `kestractl`. Set `KESTRACTL_HOST`
to the RBXport Kestra instance and configure its authentication in `kestractl`.

The standalone Nix packaging and scheduled Nix updates, issue labeling,
event-driven support sync, and the private Triode release are outside this
migration. In particular, the Nix smoke and pin steps in the Kestra release
cover the published RBXport build.

## Entry points

- `ci.yml` uses `scripts/ci/validation-plan.mjs` to classify changed files,
  applies deterministic fixes, and requests only the relevant validation lanes.
  After successful validation, ready same-repository PRs targeting `dev` are
  automatically fast-forwarded into `dev`. The PR head must still equal the validated SHA,
  and the current `dev` must be an ancestor of that head. Conflicts, changed heads,
  and divergent bases require a rebase and fresh checks. This also permits stacked
  PRs whose tested head includes earlier PRs. Concurrent divergent pushes are
  refused atomically. Drafts, fork PRs, manual
  validation runs, and PRs targeting `main` are excluded.
- `release.yml` resolves and records a version, validates it, promotes `main`,
  builds installers, publishes them, and requests Store submission.
- `label-issue-platform.yml` labels incoming issues independently of delivery.
- `support-sync.yml` projects verified issue work state to linked Discord
  support threads on GitHub events, with an hourly recovery pass.

## Reusable validation workflows

- `validation.yml` coordinates the aggregate validation gate.
- `validate-rust.yml` runs current-toolchain tests and the MSRV check.
- `validate-windows.yml` checks Windows-native compilation and file paths.
- `validate-linux.yml` proves the Tauri shell opens a native Linux window.
- `validate-macos.yml` proves the Intel build launches through Rosetta and runs
  31 real Apple Silicon desktop scenarios, including native Finder drag/drop,
  against a disposable SQLCipher fixture (`pnpm desktop:test`). The desktop
  scenarios run only when the release workflow explicitly enables
  `validate_desktop`, before packaging and publication; PR checks and manual
  validation do not run them.
- `validate-frontend.yml` independently selects lint, build, unit, browser, and
  bundle-budget checks.
- `validate-scripts.yml` runs the dependency-free Node script tests.

On pull requests, Rust test and Clippy selection is narrowed by
`scripts/ci/affected-rust-packages.mjs` to changed workspace crates and their
reverse dependents. Deploy validation runs workspace-wide Clippy, tests, and
MSRV checks.

## Reusable release workflows

- `build-installer.yml` coordinates one platform package.
- `release-publish.yml` publishes and verifies the R2 feed, prunes old payloads,
  and announces the release.
- `release-store.yml` verifies and submits the MSIX to Partner Center.

Installer implementation is further divided under `.github/actions/` into
builder setup, signing setup, packaging, verification, and cleanup. Keep
platform-specific commands in those actions so the release state machine stays
readable and every cleanup path remains explicit.
