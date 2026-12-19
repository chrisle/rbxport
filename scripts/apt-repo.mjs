#!/usr/bin/env node

/**
 * Builds RBXport's self-hosted APT repository from release `.deb` files.
 *
 * Layout under the repository root (published at `<download base>/apt/`):
 *
 *   pool/main/r/rbxport/rbxport_<version>_<arch>.deb
 *   dists/<suite>/main/binary-<arch>/Packages(.gz)
 *   dists/<suite>/Release, InRelease, Release.gpg   (the last two once signed)
 *
 * Subcommands (run `node scripts/apt-repo.mjs help`):
 *
 *   add   --root DIR --deb FILE                 copy a release .deb into the pool
 *   build --root DIR [--keep N] [--date ISO]    prune old versions, write indexes
 *   sign  --root DIR --key ID                   write InRelease and Release.gpg
 *
 * `build` is reproducible: the same pool and date give byte-identical output.
 * The date comes from `--date` or `SOURCE_DATE_EPOCH`; there is no clock
 * default. `sign` reads the key from the invoking GnuPG home, so a workflow
 * imports the protected secret into a temporary home first and never passes
 * key material through this script.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync,
} from "node:fs";
import { join, relative } from "node:path";
import { pathToFileURL } from "node:url";
import { gzipSync } from "node:zlib";

export const SUITE = "stable";
export const COMPONENT = "main";
export const POOL_DIR = "pool/main/r/rbxport";
export const DEFAULT_KEEP = 5;
const PACKAGE_NAME = "rbxport";
const GENERATED_FIELDS = new Set(["filename", "size", "md5sum", "sha1", "sha256", "sha512"]);

// --- Debian version ordering (deb-version(7)) -------------------------------

function order(ch) {
  if (ch === undefined || /\d/.test(ch)) return 0;
  if (ch === "~") return -1;
  if (/[A-Za-z]/.test(ch)) return ch.charCodeAt(0);
  return ch.charCodeAt(0) + 256;
}

function compareFragment(a, b) {
  let i = 0;
  let j = 0;
  while (i < a.length || j < b.length) {
    let diff = 0;
    while ((i < a.length && !/\d/.test(a[i])) || (j < b.length && !/\d/.test(b[j]))) {
      const d = order(a[i]) - order(b[j]);
      if (d !== 0) return d;
      i += 1;
      j += 1;
    }
    while (a[i] === "0") i += 1;
    while (b[j] === "0") j += 1;
    while (i < a.length && /\d/.test(a[i]) && j < b.length && /\d/.test(b[j])) {
      if (diff === 0) diff = a.charCodeAt(i) - b.charCodeAt(j);
      i += 1;
      j += 1;
    }
    if (i < a.length && /\d/.test(a[i])) return 1;
    if (j < b.length && /\d/.test(b[j])) return -1;
    if (diff !== 0) return diff;
  }
  return 0;
}

function splitVersion(v) {
  let epoch = 0;
  let rest = v;
  const colon = rest.indexOf(":");
  if (colon > 0) {
    epoch = Number(rest.slice(0, colon));
    rest = rest.slice(colon + 1);
  }
  const dash = rest.lastIndexOf("-");
  return dash < 0
    ? { epoch, upstream: rest, revision: "" }
    : { epoch, upstream: rest.slice(0, dash), revision: rest.slice(dash + 1) };
}

/** Negative, zero or positive as `a` is older than, equal to or newer than `b`. */
export function compareDebVersions(a, b) {
  const x = splitVersion(a);
  const y = splitVersion(b);
  return (x.epoch - y.epoch)
    || compareFragment(x.upstream, y.upstream)
    || compareFragment(x.revision, y.revision);
}

// --- Package metadata -------------------------------------------------------

/** Parses one control stanza into ordered `[name, value]` pairs (continuation lines kept). */
export function parseControl(text) {
  const fields = [];
  for (const line of text.replace(/\n+$/, "").split("\n")) {
    if (/^[ \t]/.test(line)) {
      if (!fields.length) throw new Error("control file starts with a continuation line");
      fields[fields.length - 1][1] += `\n${line}`;
    } else {
      const m = /^([^:\s]+):[ \t]*(.*)$/.exec(line);
      if (!m) throw new Error(`malformed control line: ${line}`);
      fields.push([m[1], m[2]]);
    }
  }
  return fields;
}

function field(fields, name) {
  return fields.find(([k]) => k.toLowerCase() === name.toLowerCase())?.[1];
}

function digest(algorithm, data) {
  return createHash(algorithm).update(data).digest("hex");
}

/** Reads a `.deb`'s control fields with dpkg-deb. */
export function readDebControl(file) {
  const r = spawnSync("dpkg-deb", ["--field", file], { encoding: "utf8" });
  if (r.error) throw new Error(`dpkg-deb is required to read ${file}: ${r.error.message}`);
  if (r.status !== 0) throw new Error(`dpkg-deb could not read ${file}: ${r.stderr.trim()}`);
  return parseControl(r.stdout);
}

export function poolFileName(control) {
  const name = field(control, "Package");
  const version = field(control, "Version");
  const arch = field(control, "Architecture");
  if (!name || !version || !arch) throw new Error("the .deb lacks Package, Version or Architecture");
  // dpkg orders X.Y.Z-nightly.N above X.Y.Z, so one must never get in.
  if (version.includes("nightly")) throw new Error(`${version} is a nightly; the repository carries stable releases only`);
  // The epoch is not part of a pool file name.
  return `${name}_${version.replace(/^\d+:/, "")}_${arch}.deb`;
}

/** Copies a release `.deb` into the pool under its canonical name; returns that path. */
export function addDeb(root, deb) {
  const control = readDebControl(deb);
  const name = field(control, "Package");
  if (name !== PACKAGE_NAME) throw new Error(`expected package ${PACKAGE_NAME}, found ${name}`);
  const dir = join(root, POOL_DIR);
  mkdirSync(dir, { recursive: true });
  const dest = join(dir, poolFileName(control));
  if (existsSync(dest) && digest("sha256", readFileSync(dest)) !== digest("sha256", readFileSync(deb))) {
    throw new Error(`${dest} exists with different content; published versions are immutable`);
  }
  copyFileSync(deb, dest);
  return dest;
}

function poolEntries(root) {
  const dir = join(root, POOL_DIR);
  if (!existsSync(dir)) return [];
  return readdirSync(dir).filter((f) => f.endsWith(".deb")).sort().map((file) => {
    const path = join(dir, file);
    const control = readDebControl(path);
    if (poolFileName(control) !== file) throw new Error(`${file} does not match its control fields`);
    return { path, file, control, version: field(control, "Version"), arch: field(control, "Architecture") };
  });
}

/**
 * Versions to keep per architecture: the newest `keep`. Older ones stay in
 * the pool only as long as they are within that window, so `apt install
 * rbxport=<older>` and an upgrade from any recent version both resolve.
 */
export function retained(entries, keep) {
  if (!Number.isInteger(keep) || keep < 1) throw new Error("--keep must be a positive integer");
  const keepSet = new Set();
  for (const arch of new Set(entries.map((e) => e.arch))) {
    entries
      .filter((e) => e.arch === arch)
      .sort((a, b) => compareDebVersions(b.version, a.version))
      .slice(0, keep)
      .forEach((e) => keepSet.add(e.file));
  }
  return keepSet;
}

export function packagesStanza(entry, root) {
  const data = readFileSync(entry.path);
  const lines = [];
  for (const [k, v] of entry.control) {
    if (!GENERATED_FIELDS.has(k.toLowerCase())) lines.push(`${k}: ${v}`);
  }
  lines.push(
    `Filename: ${relative(root, entry.path).split("\\").join("/")}`,
    `Size: ${data.length}`,
    `MD5sum: ${digest("md5", data)}`,
    `SHA1: ${digest("sha1", data)}`,
    `SHA256: ${digest("sha256", data)}`,
  );
  return `${lines.join("\n")}\n`;
}

function rfc2822(date) {
  const days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
  const months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
  const p = (n) => String(n).padStart(2, "0");
  return `${days[date.getUTCDay()]}, ${p(date.getUTCDate())} ${months[date.getUTCMonth()]} ${date.getUTCFullYear()} `
    + `${p(date.getUTCHours())}:${p(date.getUTCMinutes())}:${p(date.getUTCSeconds())} UTC`;
}

export function resolveDate(option, env = process.env) {
  let date;
  if (option) date = new Date(option);
  else if (env.SOURCE_DATE_EPOCH) date = new Date(Number(env.SOURCE_DATE_EPOCH) * 1000);
  else throw new Error("pass --date or set SOURCE_DATE_EPOCH; the Release date is never read from the clock");
  if (Number.isNaN(date.getTime())) throw new Error("the Release date is not a valid date");
  return date;
}

/**
 * Prunes the pool to the retention window and writes the package indexes and
 * the unsigned Release file. Returns the pool files it removed.
 */
export function buildRepository(root, { keep = DEFAULT_KEEP, date }) {
  if (!date) throw new Error("a Release date is required");
  const all = poolEntries(root);
  if (!all.length) throw new Error(`no .deb files in ${join(root, POOL_DIR)}`);
  const keepSet = retained(all, keep);
  const removed = all.filter((e) => !keepSet.has(e.file));
  for (const e of removed) rmSync(e.path);
  const entries = all.filter((e) => keepSet.has(e.file));

  const suiteDir = join(root, "dists", SUITE);
  rmSync(suiteDir, { recursive: true, force: true });
  const archs = [...new Set(entries.map((e) => e.arch))].sort();
  const hashed = [];
  for (const arch of archs) {
    const dir = join(suiteDir, COMPONENT, `binary-${arch}`);
    mkdirSync(dir, { recursive: true });
    const stanzas = entries
      .filter((e) => e.arch === arch)
      .sort((a, b) => compareDebVersions(b.version, a.version))
      .map((e) => packagesStanza(e, root));
    const packages = Buffer.from(stanzas.join("\n"));
    for (const [name, data] of [["Packages", packages], ["Packages.gz", gzipSync(packages, { level: 9 })]]) {
      writeFileSync(join(dir, name), data);
      hashed.push({ path: `${COMPONENT}/binary-${arch}/${name}`, data });
    }
  }

  const sums = hashed.map(({ path, data }) => ` ${digest("sha256", data)} ${String(data.length).padStart(16)} ${path}`);
  const release = [
    "Origin: RBXport",
    "Label: RBXport",
    `Suite: ${SUITE}`,
    `Codename: ${SUITE}`,
    `Date: ${rfc2822(date)}`,
    `Architectures: ${archs.join(" ")}`,
    `Components: ${COMPONENT}`,
    "Description: RBXport desktop app packages",
    "SHA256:",
    ...sums,
  ].join("\n");
  writeFileSync(join(suiteDir, "Release"), `${release}\n`);
  return removed.map((e) => e.file);
}

// --- Signing ----------------------------------------------------------------

/** GnuPG arguments for signing. The passphrase, if any, is read from stdin. */
export function gpgSignArgs(kind, { key, input, output, passphrase }) {
  const args = ["--batch", "--yes", "--local-user", key];
  if (passphrase) args.push("--pinentry-mode", "loopback", "--passphrase-fd", "0");
  args.push(kind === "clearsign" ? "--clearsign" : "--armor", ...(kind === "detach" ? ["--detach-sign"] : []));
  args.push("--output", output, input);
  return args;
}

export function signRelease(root, { key, passphrase = process.env.APT_SIGNING_PASSPHRASE }) {
  if (!key) throw new Error("--key is required");
  const dir = join(root, "dists", SUITE);
  const release = join(dir, "Release");
  if (!existsSync(release)) throw new Error("run build before sign");
  for (const [kind, output] of [["clearsign", "InRelease"], ["detach", "Release.gpg"]]) {
    const r = spawnSync("gpg", gpgSignArgs(kind, { key, input: release, output: join(dir, output), passphrase }), {
      input: passphrase ? `${passphrase}\n` : undefined,
      encoding: "utf8",
    });
    if (r.error) throw new Error(`gpg is required to sign: ${r.error.message}`);
    if (r.status !== 0) throw new Error(`gpg failed to write ${output}: ${r.stderr.trim()}`);
  }
}

// --- CLI --------------------------------------------------------------------

function parseOptions(argv, known) {
  const options = {};
  for (let i = 0; i < argv.length; i += 2) {
    const name = argv[i]?.replace(/^--/, "");
    if (!argv[i]?.startsWith("--") || !known.includes(name) || argv[i + 1] === undefined) {
      throw new Error(`unexpected argument ${argv[i]}`);
    }
    options[name] = argv[i + 1];
  }
  return options;
}

export function main(argv) {
  const [command, ...rest] = argv;
  if (command === "add") {
    const o = parseOptions(rest, ["root", "deb"]);
    if (!o.root || !o.deb) throw new Error("add needs --root and --deb");
    console.log(`added ${relative(o.root, addDeb(o.root, o.deb))}`);
  } else if (command === "build") {
    const o = parseOptions(rest, ["root", "keep", "date"]);
    if (!o.root) throw new Error("build needs --root");
    const removed = buildRepository(o.root, {
      keep: o.keep === undefined ? DEFAULT_KEEP : Number(o.keep),
      date: resolveDate(o.date),
    });
    console.log(`built ${join(o.root, "dists", SUITE)}; pruned ${removed.length ? removed.join(", ") : "nothing"}`);
  } else if (command === "sign") {
    const o = parseOptions(rest, ["root", "key"]);
    if (!o.root) throw new Error("sign needs --root");
    signRelease(o.root, { key: o.key });
    console.log("wrote InRelease and Release.gpg");
  } else {
    console.log("usage: apt-repo.mjs add --root DIR --deb FILE | build --root DIR [--keep N] [--date ISO] | sign --root DIR --key ID");
    if (command && command !== "help") throw new Error(`unknown command ${command}`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main(process.argv.slice(2));
  } catch (err) {
    console.error(`apt-repo: ${err.message}`);
    process.exit(1);
  }
}
