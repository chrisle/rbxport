/**
 * Nightly versions, notes, feed and retention, and publish-nightly.sh against
 * stand-ins for aws and curl. Nothing here reaches the network.
 * Run: node --test scripts/nightly.test.mjs.
 */
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import {
  buildFeed, compareNightlies, hasUnpublishedChanges, isNightlyVersion, nightlyChanges, nightlyVersion, staleKeys,
} from "./nightly.mjs";

const VERSION = "1.14.0-nightly.202612190300";
const SUFFIXES = [
  "darwin-universal.pkg", "darwin-universal.app.tar.gz", "darwin-universal.app.tar.gz.sig",
  "windows-x86_64-setup.exe", "windows-x86_64-setup.exe.sig", "windows-x86_64.msix",
  "linux-x86_64.AppImage", "linux-x86_64.AppImage.sig", "linux-x86_64.deb", "linux-x86_64.deb.sig",
];
const FILES = SUFFIXES.map(suffix => `rbxport-${VERSION}-${suffix}`);

function temporary(t) {
  const dir = mkdtempSync(join(tmpdir(), "rbxport-nightly-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

test("a nightly is a prerelease of the version its commits would be released as", () => {
  const at = new Date("2026-12-19T03:00:59Z");
  assert.equal(nightlyVersion("1.13.0", [{ subject: "feat: add a thing" }], at), VERSION);
  assert.equal(nightlyVersion("1.13.0", [{ subject: "fix: a thing" }], at), "1.13.1-nightly.202612190300");
  assert.equal(isNightlyVersion("1.14.0"), false);
});

test("nightlies order by the version they lead to, then by time", () => {
  const sorted = ["1.14.0-nightly.202612200300", "1.13.1-nightly.202612210300", VERSION].sort(compareNightlies);
  assert.deepEqual(sorted, ["1.13.1-nightly.202612210300", VERSION, "1.14.0-nightly.202612200300"]);
  assert.throws(() => compareNightlies("1.14.0", VERSION), /not a nightly/);
});

test("notes keep every credit and are never empty", () => {
  const files = ["src/app/App.tsx"];
  assert.deepEqual(nightlyChanges([
    { subject: "feat: add a thing", body: "Release-Credit: @someone", files },
    { subject: "chore: tidy", body: "Release-Credit: @other", files },
  ]), ["(New) Add a thing. Thanks @someone.", "(Improved) Contributions in this build. Thanks @other."]);
  assert.equal(nightlyChanges([{ subject: "refactor: tidy", files }]).length, 1);
});

test("the feed points under nightly/ and needs every installer and signature", () => {
  const input = {
    version: VERSION, files: FILES, base: "https://example.test", notes: "n", date: new Date(0),
    signature: name => `${name}\n`,
  };
  const feed = buildFeed(input);
  assert.equal(feed.version, VERSION);
  assert.deepEqual(Object.keys(feed.platforms), Object.keys(feed.downloads));
  for (const { url } of [...Object.values(feed.platforms), ...Object.values(feed.downloads)]) {
    assert.ok(url.startsWith(`https://example.test/nightly/rbxport-${VERSION}-`), url);
  }
  assert.equal(feed.platforms["linux-x86_64"].signature, `rbxport-${VERSION}-linux-x86_64.AppImage.sig`);
  // Copies installed before the universal build still ask for their own architecture.
  for (const arch of ["aarch64", "x86_64"]) {
    assert.match(feed.platforms[`darwin-${arch}`].url, /-darwin-universal\.app\.tar\.gz$/);
    assert.match(feed.downloads[`darwin-${arch}`].url, /-darwin-universal\.pkg$/);
  }
  assert.throws(() => buildFeed({ ...input, files: FILES.filter(f => !f.endsWith(".exe.sig")) }), /missing/);
  assert.throws(() => buildFeed({ ...input, version: "1.14.0" }), /not a nightly/);
});

test("retention only ever removes old nightlies", () => {
  const key = day => `nightly/rbxport-1.14.0-nightly.202612${day}0300-release-notes.txt`;
  const keys = [
    key(10), key(12), key(11), "nightly/latest.json", "nightly/rbxport-nightly-linux-x86_64.deb", "latest.json", "rbxport-1.9.0-linux-x86_64.deb",
    "apt/pool/main/r/rbxport/rbxport_1.9.0_amd64.deb",
  ];
  assert.deepEqual(staleKeys(keys, 2), [key(10)]);
  assert.deepEqual(staleKeys(keys, 5), []);
});

test("a nightly is due only for changes no nightly or stable release has", t => {
  const cwd = temporary(t);
  const git = (...args) => execFileSync("git", [
    "-c", "user.name=t", "-c", "user.email=t@example.test", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", ...args,
  ], { cwd, stdio: "ignore" });
  const commit = subject => git("commit", "--allow-empty", "-m", subject);
  git("init", "-b", "dev");
  commit("feat: first");
  assert.throws(() => hasUnpublishedChanges(cwd), /no stable release tag/);
  git("tag", "v1.0.0");
  assert.equal(hasUnpublishedChanges(cwd), false);
  commit("chore(nix): seed 1.0.0");
  assert.equal(hasUnpublishedChanges(cwd), false);
  commit("fix: second");
  assert.equal(hasUnpublishedChanges(cwd), true);
  git("switch", "--detach");
  commit("chore(release): cut nightly");
  git("tag", "v1.0.1-nightly.202612190300");
  git("switch", "dev");
  assert.equal(hasUnpublishedChanges(cwd), false);
  commit("fix: third");
  assert.equal(hasUnpublishedChanges(cwd), true);
});

/** Runs publish-nightly.sh with stand-in tools that log their arguments. */
function publish(t, { version = VERSION, published = null } = {}) {
  const dir = temporary(t);
  const bin = join(dir, "bin");
  const out = join(dir, "out");
  const log = join(dir, "log");
  mkdirSync(bin);
  mkdirSync(out);
  writeFileSync(log, "");
  for (const file of FILES) writeFileSync(join(out, file), file);
  mkdirSync(join(dir, "scripts"));
  for (const script of ["nightly", "generate-release-notes", "curate-release-notes", "next-release-version", "release-notes"]) {
    writeFileSync(join(dir, `scripts/${script}.mjs`), readFileSync(new URL(`./${script}.mjs`, import.meta.url)));
  }
  writeFileSync(join(dir, "scripts/publish-nightly.sh"), readFileSync(new URL("./publish-nightly.sh", import.meta.url)));
  writeFileSync(join(dir, "release-notes.json"), JSON.stringify([
    { version: VERSION, date: "2026-12-19", changes: ["(New) A thing."] },
  ]));
  const tool = (name, body) => {
    writeFileSync(join(bin, name), `#!/usr/bin/env bash\necho "${name} $*" >> "$LOG"\n${body}\n`);
    chmodSync(join(bin, name), 0o755);
  };
  tool("aws", `case "$*" in
  *"s3://bucket/nightly/latest.json"*) cp "$3" "$STATE/feed.json" ;;
  *release-notes.txt*) cp "$3" "$STATE/notes.txt" ;;
  *list-objects*) echo '["nightly/latest.json"]' ;;
esac`);
  tool("curl", `while [ $# -gt 0 ]; do case "$1" in -o) to="$2"; shift ;; -w) code=1 ;; esac; shift; done
[ -z "\${to:-}" ] || { [ ! -e "$STATE/feed.json" ] || cp "$STATE/feed.json" "$to"; }
[ -z "\${code:-}" ] || { [ -e "$STATE/feed.json" ] && printf 200 || printf 404; }`);
  if (published) writeFileSync(join(dir, "feed.json"), JSON.stringify({ version: published }));
  const result = spawnSync("bash", [join(dir, "scripts/publish-nightly.sh")], {
    cwd: dir, encoding: "utf8",
    env: {
      PATH: `${bin}:${process.env.PATH}`, LOG: log, STATE: dir, TMPDIR: dir, OUT: out, RELEASE_VERSION: version,
      BUCKET: "bucket", ENDPOINT: "https://r2.test", CDN_BASE_URL: "https://cdn.test",
    },
  });
  return { ...result, log: readFileSync(log, "utf8").split("\n").filter(Boolean), feed: join(dir, "feed.json"), notes: join(dir, "notes.txt") };
}

test("publishing writes only under nightly/ and moves the fixed links last", t => {
  const { status, stderr, log, feed, notes } = publish(t);
  assert.equal(status, 0, stderr);
  const uploads = log.filter(line => line.startsWith("aws s3 cp"));
  assert.equal(uploads.length, SUFFIXES.length + 5, "every installer but the MSIX, the notes, the feed and four fixed links");
  for (const line of uploads) assert.match(line, / s3:\/\/bucket\/nightly\//);
  assert.ok(!log.some(line => line.includes(".msix")));
  assert.match(uploads.at(-5), /s3:\/\/bucket\/nightly\/latest\.json /, "the feed follows every installer");
  assert.ok(uploads.at(-6).includes(` s3://bucket/nightly/rbxport-${VERSION}-release-notes.txt `));
  assert.match(readFileSync(notes, "utf8"), /^- \(New\) A thing\.$/m);
  const links = uploads.slice(-4);
  for (const [index, suffix] of [
    "darwin-universal.pkg", "windows-x86_64-setup.exe", "linux-x86_64.AppImage", "linux-x86_64.deb",
  ].entries()) {
    assert.ok(links[index].includes(`rbxport-${VERSION}-${suffix} s3://bucket/nightly/rbxport-nightly-${suffix} `), links[index]);
    assert.match(links[index], /max-age=60$/);
  }
  assert.equal(JSON.parse(readFileSync(feed, "utf8")).version, VERSION);
});

test("publishing refuses a stable version and an older nightly before uploading", t => {
  const stable = publish(t, { version: "1.14.0" });
  assert.notEqual(stable.status, 0);
  assert.deepEqual(stable.log, []);
  const older = publish(t, { published: "1.14.0-nightly.202612200300" });
  assert.notEqual(older.status, 0);
  assert.match(older.stderr, /refusing the older/);
  assert.ok(!older.log.some(line => line.startsWith("aws")));
});

test("the APT publisher refuses a nightly", () => {
  const script = fileURLToPath(new URL("./publish-apt-repo.sh", import.meta.url));
  assert.ok(existsSync(script));
  const result = spawnSync("bash", [script], { encoding: "utf8", env: { PATH: process.env.PATH, RELEASE_VERSION: VERSION } });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /stable releases only/);
});
