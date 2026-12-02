import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { affectedRustPackages } from "./affected-rust-packages.mjs";

// These are Linux libtest paths. Include tests at direct call sites whose
// module path differs from the changed source file.
const appUnitScopes = new Map([
  ["src-tauri/src/analysis.rs", [
    "analysis::tests::",
    "analysis_pipeline::tests::",
    "device_library::tests::loose_wav_",
    "device_library::tests::owned_loose_preview_registration_is_repaired_without_changing_files",
    "file_journal::tests::",
  ]],
  ["src-tauri/src/device_library.rs", [
    "device_library::",
    "commands::tests::database_io_errors_keep_the_existing_sync_classification",
    "commands::tests::publication_recovery_keeps_media_failure_and_recovery_details",
    "device_settings::tests::",
    "grid::tests::device::",
    "protocol::tests::a_link_on_a_stick_does_not_serve_the_file_it_points_to",
    "usb_import::tests::legacy_dat_grid_only_",
  ]],
  ["src-tauri/src/usb_import.rs", [
    "usb_import::",
    "file_journal::tests::",
  ]],
  ["src-tauri/src/link.rs", ["link::"]],
  ["src-tauri/src/menu.rs", ["menu::tests::"]],
]);

function linkUnitPlan(changes, affectedPackages) {
  const sourceChanges = changes.filter(({ path }) => !isCompanionPath(path));
  const previewSources = ["crates/rbl-link/src/blobs.rs", "crates/rbl-link/src/catalog.rs"];
  // The desktop LINK bridge consumes preview data, and app state uses the catalog's Played type.
  // A new downstream package or a wider edit needs the default package plan.
  if (affectedPackages?.join(",") === "rbl-link,rbxport" && sourceChanges.length > 0
      && sourceChanges.every(({ status, path }) => status === "M" && previewSources.includes(path))) {
    return { passes: [
      { packages: ["rbl-link"] },
      { scopes: [...appUnitScopes.get("src-tauri/src/link.rs"), "state::played_tests::"] },
    ] };
  }

  const packages = new Set();
  const integrationFixtures = new Set();
  let linkBridgeChanged = false;
  for (const { status, path } of changes) {
    if (isCompanionPath(path)) continue;
    if (path === "src-tauri/src/link.rs" && status === "M") {
      linkBridgeChanged = true;
      continue;
    }
    if (status !== "A" && status !== "M") return null;
    if (path === "crates/rbl-db/src/details.rs" && status === "M") {
      packages.add("rbl-db");
      continue;
    }
    const owner = path.match(/^crates\/(rbl-dbserver|rbl-link)\/(src|tests)\/.+\.rs$/);
    if (!owner) return null;
    const [, name, directory] = owner;
    if (directory === "tests") integrationFixtures.add(name);
    else packages.add(name);
  }
  if (!linkBridgeChanged || ![...packages].some(pkg => pkg !== "rbl-db")) return null;
  // Only treat integration fixtures as companions to a source change in
  // their own crate. Integration tests themselves run in the full lane.
  if ([...integrationFixtures].some(name => !packages.has(name))) return null;

  // Run the owning crate units without the generic reverse-dependency
  // expansion. The bridge builds with both protocol crates and exercises
  // the shared database reader through its LINK call sites.
  packages.add("rbl-dbserver");
  packages.add("rbl-link");
  return { passes: [
    { packages: [...packages].sort() },
    { scopes: appUnitScopes.get("src-tauri/src/link.rs") },
  ] };
}

function usbExportUnitPlan(changes) {
  const sourcePaths = changes.filter(({ path }) => !isCompanionPath(path));
  const exporterFiles = ["crates/rbl-export/src/lib.rs", "crates/rbl-export/src/reconcile.rs"];
  const metadataFile = "crates/rbl-db/src/export_info.rs";
  const commandsFile = "src-tauri/src/commands.rs";
  const supportedFiles = [...exporterFiles, metadataFile, commandsFile];
  const hasPath = path => sourcePaths.some(change => change.path === path);
  const hasExportMetadata = hasPath(metadataFile);
  // A mixed edit only qualifies when it changes both sides of the device
  // export call. Unknown modules, manifests, deletes and moves use the
  // normal affected-package plan.
  if (!exporterFiles.some(hasPath) || hasExportMetadata !== hasPath(commandsFile)
      || sourcePaths.some(({ status, path }) => status !== "M" || !supportedFiles.includes(path))) return null;

  const packages = hasExportMetadata ? ["rbl-db", "rbl-devices", "rbl-export"] : ["rbl-devices", "rbl-export"];
  return { passes: [
    { packages },
    { scopes: [
      "analysis::tests::analysing_a_fixture_track_writes_its_files_and_registers_them",
      "analysis::tests::usb_source_",
      "commands::tests::",
      "device_library::",
      "device_settings::tests::",
      "grid::tests::device::",
      "usb_import::",
    ] },
  ] };
}

function isCompanionPath(path) {
  return /^(README|CONTRIBUTING)\.md$/.test(path)
    || /^docs\/.+\.md$/.test(path)
    || /^src\/.+\.(tsx?|css|json|svg)$/.test(path)
    || /^public\/locales\/.+\.json$/.test(path);
}

export function readNameStatus(input) {
  if (!input) return [];
  const fields = input.split("\0");
  if (fields.pop() !== "" || fields.length % 2 !== 0) {
    throw new Error("Expected NUL-terminated git diff --name-status --no-renames -z output");
  }
  const changes = [];
  for (let index = 0; index < fields.length; index += 2) {
    const [status, path] = fields.slice(index, index + 2);
    if (!/^[ADMTUXB]$/.test(status) || !path) {
      throw new Error("Unexpected changed-file record from git diff");
    }
    changes.push({ status, path });
  }
  return changes;
}

export function rustUnitPlan(metadata, changes) {
  const scopes = new Set();
  const packages = affectedRustPackages(metadata, changes.map(({ path }) => path), { unitOnly: true });
  const focused = linkUnitPlan(changes, packages) ?? usbExportUnitPlan(changes);
  if (focused && focused.passes[0].packages.every(pkg => packages?.includes(pkg))) return focused;
  if (packages?.length === 1 && packages[0] === "rbxport") {
    for (const { status, path } of changes) {
      if (isCompanionPath(path)) continue;
      const mapped = status === "M" && appUnitScopes.get(path);
      if (!mapped) return { packages };
      for (const scope of mapped) scopes.add(scope);
    }
  }
  return scopes.size > 0 ? { scopes: [...scopes].sort() } : { packages };
}

function cargoUnitArguments(plan) {
  const args = ["test", "--locked"];
  if (plan.scopes) {
    return [...args, "-p", "rbxport", "--lib", "--", "--format", "pretty", "--color", "never", ...plan.scopes];
  }
  const packages = plan.packages ? plan.packages.flatMap(pkg => ["-p", pkg]) : ["--workspace"];
  return [...args, ...packages, "--lib", "--bins"];
}

export function cargoUnitPasses(plan) {
  return (plan.passes ?? [plan]).map(pass => ({
    args: cargoUnitArguments(pass),
    plan: pass,
  }));
}

export function missingTestScopes(scopes, stdout) {
  // libtest also returns success for zero matches, or when all matches were
  // ignored. Count only successful test lines from the actual focused run.
  const executed = Array.from(stdout.matchAll(/^test (\S+) \.\.\. ok(?:\s+<[^>]+>)?\r?$/gm), match => match[1]);
  return scopes.filter(scope => !executed.some(name => name.startsWith(scope)));
}

async function main() {
  const [metadataPath, option, ...extra] = process.argv.slice(2);
  if (!metadataPath || (option !== undefined && option !== "--plan") || extra.length > 0) {
    throw new Error("usage: run-affected-rust-units.mjs <cargo-metadata.json> [--plan]");
  }
  const metadata = JSON.parse(readFileSync(metadataPath, "utf8"));
  const plan = rustUnitPlan(metadata, readNameStatus(readFileSync(0, "utf8")));
  if (option === "--plan") {
    console.log(JSON.stringify(plan));
    return;
  }
  for (const pass of cargoUnitPasses(plan)) {
    if (!(await runUnits(pass))) return;
  }
}

async function runUnits({ args, plan }) {
  console.log(plan.scopes
    ? `Rust unit test scopes: ${plan.scopes.join(", ")}`
    : `Rust unit test packages: ${plan.packages?.join(", ") ?? "workspace"}`);
  const child = spawn("cargo", args, {
    stdio: ["ignore", plan.scopes ? "pipe" : "inherit", "inherit"],
  });
  const testLines = [];
  if (child.stdout) {
    createInterface({ input: child.stdout }).on("line", line => {
      console.log(line);
      if (line.startsWith("test ")) testLines.push(line);
    });
  }
  const status = await new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", resolve);
  });
  if (status !== 0) {
    process.exitCode = status ?? 1;
    return false;
  }
  const missing = plan.scopes ? missingTestScopes(plan.scopes, testLines.join("\n")) : [];
  if (missing.length > 0) {
    console.error(`No Rust unit tests passed for required scopes: ${missing.join(", ")}`);
    process.exitCode = 1;
  }
  return missing.length === 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) await main();
