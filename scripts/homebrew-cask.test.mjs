import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  CASK_PATH, caskFiles, checkCask, directoryChecksums, downloadChecksums, parseCask, renderCask, sha256File,
} from "./homebrew-cask.mjs";

const script = fileURLToPath(new URL("./homebrew-cask.mjs", import.meta.url));
const root = fileURLToPath(new URL("..", import.meta.url));
const ARM = "a".repeat(64);
const INTEL = "b".repeat(64);
const SHA = "c".repeat(64);
const input = { version: "2.3.4", universal: SHA };
const legacy = { version: "1.14.1", arm: ARM, intel: INTEL };

test("the cask installs the universal archive on every Mac", () => {
  const cask = renderCask(input);
  assert.match(cask, /url "https:\/\/download\.rbxport\.com\/rbxport-#\{version\}-darwin-universal\.app\.tar\.gz"/);
  assert.match(cask, new RegExp(`^  sha256 "${SHA}"$`, "m"));
  assert.match(cask, /app "rbxport\.app"/);
  assert.match(cask, /auto_updates true\n\n  app/);
  assert.doesNotMatch(cask, /arch|depends_on|:high_sierra/);
  assert.deepEqual(parseCask(cask), input);
  assert.deepEqual(checkCask(cask), []);
});

test("releases through 1.14.1 keep their separate DMGs and the Big Sur gate", () => {
  for (const version of ["1.9.9", "1.11.0", "1.14.1"]) {
    const cask = renderCask({ ...legacy, version });
    assert.match(cask, /-darwin-#\{arch\}\.dmg"/);
    assert.match(cask, new RegExp(`sha256 arm:   "${ARM}",\\n\\s+intel: "${INTEL}"`));
    assert.match(cask, /^  depends_on macos: ">= :big_sur"$/m);
    assert.deepEqual(parseCask(cask), { ...legacy, version });
    assert.deepEqual(checkCask(cask), []);
  }
  for (const version of ["1.14.2", "1.15.0", "2.0.0"]) {
    assert.match(renderCask({ ...input, version }), /darwin-universal/);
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
  assert.throws(() => renderCask({ ...legacy, arm: "abc" }), /Invalid arm SHA-256/);
  assert.throws(() => renderCask({ ...legacy, intel: ARM.toUpperCase() }), /Invalid intel SHA-256/);
  assert.throws(() => renderCask({ ...legacy, version: "2.3.4" }), /Invalid universal SHA-256/);
  assert.match(checkCask(renderCask(input).replace(SHA, "z")).join(), /Invalid universal/);
  assert.equal(checkCask(`${renderCask(input)}# hand edit\n`).length, 1);
});

test("checksums come from the files a release produced", async t => {
  const dir = mkdtempSync(join(tmpdir(), "rbxport-cask-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const { universal } = caskFiles("2.3.4");
  writeFileSync(join(dir, universal), "app");
  assert.deepEqual(await directoryChecksums(dir, "2.3.4"), { universal: await sha256File(join(dir, universal)) });
  await assert.rejects(directoryChecksums(dir, "2.3.5"), /has no rbxport-2\.3\.5-darwin-universal\.app\.tar\.gz/);
  const urls = [];
  const fetchSha = async url => { urls.push(url); return SHA; };
  await downloadChecksums("2.3.4", fetchSha);
  await downloadChecksums("1.14.1", fetchSha);
  assert.deepEqual(urls, [
    "https://download.rbxport.com/rbxport-2.3.4-darwin-universal.app.tar.gz",
    "https://download.rbxport.com/rbxport-1.14.1-darwin-aarch64.dmg",
    "https://download.rbxport.com/rbxport-1.14.1-darwin-x86_64.dmg",
  ]);
});

test("the committed cask is the generator's output", () => {
  const text = readFileSync(join(root, CASK_PATH), "utf8");
  assert.deepEqual(checkCask(text), []);
  execFileSync(process.execPath, [script, "check"], { cwd: root });
});

test("verify-archive gates the freshly built archive's name and version", t => {
  const dir = mkdtempSync(join(tmpdir(), "rbxport-cask-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const good = join(dir, "rbxport-2.3.4-darwin-universal.app.tar.gz");
  writeFileSync(good, "app");
  const run = (file, version = "2.3.4") =>
    spawnSync(process.execPath, [script, "verify-archive", file, "--version", version], { encoding: "utf8" });
  const ok = run(good);
  assert.equal(ok.status, 0);
  assert.match(ok.stdout, /^[0-9a-f]{64}  rbxport-2\.3\.4-darwin-universal\.app\.tar\.gz\n$/);
  assert.notEqual(run(good, "2.3.5").status, 0);
  const odd = join(dir, "rbxport_2.3.4_universal.app.tar.gz");
  writeFileSync(odd, "app");
  assert.notEqual(run(odd).status, 0);
});
