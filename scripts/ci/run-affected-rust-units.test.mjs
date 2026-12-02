import assert from "node:assert/strict";
import test from "node:test";
import {
  cargoUnitPasses,
  missingTestScopes,
  readNameStatus,
  rustUnitPlan,
} from "./run-affected-rust-units.mjs";

const metadata = {
  workspace_root: "/repo",
  workspace_members: ["app", "core", "unrelated"],
  packages: [
    {
      id: "app",
      name: "rbxport",
      manifest_path: "/repo/src-tauri/Cargo.toml",
      dependencies: [{ name: "rbl-core" }],
    },
    {
      id: "core",
      name: "rbl-core",
      manifest_path: "/repo/crates/rbl-core/Cargo.toml",
      dependencies: [],
    },
    {
      id: "unrelated",
      name: "rbl-audio",
      manifest_path: "/repo/crates/rbl-audio/Cargo.toml",
      dependencies: [],
    },
  ],
};

const analysis = "src-tauri/src/analysis.rs";
const deviceLibrary = "src-tauri/src/device_library.rs";
const usbImport = "src-tauri/src/usb_import.rs";
const linkBridge = "src-tauri/src/link.rs";
const nativeMenu = "src-tauri/src/menu.rs";
const plan = (...paths) => rustUnitPlan(metadata, paths.map(path => ({ status: "M", path })));
const commands = plan => cargoUnitPasses(plan).map(pass => pass.args);

test("only known app modules narrow Rust unit tests, including direct consumers", () => {
  const analysisPlan = plan(analysis, "src/views/analysis/AnalysisDialog.tsx", "docs/development/analysis.md");
  assert.deepEqual(analysisPlan.scopes, [
    "analysis::tests::",
    "analysis_pipeline::tests::",
    "device_library::tests::loose_wav_",
    "device_library::tests::owned_loose_preview_registration_is_repaired_without_changing_files",
    "file_journal::tests::",
  ]);
  assert.ok(plan(deviceLibrary).scopes.includes("grid::tests::device::"));
  assert.ok(plan(deviceLibrary).scopes.includes("usb_import::tests::legacy_dat_grid_only_"));
  assert.deepEqual(plan(usbImport).scopes, ["file_journal::tests::", "usb_import::"]);
  assert.deepEqual(plan(nativeMenu, "src/views/browser/TrackTable.tsx"), { scopes: ["menu::tests::"] });
});

test("one libtest invocation selects the union of affected scopes", () => {
  const focused = plan(analysis, usbImport);
  assert.equal(focused.scopes.filter(scope => scope === "file_journal::tests::").length, 1);
  assert.deepEqual(commands(focused), [[
    "test", "--locked", "-p", "rbxport", "--lib", "--",
    "--format", "pretty", "--color", "never", ...focused.scopes,
  ]]);
});

test("unlisted, moved, newly added, and removed app paths keep package units", () => {
  assert.deepEqual(plan(analysis, "src-tauri/src/state.rs"), { packages: ["rbxport"] });
  assert.deepEqual(plan(analysis, "src-tauri/build.rs"), { packages: ["rbxport"] });
  assert.deepEqual(plan(analysis, "scripts/ci/run-affected-rust-units.mjs"), { packages: ["rbxport"] });
  for (const status of ["D", "A", "T"]) {
    assert.deepEqual(rustUnitPlan(metadata, [{ status, path: analysis }]), { packages: ["rbxport"] });
  }
  assert.deepEqual(commands(plan(analysis, "src-tauri/src/state.rs")), [[
    "test", "--locked", "-p", "rbxport", "--lib", "--bins",
  ]]);
});

test("shared Rust and workspace changes retain the existing broad fallback", () => {
  assert.deepEqual(plan(analysis, "crates/rbl-core/src/durable.rs"), { packages: ["rbl-core", "rbxport"] });
  assert.deepEqual(plan(analysis, "Cargo.lock"), { packages: null });
  assert.deepEqual(plan(), { packages: null });
  assert.deepEqual(commands(plan(analysis, "Cargo.lock")), [[
    "test", "--locked", "--workspace", "--lib", "--bins",
  ]]);
});

test("LINK bridge and protocol changes run the owning crate units and desktop LINK units", () => {
  const linkMetadata = structuredClone(metadata);
  for (const [name, dependencies] of [
    ["rbl-db", []],
    ["rbl-dbserver", []],
    ["rbl-link", ["rbl-db", "rbl-dbserver"]],
    ["rbl-export", ["rbl-db"]],
  ]) {
    linkMetadata.workspace_members.push(name);
    linkMetadata.packages.push({
      id: name, name, manifest_path: `/repo/crates/${name}/Cargo.toml`,
      dependencies: dependencies.map(name => ({ name })),
    });
  }
  linkMetadata.packages[0].dependencies.push({ name: "rbl-link" }, { name: "rbl-export" });
  const changes = [
    { status: "M", path: "crates/rbl-db/src/details.rs" },
    { status: "A", path: "crates/rbl-dbserver/src/legacy_cues.rs" },
    { status: "M", path: "crates/rbl-dbserver/tests/session.rs" },
    { status: "M", path: "crates/rbl-link/src/catalog.rs" },
    { status: "M", path: "docs/reference/link-testing.md" },
    { status: "M", path: linkBridge },
  ];
  const focused = rustUnitPlan(linkMetadata, changes);
  assert.deepEqual(focused, { passes: [
    { packages: ["rbl-db", "rbl-dbserver", "rbl-link"] },
    { scopes: ["link::"] },
  ] });
  const previewChanges = [
    { status: "M", path: "crates/rbl-link/src/blobs.rs" },
    { status: "M", path: "crates/rbl-link/src/catalog.rs" },
  ];
  const preview = rustUnitPlan(linkMetadata, previewChanges);
  assert.deepEqual(commands(preview), [
    ["test", "--locked", "-p", "rbl-link", "--lib", "--bins"],
    ["test", "--locked", "-p", "rbxport", "--lib", "--", "--format", "pretty", "--color", "never", "link::", "state::played_tests::"],
  ]);
  assert.deepEqual(rustUnitPlan(linkMetadata, [
    ...previewChanges, { status: "M", path: "crates/rbl-link/src/peer.rs" },
  ]), { packages: ["rbl-link", "rbxport"] });
  const addedConsumer = structuredClone(linkMetadata);
  addedConsumer.packages.find(pkg => pkg.name === "rbl-export").dependencies.push({ name: "rbl-link" });
  assert.deepEqual(rustUnitPlan(addedConsumer, previewChanges), { packages: ["rbl-export", "rbl-link", "rbxport"] });
  assert.deepEqual(commands(focused), [
    ["test", "--locked", "-p", "rbl-db", "-p", "rbl-dbserver", "-p", "rbl-link", "--lib", "--bins"],
    ["test", "--locked", "-p", "rbxport", "--lib", "--", "--format", "pretty", "--color", "never", "link::"],
  ]);
  const mixed = [...changes, { status: "M", path: deviceLibrary }];
  assert.deepEqual(rustUnitPlan(linkMetadata, mixed), {
    packages: ["rbl-db", "rbl-dbserver", "rbl-export", "rbl-link", "rbxport"],
  });
  assert.deepEqual(rustUnitPlan(linkMetadata, [...changes, { status: "M", path: "Cargo.lock" }]), {
    packages: null,
  });
  const withoutMatchingSource = changes.filter(change => change.path !== "crates/rbl-dbserver/src/legacy_cues.rs");
  assert.deepEqual(rustUnitPlan(linkMetadata, withoutMatchingSource), rustUnitPlan(linkMetadata, mixed));
  for (const status of ["A", "D", "T"]) {
    const bridgeChanged = changes.map(change => change.path === linkBridge ? { status, path: linkBridge } : change);
    assert.deepEqual(rustUnitPlan(linkMetadata, bridgeChanged), rustUnitPlan(linkMetadata, mixed));
  }
});

test("USB exporter changes run their database, device, and app caller units", () => {
  const usbMetadata = structuredClone(metadata);
  for (const [name, dependencies] of [
    ["rbl-db", []],
    ["rbl-export", []],
    ["rbl-devices", ["rbl-export"]],
    ["rbl-link", ["rbl-db"]],
  ]) {
    usbMetadata.workspace_members.push(name);
    usbMetadata.packages.push({
      id: name, name, manifest_path: `/repo/crates/${name}/Cargo.toml`,
      dependencies: dependencies.map(name => ({ name })),
    });
  }
  usbMetadata.packages[0].dependencies.push({ name: "rbl-db" }, { name: "rbl-devices" });
  const exporter = { status: "M", path: "crates/rbl-export/src/lib.rs" };
  const reconcile = { status: "M", path: "crates/rbl-export/src/reconcile.rs" };
  const metadataRead = { status: "M", path: "crates/rbl-db/src/export_info.rs" };
  const app = { status: "M", path: "src-tauri/src/commands.rs" };
  const preview = { status: "M", path: "src/views/browser/WaveformPreview.tsx" };
  const scoped = [
    "analysis::tests::analysing_a_fixture_track_writes_its_files_and_registers_them", "analysis::tests::usb_source_",
    "commands::tests::", "device_library::",
    "device_settings::tests::", "grid::tests::device::", "usb_import::",
  ];
  const owning = ["rbl-devices", "rbl-export"];
  const relatedChanges = [exporter, reconcile, metadataRead, app, preview];
  assert.deepEqual(rustUnitPlan(usbMetadata, [exporter]), { passes: [
    { packages: owning }, { scopes: scoped },
  ] });
  const combined = rustUnitPlan(usbMetadata, relatedChanges);
  assert.deepEqual(combined, { passes: [
    { packages: ["rbl-db", ...owning] }, { scopes: scoped },
  ] });
  assert.deepEqual(commands(combined), [
    ["test", "--locked", "-p", "rbl-db", "-p", "rbl-devices", "-p", "rbl-export", "--lib", "--bins"],
    ["test", "--locked", "-p", "rbxport", "--lib", "--", "--format", "pretty", "--color", "never", ...scoped],
  ]);
  assert.deepEqual(rustUnitPlan(usbMetadata, [exporter, metadataRead]), {
    packages: ["rbl-db", ...owning, "rbl-link", "rbxport"],
  });
  assert.deepEqual(rustUnitPlan(usbMetadata, [...relatedChanges, { status: "M", path: "Cargo.lock" }]), {
    packages: null,
  });
  assert.deepEqual(rustUnitPlan(usbMetadata, [...relatedChanges, { status: "M", path: "src-tauri/src/state.rs" }]), {
    packages: ["rbl-db", ...owning, "rbl-link", "rbxport"],
  });
  assert.deepEqual(rustUnitPlan(usbMetadata, [{ ...exporter, status: "D" }]), {
    packages: [...owning, "rbxport"],
  });
});

test("NUL-delimited name status preserves paths and rejects ambiguous records", () => {
  assert.deepEqual(readNameStatus("M\0src-tauri/src/analysis.rs\0D\0path with spaces\nnext.rs\0"), [
    { status: "M", path: analysis },
    { status: "D", path: "path with spaces\nnext.rs" },
  ]);
  assert.deepEqual(readNameStatus(""), []);
  assert.throws(() => readNameStatus("M\0foo.rs"), /NUL-terminated/);
  assert.throws(() => readNameStatus("R100\0before.rs\0after.rs\0"), /NUL-terminated/);
});

test("an ignored or absent scope cannot pass on other scopes' successful tests", () => {
  const scopes = ["analysis::tests::", "file_journal::tests::"];
  assert.deepEqual(missingTestScopes(scopes, "running 0 tests\ntest result: ok. 0 passed; 0 failed\n"), scopes);
  const output = [
    "test analysis::tests::owns_the_edit ... ok",
    "test file_journal::tests::keeps_old_files ... ignored, linux only",
    "test unrelated::file_journal::tests::false_positive ... ok",
  ].join("\n");
  assert.deepEqual(missingTestScopes(scopes, output), ["file_journal::tests::"]);
  assert.deepEqual(missingTestScopes(scopes, output + "\ntest file_journal::tests::recovers ... ok\n"), []);
});
