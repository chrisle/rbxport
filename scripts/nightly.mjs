#!/usr/bin/env node

/**
 * Chooses, cuts and describes nightly builds. See docs/development/releases.md.
 *
 *   status                 prints publish=true|false: whether HEAD has changes
 *                          that neither a nightly nor a stable release has
 *   cut                    from a clean checkout, commits the next nightly's
 *                          version and notes on top of HEAD and prints
 *                          source_sha= and release_tag=. Pushes nothing
 *   feed DIR OUTPUT        writes the update feed for the installers in DIR
 *   newer VERSION FEED     fails unless VERSION is newer than the feed file's
 *   prune KEYS_JSON KEEP   prints the nightly/ bucket keys to delete, as JSON
 *
 * A nightly is X.Y.Z-nightly.YYYYMMDDHHMM (UTC), where X.Y.Z is the stable
 * version its commits would be released as. SemVer puts it above the last
 * stable release, below X.Y.Z, and in time order among nightlies.
 */
import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { changesFromCommits } from "./generate-release-notes.mjs";
import { groupChanges } from "./curate-release-notes.mjs";
import { nextStableVersion } from "./next-release-version.mjs";
import { readReleaseNotes, releaseForVersion, updaterMarkdown } from "./release-notes.mjs";

const NUMBER = "(0|[1-9]\\d*)";
const STABLE_TAG = new RegExp(`^v${NUMBER}\\.${NUMBER}\\.${NUMBER}$`);
const NIGHTLY = new RegExp(`^${NUMBER}\\.${NUMBER}\\.${NUMBER}-nightly\\.(\\d{12})$`);
const HOUSEKEEPING = /^(?:Revert ")?chore\((?:release|nix|homebrew)\):/;

export const isNightlyVersion = version => NIGHTLY.test(version);

/** SemVer order for nightly versions. */
export function compareNightlies(a, b) {
  const parts = [a, b].map(version => {
    const match = NIGHTLY.exec(version);
    if (!match) throw new Error(`not a nightly version: ${version}`);
    return match.slice(1).map(Number);
  });
  for (let i = 0; i < 4; i += 1) {
    if (parts[0][i] !== parts[1][i]) return parts[0][i] - parts[1][i];
  }
  return 0;
}

export function nightlyVersion(stable, commits, date) {
  const stamp = date.toISOString().replace(/\D/g, "").slice(0, 12);
  return `${nextStableVersion(stable, commits)}-nightly.${stamp}`;
}

/** Uncurated notes since the last stable release, with every recorded credit. */
export function nightlyChanges(commits) {
  const changes = [];
  const unplaced = new Set();
  for (const commit of commits) {
    const found = changesFromCommits([commit]);
    const credits = [...(commit.body ?? "").matchAll(/^Release-Credit:\s*(@[a-z\d][a-z\d-]{0,38})[ \t]*$/gim)]
      .map(match => match[1])
      .filter(name => !found.some(change => change.toLowerCase().includes(name.toLowerCase())));
    if (found.length && credits.length) found[0] += ` Thanks ${credits.join(" and ")}.`;
    else credits.forEach(name => unplaced.add(name));
    changes.push(...found);
  }
  if (unplaced.size) changes.push(`(Improved) Contributions in this build. Thanks ${[...unplaced].join(" and ")}.`);
  if (!changes.length) changes.push("(Improved) Internal changes since the last stable release.");
  return groupChanges([...new Set(changes)]);
}

/**
 * The updater's feed, plus the installers people download. Both Mac entries
 * name the universal build: installed copies ask for their own architecture.
 */
export function buildFeed({ version, files, signature, base, notes, date }) {
  if (!isNightlyVersion(version)) throw new Error(`not a nightly version: ${version}`);
  const url = file => `${base}/nightly/${file}`;
  const file = suffix => {
    const name = `rbxport-${version}-${suffix}`;
    if (!files.includes(name)) throw new Error(`missing ${name}`);
    return name;
  };
  const platforms = {};
  for (const [platform, suffix] of [
    ["darwin-aarch64", "darwin-universal.app.tar.gz"],
    ["darwin-x86_64", "darwin-universal.app.tar.gz"],
    ["windows-x86_64", "windows-x86_64-setup.exe"],
    ["linux-x86_64", "linux-x86_64.AppImage"],
    ["linux-x86_64-deb", "linux-x86_64.deb"],
  ]) {
    const payload = file(suffix);
    platforms[platform] = { url: url(payload), signature: signature(file(`${suffix}.sig`)).trim() };
  }
  const downloads = {};
  for (const [platform, suffix] of [
    ["darwin-aarch64", "darwin-universal.pkg"],
    ["darwin-x86_64", "darwin-universal.pkg"],
    ["windows-x86_64", "windows-x86_64-setup.exe"],
    ["linux-x86_64", "linux-x86_64.AppImage"],
    ["linux-x86_64-deb", "linux-x86_64.deb"],
  ]) {
    const payload = file(suffix);
    downloads[platform] = { file: payload, url: url(payload) };
  }
  return { version, pub_date: date.toISOString(), notes, platforms, downloads };
}

/** Keys of nightlies older than the newest `keep`. Anything else is left alone. */
export function staleKeys(keys, keep) {
  if (!Number.isInteger(keep) || keep < 1) throw new Error("KEEP must be a positive integer");
  const versionOf = key => /^nightly\/rbxport-(\d+\.\d+\.\d+-nightly\.\d{12})-/.exec(key)?.[1];
  const versions = [...new Set(keys.map(versionOf).filter(Boolean))].sort((a, b) => compareNightlies(b, a));
  const kept = new Set(versions.slice(0, keep));
  return keys.filter(key => versionOf(key) && !kept.has(versionOf(key)));
}

const gitIn = cwd => args => execFileSync("git", args, { cwd, encoding: "utf8", maxBuffer: 1 << 28 });

/** The newest stable tag in HEAD's history. The workspace version may be an untagged cut. */
function lastStable(git) {
  const tag = git(["tag", "--merged", "HEAD", "--list", "v*", "--sort=-version:refname"])
    .split("\n").find(name => STABLE_TAG.test(name));
  if (!tag) throw new Error("no stable release tag is merged into HEAD; fetch tags first");
  return tag;
}

/** Whether HEAD has a change no release carries yet. */
export function hasUnpublishedChanges(cwd) {
  const git = gitIn(cwd);
  const exclude = [`^${lastStable(git)}`];
  const nightlies = git(["tag", "--list", "v*-nightly.*"]).split("\n")
    .filter(tag => isNightlyVersion(tag.slice(1)))
    .sort((a, b) => compareNightlies(b.slice(1), a.slice(1)));
  // A nightly tag is one commit above the dev commit it was built from.
  if (nightlies.length) exclude.push(`^${nightlies[0]}^{commit}`);
  return git(["log", "--format=%s", "HEAD", ...exclude]).split("\n")
    .some(subject => subject && !HOUSEKEEPING.test(subject));
}

function cut(cwd) {
  const git = gitIn(cwd);
  if (git(["status", "--porcelain"]).trim()) throw new Error("cut needs a clean checkout");
  const previous = lastStable(git);
  const commits = git(["log", "--format=%H%x1f%s%x1f%b%x1e", `${previous}..HEAD`])
    .split("\x1e").filter(entry => entry.trim()).map(entry => {
      const [sha, subject, body = ""] = entry.trim().split("\x1f");
      return { subject, body, files: git(["diff-tree", "--no-commit-id", "--name-only", "-r", sha]).trim().split("\n") };
    });
  const date = new Date();
  const version = nightlyVersion(previous.slice(1), commits, date);
  const node = (script, ...args) => execFileSync(process.execPath, [join(cwd, "scripts", script), ...args], { cwd, stdio: ["ignore", "ignore", "inherit"] });
  node("sync-version.mjs", "--version", version);
  const path = join(cwd, "release-notes.json");
  const notes = JSON.parse(readFileSync(path, "utf8"));
  notes.unshift({ version, date: date.toISOString().slice(0, 10), changes: nightlyChanges(commits) });
  writeFileSync(path, `${JSON.stringify(notes, null, 2)}\n`);
  node("release-preflight.mjs", "--version", version);
  git(["add", "Cargo.toml", "Cargo.lock", "package.json", "src-tauri/tauri.conf.json", "release-notes.json"]);
  git(["commit", "--quiet", "-m", `chore(release): cut nightly ${version}`,
    "-m", "Record the nightly version and notes. This commit is tagged but never merged."]);
  console.log(`source_sha=${git(["rev-parse", "HEAD"]).trim()}\nrelease_tag=v${version}`);
}

function main([command, ...args]) {
  const cwd = fileURLToPath(new URL("../", import.meta.url));
  if (command === "status" && !args.length) {
    console.log(`publish=${hasUnpublishedChanges(cwd)}`);
  } else if (command === "cut" && !args.length) {
    cut(cwd);
  } else if (command === "feed" && args.length === 2) {
    const [directory, output] = args;
    const { RELEASE_VERSION: version = "", CDN_BASE_URL: base } = process.env;
    if (!base) throw new Error("CDN_BASE_URL is required");
    const releases = readReleaseNotes(join(cwd, "release-notes.json"));
    releaseForVersion(releases, version);
    const feed = buildFeed({
      version, base, notes: `${updaterMarkdown(releases)}\n`, date: new Date(),
      files: readdirSync(directory),
      signature: name => readFileSync(join(directory, name), "utf8"),
    });
    writeFileSync(output, `${JSON.stringify(feed, null, 2)}\n`);
  } else if (command === "newer" && args.length === 2) {
    const published = JSON.parse(readFileSync(args[1], "utf8")).version;
    if (compareNightlies(args[0], published) < 0) throw new Error(`${published} is already published; refusing the older ${args[0]}`);
  } else if (command === "prune" && args.length === 2) {
    const keys = JSON.parse(readFileSync(args[0], "utf8")) ?? [];
    console.log(JSON.stringify({ Objects: staleKeys(keys, Number(args[1])).map(Key => ({ Key })), Quiet: true }));
  } else {
    throw new Error("usage: nightly.mjs status | cut | feed DIR OUTPUT | newer VERSION FEED | prune KEYS_JSON KEEP");
  }
}

// Resolved, so a run through a symlinked directory is not silently nothing.
if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`nightly: ${error.message}`);
    process.exitCode = 1;
  }
}
