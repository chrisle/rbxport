import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { isOlder, message } from "./webkitgtk-baseline.mjs";

test("older series are flagged, 2.54 and newer are not", () => {
  for (const v of ["2.52.6", "2.50.4", "2.44.0", "1.9.1"]) assert.equal(isOlder(v), true, v);
  for (const v of ["2.54.0", "2.54.1", "2.56.2", "3.0.0"]) assert.equal(isOlder(v), false, v);
  assert.equal(isOlder("2.100.0"), false);
});

test("unparsable versions warn instead of passing silently", () => {
  assert.equal(isOlder(""), null);
  assert.match(message(""), /^::warning::could not read/);
  assert.match(message("2.52.6"), /^::warning::/);
  assert.doesNotMatch(message("2.54.0"), /::warning::/);
});

test("Rust and script agree on the minimum", () => {
  const rust = readFileSync(new URL("../src-tauri/src/webkit_baseline.rs", import.meta.url), "utf8");
  assert.match(rust, /MINIMUM: \(u32, u32\) = \(2, 54\)/);
});

test("the builder action runs the check after installing WebKitGTK", () => {
  const action = readFileSync(new URL("../.github/actions/setup-builder/action.yml", import.meta.url), "utf8");
  assert.ok(action.indexOf("libwebkit2gtk-4.1-dev") < action.indexOf("webkitgtk-baseline.mjs"));
});
