/** Run: node --test scripts/deploy.test.mjs. Starts nothing. */
import assert from "node:assert/strict";
import test from "node:test";

import { releaseRequest } from "./deploy.mjs";

test("the plain command is still a stable release", () => {
  const stable = { channel: "stable", workflow: "rbxport-release", input: { publish: true, skipVersionBump: false } };
  assert.deepEqual(releaseRequest([], {}), stable);
  assert.deepEqual(releaseRequest(["--channel", "stable"], {}), stable);
  assert.deepEqual(releaseRequest(["--build-only"], {}).input, { publish: false, skipVersionBump: false });
  assert.deepEqual(releaseRequest(["--notes-instructions", "Lead with USB"], {}).input,
    { publish: true, skipVersionBump: false, notesInstructions: "Lead with USB" });
  assert.equal(releaseRequest([], { SKIP_VERSION_BUMP: "true" }).input.skipVersionBump, true);
});

test("a nightly starts its own workflow, never the stable one", () => {
  assert.deepEqual(releaseRequest(["--channel", "nightly"], {}),
    { channel: "nightly", workflow: "rbxport-release-nightly", input: {} });
  for (const [argv, env] of [
    [["--build-only"], {}],
    [["--notes-instructions", "x"], {}],
    [[], { SKIP_VERSION_BUMP: "true" }],
  ]) assert.throws(() => releaseRequest(["--channel", "nightly", ...argv], env), /takes no other options/);
});

test("a mistyped channel stops instead of releasing to everyone", () => {
  assert.throws(() => releaseRequest(["--channel"], {}), /stable or nightly/);
  assert.throws(() => releaseRequest(["--channel", "nigthly"], {}), /stable or nightly/);
  assert.throws(() => releaseRequest(["--chanel", "nightly"], {}), /unknown argument/);
  // What npm passes on for `npm run deploy --channel nightly`, without `--`.
  assert.throws(() => releaseRequest(["nightly"], {}), /unknown argument/);
  assert.throws(() => releaseRequest([], { SKIP_TESTS: "true" }), /Full validation/);
});
