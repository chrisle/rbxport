#!/usr/bin/env node
// Generates and verifies the Homebrew Cask for the published macOS release.
//
// The cask installs the existing signed and notarized app archive from the
// download bucket; nothing here builds or re-signs the app. It uses the archive
// and not the .pkg, so Homebrew never needs an administrator password. See
// docs/development/homebrew.md.
import { createHash } from "node:crypto";
import { createReadStream, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { fileURLToPath } from "node:url";

export const DOWNLOAD_BASE = "https://download.rbxport.com";
export const CASK_PATH = "packaging/homebrew/Casks/rbxport.rb";
export const ARCHES = { arm: "aarch64", intel: "x86_64" };
const VERSION_RE = /^\d+\.\d+\.\d+$/;
const SHA_RE = /^[0-9a-f]{64}$/;

/** 1.14.1 was the last release with separate Apple silicon and Intel DMGs. */
export function isUniversal(version) {
  if (!VERSION_RE.test(version ?? "")) throw new Error(`Invalid release version: ${version}`);
  const [major, minor, patch] = version.split(".").map(Number);
  return major > 1 || (major === 1 && (minor > 14 || (minor === 14 && patch > 1)));
}

/** The published files `version`'s cask installs, by checksum name. */
export function caskFiles(version) {
  if (isUniversal(version)) return { universal: `rbxport-${version}-darwin-universal.app.tar.gz` };
  return Object.fromEntries(Object.entries(ARCHES)
    .map(([key, slug]) => [key, `rbxport-${version}-darwin-${slug}.dmg`]));
}

function assertInputs({ version, ...sums }) {
  for (const name of Object.keys(caskFiles(version))) {
    const sha = sums[name];
    if (!SHA_RE.test(sha ?? "")) throw new Error(`Invalid ${name} SHA-256: ${sha}`);
  }
}

/** The complete cask text for one published version. */
export function renderCask({ version, arm, intel, universal }) {
  assertInputs({ version, arm, intel, universal });
  const both = isUniversal(version);
  const source = both
    ? `  version "${version}"
  sha256 "${universal}"

  url "${DOWNLOAD_BASE}/rbxport-#{version}-darwin-universal.app.tar.gz"`
    : `  arch arm: "${ARCHES.arm}", intel: "${ARCHES.intel}"

  version "${version}"
  sha256 arm:   "${arm}",
         intel: "${intel}"

  url "${DOWNLOAD_BASE}/rbxport-#{version}-darwin-#{arch}.dmg"`;
  // Homebrew rejects :high_sierra, so universal builds leave the minimum macOS
  // to the app's own Info.plist.
  const minimum = both ? "" : '  depends_on macos: ">= :big_sur"\n';
  return `cask "rbxport" do
${source}
  name "RBXport"
  desc "DJ library and USB export manager"
  homepage "https://rbxport.com/"

  livecheck do
    url "${DOWNLOAD_BASE}/latest.json"
    strategy :json do |json|
      json["version"]
    end
  end

  # RBXport updates itself; \`brew upgrade --greedy\` still tracks new releases.
  auto_updates true
${minimum}
  app "rbxport.app"

  uninstall quit: "com.rbxport.app"

  # Only caches, preferences, saved window state and logs. The RBXport data
  # folder's backups and grid edits, and every rekordbox library, are user
  # data and are never listed here.
  zap trash: [
    "~/Library/Application Support/rbxport/logs",
    "~/Library/Caches/com.rbxport.app",
    "~/Library/HTTPStorages/com.rbxport.app",
    "~/Library/Preferences/com.rbxport.app.plist",
    "~/Library/Saved Application State/com.rbxport.app.savedState",
    "~/Library/WebKit/com.rbxport.app",
  ]
end
`;
}

/** Reads version and checksums back out of a generated cask. */
export function parseCask(text) {
  const version = /^\s*version "([^"]+)"/m.exec(text)?.[1];
  const arm = /sha256 arm:\s+"([^"]+)"/.exec(text)?.[1];
  const intel = /sha256 arm:[^\n]*\n\s+intel:\s+"([^"]+)"/.exec(text)?.[1];
  if (arm || intel) return { version, arm, intel };
  return { version, universal: /^\s*sha256 "([^"]+)"/m.exec(text)?.[1] };
}

/** Returns problems with `text`, or an empty list when it is the canonical cask. */
export function checkCask(text) {
  const parsed = parseCask(text);
  try {
    return renderCask(parsed) === text ? [] : ["Cask differs from the generator output; regenerate it."];
  } catch (error) {
    return [error.message];
  }
}

export function sha256File(path) {
  return new Promise((resolve, reject) => {
    const hash = createHash("sha256");
    createReadStream(path).on("data", chunk => hash.update(chunk)).on("error", reject)
      .on("end", () => resolve(hash.digest("hex")));
  });
}

async function sha256Url(url) {
  const response = await fetch(url);
  if (!response.ok || !response.body) throw new Error(`${url}: HTTP ${response.status}`);
  const hash = createHash("sha256");
  for await (const chunk of response.body) hash.update(chunk);
  return hash.digest("hex");
}

/** Checksums of the published files for `version`. */
export async function downloadChecksums(version, fetchSha = sha256Url) {
  const entries = await Promise.all(
    Object.entries(caskFiles(version)).map(async ([key, name]) => [key, await fetchSha(`${DOWNLOAD_BASE}/${name}`)]),
  );
  return Object.fromEntries(entries);
}

/** Checksums of the files a release produced in `dir`, exactly as named for publication. */
export async function directoryChecksums(dir, version) {
  const files = new Set(readdirSync(dir));
  const sums = {};
  for (const [key, name] of Object.entries(caskFiles(version))) {
    if (!files.has(name)) throw new Error(`${dir} has no ${name}`);
    sums[key] = await sha256File(join(dir, name));
  }
  return sums;
}

function options(argv) {
  const values = {};
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (!arg.startsWith("--")) { (values._ ??= []).push(arg); continue; }
    const key = arg.slice(2);
    if (key === "download" || key === "remote") values[key] = true;
    else { values[key] = argv[i + 1]; i += 1; }
  }
  return values;
}

const tauriVersion = () =>
  JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8")).version;

async function main(argv) {
  const [command, ...rest] = argv;
  const o = options(rest);
  if (command === "generate") {
    const version = o.version;
    if (!version) throw new Error("--version is required (the published release version).");
    let sums;
    if (o.dir) sums = await directoryChecksums(o.dir, version);
    else if (o.download) sums = await downloadChecksums(version);
    else sums = { universal: o.sha, arm: o["arm-sha"], intel: o["intel-sha"] };
    const text = renderCask({ version, ...sums });
    if (o.out) writeFileSync(o.out, text); else process.stdout.write(text);
    return 0;
  }
  if (command === "check") {
    const file = o.file ?? fileURLToPath(new URL(`../${CASK_PATH}`, import.meta.url));
    const text = readFileSync(file, "utf8");
    const problems = checkCask(text);
    if (o.remote && !problems.length) {
      const parsed = parseCask(text);
      const actual = await downloadChecksums(parsed.version);
      for (const key of Object.keys(actual)) {
        if (actual[key] !== parsed[key]) problems.push(`${key} SHA-256 differs from the published file.`);
      }
    }
    for (const problem of problems) console.error(`homebrew-cask: ${problem}`);
    return problems.length ? 1 : 0;
  }
  if (command === "verify-archive") {
    // Release-workflow gate: the freshly built archive must carry the canonical
    // name for the app version the cask will use; prints its checksum.
    const [file] = o._ ?? [];
    if (!file) throw new Error("Usage: verify-archive FILE");
    const name = basename(file);
    const match = /^rbxport-(\d+\.\d+\.\d+)-darwin-universal\.app\.tar\.gz$/.exec(name);
    if (!match) throw new Error(`${name} is not a canonical macOS archive name.`);
    const expected = o.version ?? tauriVersion();
    if (match[1] !== expected) throw new Error(`${name} is version ${match[1]}, expected ${expected}.`);
    console.log(`${await sha256File(file)}  ${name}`);
    return 0;
  }
  throw new Error("Usage: homebrew-cask.mjs generate|check|verify-archive (see docs/development/homebrew.md)");
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main(process.argv.slice(2)).then(code => process.exit(code), error => {
    console.error(`homebrew-cask: ${error.message}`);
    process.exit(1);
  });
}
