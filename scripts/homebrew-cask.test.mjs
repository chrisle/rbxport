import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  CASK_PATH, checkCask, directoryChecksums, dmgName, downloadChecksums, parseCask, renderCask, sha256File,
} from "./homebrew-cask.mjs";

const script = fileURLToPath(new URL("./homebrew-cask.mjs", import.meta.url));
const root = fileURLToPath(new URL("..", import.meta.url));
const ARM = "a".repeat(64);
const INTEL = "b".repeat(64);
const input = { version: "2.3.4", arm: ARM, intel: INTEL };

test("the cask points at the canonical signed DMGs and verifies both checksums", () => {
  const cask = renderCask(input);
  assert.match(cask, /url "https:\/\/download\.rbxport\.com\/rbxport-#\{version\}-darwin-#\{arch\}\.dmg"/);
  assert.match(cask, /arch arm: "aarch64", intel: "x86_64"/);
  assert.match(cask, new RegExp(`sha256 arm:   "${ARM}",\\n\\s+intel: "${INTEL}"`));
  assert.match(cask, /app "rbxport\.app"/);
  assert.match(cask, /on_arm do\n    depends_on macos: :big_sur\n  end/);
  assert.match(cask, /auto_updates true/);
  assert.deepEqual(parseCask(cask), input);
  assert.deepEqual(checkCask(cask), []);
});

test("only future Intel packages drop the Big Sur gate", () => {
  for (const version of ["1.9.9", "1.11.0", "1.14.1"]) {
    const text = renderCask({ ...input, version });
    assert.match(text, /^  depends_on macos: ">= :big_sur"$/m);
    assert.doesNotMatch(text, /on_arm/);
  }
  for (const version of ["1.14.2", "1.15.0", "2.0.0"]) {
    const text = renderCask({ ...input, version });
    assert.equal(text.match(/depends_on macos:/g)?.length, 1);
    assert.match(text, /on_arm do\n    depends_on macos: :big_sur\n  end/);
    assert.doesNotMatch(text, /:high_sierra/);
    assert.deepEqual(checkCask(text), []);
  }
});

test("the cask never trashes user libraries or app data beyond logs and caches", () => {
  const zap = renderCask(input).split("zap trash: [")[1];
  const paths = [...zap.matchAll(/"(~[^"]+)"/g)].map(m => m[1]);
  assert.ok(paths.length > 0);
  for (const path of paths) {
    assert.doesNotMatch(path, /Pioneer|rekordbox|Music|Application Support\/rbxport$/);
    assert.doesNotMatch(path, /backups/);
  }
  assert.ok(paths.includes("~/Library/Application Support/rbxport/logs"));
  assert.doesNotMatch(renderCask(input), /\b(delete|rmdir)\b/);
});

test("invalid versions and checksums are rejected", () => {
  assert.throws(() => renderCask({ ...input, version: "v2.3.4" }), /Invalid release version/);
  assert.throws(() => renderCask({ ...input, version: "2.3.4-nightly.202612190300" }), /Invalid release version/);
  assert.throws(() => renderCask({ ...input, arm: "abc" }), /Invalid arm SHA-256/);
  assert.throws(() => renderCask({ ...input, intel: ARM.toUpperCase() }), /Invalid intel SHA-256/);
  assert.match(checkCask(renderCask(input).replace(ARM, "z")).join(), /Invalid arm/);
  assert.equal(checkCask(`${renderCask(input)}# hand edit\n`).length, 1);
});

test("checksums come from the DMGs a release produced", async t => {
  const dir = mkdtempSync(join(tmpdir(), "rbxport-cask-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  writeFileSync(join(dir, dmgName("2.3.4", "aarch64")), "arm");
  writeFileSync(join(dir, dmgName("2.3.4", "x86_64")), "intel");
  const sums = await directoryChecksums(dir, "2.3.4");
  assert.equal(sums.arm, await sha256File(join(dir, dmgName("2.3.4", "aarch64"))));
  assert.notEqual(sums.arm, sums.intel);
  await assert.rejects(directoryChecksums(dir, "2.3.5"), /has no rbxport-2\.3\.5-darwin-aarch64\.dmg/);
  const urls = [];
  await downloadChecksums("2.3.4", async url => { urls.push(url); return ARM; });
  assert.deepEqual(urls.sort(), [
    "https://download.rbxport.com/rbxport-2.3.4-darwin-aarch64.dmg",
    "https://download.rbxport.com/rbxport-2.3.4-darwin-x86_64.dmg",
  ]);
});

test("the committed cask is the generator's output", () => {
  const text = readFileSync(join(root, CASK_PATH), "utf8");
  assert.deepEqual(checkCask(text), []);
  execFileSync(process.execPath, [script, "check"], { cwd: root });
});

test("verify-dmg gates the freshly built DMG's name and version", t => {
  const dir = mkdtempSync(join(tmpdir(), "rbxport-cask-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const good = join(dir, "rbxport-2.3.4-darwin-aarch64.dmg");
  writeFileSync(good, "dmg");
  const run = (file, version = "2.3.4") =>
    spawnSync(process.execPath, [script, "verify-dmg", file, "--version", version], { encoding: "utf8" });
  const ok = run(good);
  assert.equal(ok.status, 0);
  assert.match(ok.stdout, /^[0-9a-f]{64}  rbxport-2\.3\.4-darwin-aarch64\.dmg\n$/);
  assert.notEqual(run(good, "2.3.5").status, 0);
  const odd = join(dir, "rbxport_2.3.4_aarch64.dmg");
  writeFileSync(odd, "dmg");
  assert.notEqual(run(odd).status, 0);
});
