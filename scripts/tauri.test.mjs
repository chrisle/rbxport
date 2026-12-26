import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { tauriArgs } from "./tauri.mjs";

test("Intel builds and updater bundles default to High Sierra, even on ARM builders", () => {
  for (const command of ["build", "bundle", "dev"]) {
    for (const target of [["--target", "x86_64-apple-darwin"], ["-t", "x86_64-apple-darwin"], ["--target=x86_64-apple-darwin"]]) {
      const args = [...target, "--config", "override.json", "--", "--features", "custom"];
      const [name, flag, path, ...rest] = tauriArgs([command, ...args], "darwin", "arm64");
      assert.equal(name, command);
      assert.equal(flag, "--config");
      assert.equal(JSON.parse(readFileSync(path, "utf8")).bundle.macOS.minimumSystemVersion, "10.13.6");
      assert.deepEqual(rest, args);
    }
  }
});

test("native Intel builds apply the overlay without an explicit target", () => {
  assert.equal(tauriArgs(["build"], "darwin", "x64")[1], "--config");
});

test("other targets, cargo arguments and signer commands pass through unchanged", () => {
  for (const args of [
    ["build", "--target", "aarch64-apple-darwin"],
    ["bundle", "-t", "x86_64-unknown-linux-gnu"],
    ["signer", "generate"],
  ]) {
    assert.deepEqual(tauriArgs(args, "darwin", "x64"), args);
  }
  const cargo = ["build", "--", "--target", "x86_64-apple-darwin"];
  assert.deepEqual(tauriArgs(cargo, "darwin", "arm64"), cargo);
  assert.deepEqual(tauriArgs(["build"], "win32", "x64"), ["build"]);
  assert.deepEqual(tauriArgs(["bundle"], "linux", "x64"), ["bundle"]);
  const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
  assert.equal(config.bundle.macOS.minimumSystemVersion, "11.0");
  assert.equal(config.bundle.createUpdaterArtifacts, true);
});
