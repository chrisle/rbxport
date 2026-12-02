# Test tiers

Which checks run, and when. [Testing](testing.md) says what each check proves;
this page says who runs it so the same work is not repeated and no check is
left to chance.

The tiers are defined in `scripts/ci/test-tiers.mjs`. A test
(`scripts/ci/test-tiers.test.mjs`) fails when a validation lane in
`scripts/ci/validation-plan.mjs` cannot be reached, never runs in full, or is
missing from this page.

## Tiers

| Tier | Status | Trigger | Runs |
| --- | --- | --- | --- |
| `local` | active | While working, by a person or an agent | Scoped commands only: `cargo test -p <crate> [filter]`, `pnpm vitest run <paths>`, one `pnpm e2e <spec>`. |
| `pull-request` | active | Each push to a pull request. A newer push cancels the older run. | Affected unit suites by default for PRs to `dev`. Broader validation runs the other lanes selected by the path plan. |
| `integration` | planned | Push to `dev`; only the latest tip runs | Full Rust workspace and full frontend on Linux. Catches two pull requests that are green alone and broken together. |
| `nightly` | planned | Scheduled, only when `dev` changed since the last green run | The cross-platform lanes: Windows, Intel macOS, Linux window. |
| `release` | active | The Release workflow | Every lane, plus packaging, signing and installer checks. |

Only `active` tiers count as coverage. Until `integration` exists, the first
full run of a `dev` tip is the release, so a bad merge can wait that long to
be found.

Hardware, firmware and private suites (`rbxport-private`) are manual in every
tier. See [Testing](testing.md#private-suites).

## Lanes

Each lane is one output of the path plan. PRs to `dev` default to selected
Rust, frontend and script unit suites. Edits to mapped application modules
run their named unit tests and direct consumer tests. The runner verifies
that every selected scope executed a unit test. Shared or unmapped changes
use the changed packages, their production and build dependents, and packages
that directly use a changed package as a test dependency with
`cargo test --lib --bins`. Shared Cargo configuration selects the workspace.
Frontend and Rust unit selection use the PR base.
A manual run with `unit_only: false` enables the other selected lanes.
The release tier runs all lanes before promotion to `main`.

| Lane | Check |
| --- | --- |
| `frontend_lint` | `pnpm lint` |
| `frontend_typecheck` | TypeScript type check |
| `frontend_build` | `pnpm build` |
| `frontend_unit` | `pnpm test` |
| `frontend_e2e` | `pnpm e2e` |
| `frontend_budget` | `pnpm budget` |
| `scripts` | `node --test` for `scripts/` and workflow linting |
| `rust` | Clippy and `cargo test` on Linux |
| `windows_rust` | The Rust checks on Windows |
| `windows_file_drop` | Dropping files from Explorer on Windows |
| `linux_window` | The app window on Linux |
| `macos_intel` | The Intel macOS build |
| `nix_source` | The source-built Nix package on Linux |

## Rules

- **Do not repeat a tier.** An agent or person working a change runs `local`
  checks. The pull request runs `pull-request`. Nobody re-runs the whole
  workspace by hand to confirm what CI is about to run, except for a change
  CI cannot see (a fixture, a hardware path, a private suite).
- **A new lane is a decision.** Add it to `validationKeys`, give it a path in
  the plan, run it in the `release` tier, and list it above. The test fails
  until all four are done.
- **Promotion requires validation.** The release flow runs the full suite on
  the exact release commit before advancing `main`.
- **A superseded run is wasted work.** The pull-request workflow cancels the
  older run for the same pull request when a new push arrives. A force-push or
  rebase therefore costs one run, not two.

## Not built yet

These are agreed but not implemented. Each is its own change.

1. **`integration` on push to `dev`**, debounced so only the latest tip runs.
   This adds runner load, so it waits for the disk and caching work.
2. **`nightly`**, gated on `dev` having changed.
3. **Releases that reuse a recorded pass** for the same source tree.
4. **One compile for Clippy, its autofix and the tests.** Today the autofix
   job, the Clippy step and the test step each build the workspace cold on
   separate ephemeral runners.
5. **Clippy and tests as parallel jobs.**
6. **A compile cache that survives the ephemeral runners** (`sccache` with a
   size cap), once the shared `rust-cache` key has been measured.

CI builds without debug info (`CARGO_PROFILE_DEV_DEBUG=0`), and `cargo test`
skips examples because Clippy already checks them. Both exist to keep six
concurrent jobs inside one runner disk.
