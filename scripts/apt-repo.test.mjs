import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import {
  chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { gunzipSync, gzipSync } from "node:zlib";

import {
  addDeb, buildRepository, compareDebVersions, gpgSignArgs, packagesStanza, parseControl, poolFileName, resolveDate, retained,
} from "./apt-repo.mjs";

const have = (cmd, args = ["--version"]) => !spawnSync(cmd, args, { stdio: "ignore" }).error;
const hasDpkg = have("dpkg-deb");
const hasApt = hasDpkg && have("apt-get") && have("apt-cache");
const hasGpg = have("gpg");
const DATE = new Date("2026-12-06T12:00:00Z");

const dirs = [];
function scratch() {
  const dir = mkdtempSync(join(tmpdir(), "apt-repo-test-"));
  dirs.push(dir);
  return dir;
}
test.after(() => dirs.forEach((d) => rmSync(d, { recursive: true, force: true })));

/** A disposable package that installs nothing; only its control data matters. */
function fakeDeb(dir, version, { arch = "amd64", name = "rbxport" } = {}) {
  const tree = join(dir, `tree-${name}-${version}-${arch}`);
  mkdirSync(join(tree, "DEBIAN"), { recursive: true });
  chmodSync(tree, 0o755);
  chmodSync(join(tree, "DEBIAN"), 0o755);
  writeFileSync(join(tree, "DEBIAN", "control"), [
    `Package: ${name}`,
    `Version: ${version}`,
    `Architecture: ${arch}`,
    "Maintainer: Fixture <fixture@example.invalid>",
    "Installed-Size: 1",
    "Section: sound",
    "Priority: optional",
    "Description: RBXport fixture",
    " A disposable package for repository tests.",
    "",
  ].join("\n"));
  const out = join(dir, `${name}-${version}-fixture.deb`);
  const r = spawnSync("dpkg-deb", ["--build", "--root-owner-group", "-Zgzip", tree, out], { encoding: "utf8" });
  assert.equal(r.status, 0, r.stderr);
  return out;
}

function repoWith(versions, opts) {
  const dir = scratch();
  const root = join(dir, "apt");
  for (const v of versions) addDeb(root, fakeDeb(dir, v, opts));
  return { dir, root };
}

const sha256 = (data) => createHash("sha256").update(data).digest("hex");

test("orders Debian versions like dpkg", () => {
  const newer = (a, b) => assert.ok(compareDebVersions(a, b) > 0, `${a} > ${b}`);
  newer("1.10.0", "1.9.0");
  newer("1.9.1", "1.9.0");
  newer("1:0.1", "9.9");
  newer("1.9.0", "1.9.0~rc1");
  newer("1.9.0-2", "1.9.0-1");
  assert.equal(compareDebVersions("1.9.0", "1.09.0"), 0);
});

test("parses control stanzas with continuation lines", () => {
  const fields = parseControl("Package: rbxport\nDescription: one\n two\n .\n three\n");
  assert.deepEqual(fields.map(([k]) => k), ["Package", "Description"]);
  assert.equal(fields[1][1], "one\n two\n .\n three");
  assert.throws(() => parseControl("not a field"), /malformed/);
});

test("signing arguments pass the passphrase over stdin and never on the command line", () => {
  const withPass = gpgSignArgs("clearsign", { key: "ABC", input: "Release", output: "InRelease", passphrase: "secret" });
  assert.ok(withPass.includes("--passphrase-fd") && !withPass.includes("secret"));
  assert.ok(withPass.includes("--clearsign"));
  const detached = gpgSignArgs("detach", { key: "ABC", input: "Release", output: "Release.gpg" });
  assert.ok(detached.includes("--detach-sign") && detached.includes("--armor") && !detached.includes("--passphrase-fd"));
});

test("the Release date is never taken from the clock", () => {
  assert.throws(() => resolveDate(undefined, {}), /never read from the clock/);
  assert.equal(resolveDate(undefined, { SOURCE_DATE_EPOCH: "1796558400" }).toISOString(), DATE.toISOString());
  assert.throws(() => resolveDate("nonsense", {}), /valid date/);
});

test("a nightly .deb never enters the pool", () => {
  const control = version => parseControl(`Package: rbxport\nVersion: ${version}\nArchitecture: amd64\n`);
  assert.equal(poolFileName(control("1.9.0")), "rbxport_1.9.0_amd64.deb");
  assert.throws(() => poolFileName(control("1.9.0-nightly.202612190300")), /stable releases only/);
  assert.ok(compareDebVersions("1.9.0-nightly.202612190300", "1.9.0") > 0, "dpkg would never move on to the release");
});

test("retention keeps the newest versions per architecture", () => {
  const entry = (version, arch = "amd64") => ({ file: `${version}-${arch}`, version, arch });
  const entries = ["1.0.0", "1.2.0", "1.10.0", "1.9.0"].map((v) => entry(v)).concat([entry("0.1.0", "arm64")]);
  const keep = retained(entries, 2);
  assert.deepEqual([...keep].sort(), ["0.1.0-arm64", "1.10.0-amd64", "1.9.0-amd64"]);
  assert.throws(() => retained(entries, 0), /positive integer/);
});

test("generates Packages and Release that describe the pool exactly", { skip: !hasDpkg }, () => {
  const { root } = repoWith(["1.8.0", "1.9.0"]);
  assert.deepEqual(buildRepository(root, { date: DATE }), []);

  const suite = join(root, "dists", "stable");
  const packagesPath = join(suite, "main", "binary-amd64", "Packages");
  const packages = readFileSync(packagesPath);
  const text = packages.toString("utf8");
  const stanzas = text.split("\n\n").map((s) => parseControl(s));
  assert.equal(stanzas.length, 2);
  assert.deepEqual(stanzas.map((s) => s.find(([k]) => k === "Version")[1]), ["1.9.0", "1.8.0"], "newest first");
  for (const stanza of stanzas) {
    const get = (k) => stanza.find(([name]) => name === k)[1];
    const deb = readFileSync(join(root, get("Filename")));
    assert.match(get("Filename"), /^pool\/main\/r\/rbxport\/rbxport_\d+\.\d+\.\d+_amd64\.deb$/);
    assert.equal(Number(get("Size")), deb.length);
    assert.equal(get("SHA256"), sha256(deb));
  }

  assert.deepEqual(gunzipSync(readFileSync(`${packagesPath}.gz`)), packages);

  const release = readFileSync(join(suite, "Release"), "utf8");
  assert.match(release, /^Suite: stable$/m);
  assert.match(release, /^Codename: stable$/m);
  assert.match(release, /^Architectures: amd64$/m);
  assert.match(release, /^Components: main$/m);
  assert.match(release, /^Date: Sun, 06 Dec 2026 12:00:00 UTC$/m);
  for (const name of ["Packages", "Packages.gz"]) {
    const data = readFileSync(join(suite, "main", "binary-amd64", name));
    assert.ok(release.includes(` ${sha256(data)} ${String(data.length).padStart(16)} main/binary-amd64/${name}`), name);
  }
});

test("rebuilding the same pool is byte-for-byte reproducible", { skip: !hasDpkg }, () => {
  const { root } = repoWith(["1.8.0", "1.9.0"]);
  const snapshot = () => {
    const out = {};
    for (const rel of ["Release", "main/binary-amd64/Packages", "main/binary-amd64/Packages.gz"]) {
      out[rel] = sha256(readFileSync(join(root, "dists", "stable", rel)));
    }
    return out;
  };
  buildRepository(root, { date: DATE });
  const first = snapshot();
  buildRepository(root, { date: DATE });
  assert.deepEqual(snapshot(), first);
});

test("old versions are pruned only beyond the retention window, and stale indexes are replaced", { skip: !hasDpkg }, () => {
  const { root } = repoWith(["1.5.0", "1.6.0", "1.7.0", "1.8.0"]);
  const removed = buildRepository(root, { keep: 3, date: DATE });
  assert.deepEqual(removed, ["rbxport_1.5.0_amd64.deb"]);
  assert.deepEqual(readdirSync(join(root, "pool/main/r/rbxport")).sort(), [
    "rbxport_1.6.0_amd64.deb", "rbxport_1.7.0_amd64.deb", "rbxport_1.8.0_amd64.deb",
  ]);
  const packages = readFileSync(join(root, "dists/stable/main/binary-amd64/Packages"), "utf8");
  assert.ok(!packages.includes("Version: 1.5.0") && packages.includes("Version: 1.6.0"));
});

test("a published version is immutable and only rbxport packages are accepted", { skip: !hasDpkg }, () => {
  const { dir, root } = repoWith(["1.9.0"]);
  const different = fakeDeb(join(dir), "1.9.0");
  writeFileSync(different, Buffer.concat([readFileSync(different), Buffer.from("x")]));
  assert.throws(() => addDeb(root, different), /immutable/);
  assert.throws(() => addDeb(root, fakeDeb(dir, "1.9.0", { name: "other" })), /expected package rbxport/);
  assert.throws(() => buildRepository(join(dir, "empty"), { date: DATE }), /no \.deb files/);
});

test("builds one index per architecture", { skip: !hasDpkg }, () => {
  const dir = scratch();
  const root = join(dir, "apt");
  addDeb(root, fakeDeb(dir, "1.9.0", { arch: "amd64" }));
  addDeb(root, fakeDeb(dir, "1.9.0", { arch: "arm64" }));
  buildRepository(root, { date: DATE });
  assert.match(readFileSync(join(root, "dists/stable/Release"), "utf8"), /^Architectures: amd64 arm64$/m);
  assert.ok(existsSync(join(root, "dists/stable/main/binary-arm64/Packages")));
});

test("packagesStanza does not duplicate generated fields", { skip: !hasDpkg }, () => {
  const { root } = repoWith(["1.9.0"]);
  const path = join(root, "pool/main/r/rbxport/rbxport_1.9.0_amd64.deb");
  const control = parseControl("Package: rbxport\nVersion: 1.9.0\nArchitecture: amd64\nSize: 1\nSHA256: stale\n");
  const stanza = packagesStanza({ path, control }, root);
  assert.equal(stanza.match(/^SHA256:/gm).length, 1);
  assert.ok(!stanza.includes("stale"));
});

// --- install and upgrade resolution with the real apt, against disposable files ---

/** Runs apt against a throwaway state tree and a `file:` repository; never touches the host's apt. */
function aptSandbox(dir, { sources, installed = [] }) {
  const state = join(dir, "apt-state");
  mkdirSync(join(state, "lists", "partial"), { recursive: true });
  mkdirSync(join(dir, "apt-cache", "archives", "partial"), { recursive: true });
  writeFileSync(join(dir, "sources.list"), `${sources}\n`);
  writeFileSync(join(dir, "dpkg-status"), installed.map((v) => [
    "Package: rbxport", "Status: install ok installed", "Priority: optional", "Section: sound",
    "Installed-Size: 1", "Maintainer: Fixture <fixture@example.invalid>", "Architecture: amd64",
    `Version: ${v}`, "Description: RBXport fixture", "",
  ].join("\n")).join("\n"));
  const options = [
    "-o", `Dir::Etc::sourcelist=${join(dir, "sources.list")}`,
    "-o", `Dir::Etc::sourceparts=${join(dir, "no-such-dir")}`,
    "-o", `Dir::State=${state}`,
    "-o", `Dir::State::status=${join(dir, "dpkg-status")}`,
    "-o", `Dir::Cache=${join(dir, "apt-cache")}`,
    "-o", "APT::Architecture=amd64",
    "-o", "APT::Architectures::=amd64",
    "-o", "Debug::NoLocking=true",
    "-o", "APT::Sandbox::User=",
    "-o", "Dir::Etc::trusted=/dev/null",
    "-o", "Dir::Etc::trustedparts=/dev/null",
  ];
  const run = (cmd, ...args) => spawnSync(cmd, [...options, ...args], { encoding: "utf8" });
  return { run };
}

function signWithFixtureKey(dir, root) {
  const home = join(dir, "gnupg");
  mkdirSync(home, { mode: 0o700 });
  const env = { ...process.env, GNUPGHOME: home, APT_SIGNING_PASSPHRASE: "" };
  const key = "RBXport fixture <fixture@example.invalid>";
  const pub = join(dir, "key.asc");
  const gen = spawnSync("gpg", [
    "--batch", "--pinentry-mode", "loopback", "--passphrase", "",
    "--quick-generate-key", key, "rsa2048", "sign", "0",
  ], { encoding: "utf8", env });
  assert.equal(gen.status, 0, gen.stderr);
  const exportPub = spawnSync("gpg", ["--batch", "--armor", "--output", pub, "--export", key], {
    encoding: "utf8", env,
  });
  assert.equal(exportPub.status, 0, exportPub.stderr);
  const signer = new URL("./apt-repo.mjs", import.meta.url);
  const signed = spawnSync(process.execPath, [fileURLToPath(signer), "sign", "--root", root, "--key", key], {
    encoding: "utf8", env,
  });
  assert.equal(signed.status, 0, signed.stderr);
  return pub;
}

test("apt verifies the signed repository, installs the newest version and upgrades an older install",
  { skip: !(hasApt && hasGpg) }, () => {
    const { dir, root } = repoWith(["1.8.0", "1.9.0"]);
    buildRepository(root, { date: DATE });
    const pub = signWithFixtureKey(dir, root);

    const source = `deb [signed-by=${pub}] file://${root} stable main`;
    const fresh = aptSandbox(dir, { sources: source });
    const update = fresh.run("apt-get", "update");
    assert.equal(update.status, 0, update.stderr + update.stdout);
    assert.doesNotMatch(update.stderr + update.stdout, /not signed|NO_PUBKEY|invalid/i);

    const policy = fresh.run("apt-cache", "policy", "rbxport");
    assert.match(policy.stdout, /Candidate: 1\.9\.0/);
    assert.match(policy.stdout, /1\.8\.0/, "the retained older version stays selectable");

    const install = fresh.run("apt-get", "-s", "install", "rbxport");
    assert.equal(install.status, 0, install.stderr);
    assert.match(install.stdout, /^Inst rbxport \(1\.9\.0 /m);

    const older = fresh.run("apt-get", "-s", "install", "rbxport=1.8.0");
    assert.match(older.stdout, /^Inst rbxport \(1\.8\.0 /m);

    const upgrading = aptSandbox(scratchCopy(dir), { sources: source, installed: ["1.8.0"] });
    assert.equal(upgrading.run("apt-get", "update").status, 0);
    const upgrade = upgrading.run("apt-get", "-s", "upgrade");
    assert.match(upgrade.stdout, /^Inst rbxport \[1\.8\.0\] \(1\.9\.0 /m);

    // A tampered index must be refused rather than trusted.
    const packages = join(root, "dists/stable/main/binary-amd64/Packages");
    const tamperedContents = "Package: rbxport\nVersion: 9.9.9\n";
    writeFileSync(packages, tamperedContents);
    writeFileSync(`${packages}.gz`, gzipSync(tamperedContents));
    const tampered = aptSandbox(scratchCopy(dir), { sources: source });
    const refused = tampered.run("apt-get", "-o", "APT::Update::Error-Mode=any", "update");
    assert.notEqual(refused.status, 0, "apt must not accept a Packages file that Release does not describe");
  });

test("apt refuses an unsigned repository when a signing key is required", { skip: !hasApt }, () => {
  const { dir, root } = repoWith(["1.9.0"]);
  buildRepository(root, { date: DATE });
  const pub = join(dir, "empty.asc");
  writeFileSync(pub, "");
  const sandbox = aptSandbox(dir, { sources: `deb [signed-by=${pub}] file://${root} stable main` });
  const update = sandbox.run("apt-get", "update");
  assert.notEqual(update.status, 0);
  assert.match(update.stderr + update.stdout, /not signed|NO_PUBKEY|no longer signed|could not be verified|invalid/i);
  const policy = sandbox.run("apt-cache", "policy", "rbxport");
  assert.doesNotMatch(policy.stdout, /Candidate: 1\.9\.0/);
});

function scratchCopy() {
  return scratch();
}

test("the publish script skips with a warning, and publishes nothing, without the key or the .deb", () => {
  const script = new URL("./publish-apt-repo.sh", import.meta.url).pathname;
  const dir = scratch();
  const run = (env) => spawnSync("bash", [script], {
    encoding: "utf8", cwd: dir, env: { PATH: process.env.PATH, RELEASE_VERSION: "1.9.0", ...env },
  });
  const noKey = run({});
  assert.equal(noKey.status, 0);
  assert.match(noKey.stdout, /APT_SIGNING_KEY is not configured/);
  const noDeb = run({ APT_SIGNING_KEY: "not-a-real-key" });
  assert.equal(noDeb.status, 0);
  assert.match(noDeb.stdout, /No Linux \.deb/);
  assert.ok(!(noKey.stdout + noKey.stderr + noDeb.stdout + noDeb.stderr).includes("not-a-real-key"));
  assert.equal(run({ RELEASE_VERSION: "" }).status, 1);
});
