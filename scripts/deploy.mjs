#!/usr/bin/env node

/**
 * Verify a clean, pushed dev tip and start a release workflow in Hatchet:
 * the stable channel's unless `--channel nightly` is given.
 */
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

function setting(env, name) {
  const value = env[name] ?? "false";
  if (value !== "true" && value !== "false") {
    throw new Error(`${name} must be true or false`);
  }
  return value === "true";
}

/**
 * The Hatchet workflow to start and its input, without the commit. An unknown
 * argument is an error: ignoring one would start a stable release by mistake,
 * as `npm run deploy --channel nightly` (no `--`) passes a bare "nightly".
 */
export function releaseRequest(argv, env) {
  let channel = "stable";
  let buildOnly = false;
  let instructions = env.RELEASE_NOTES_INSTRUCTIONS ?? "";
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === "--build-only") {
      buildOnly = true;
    } else if (argument === "--notes-instructions") {
      instructions = argv[index += 1];
      if (!instructions || instructions.startsWith("--")) throw new Error("--notes-instructions needs text");
    } else if (argument === "--channel") {
      channel = argv[index += 1];
      if (channel !== "stable" && channel !== "nightly") throw new Error("--channel must be stable or nightly");
    } else {
      throw new Error(`unknown argument: ${argument}`);
    }
  }
  requireCondition(!setting(env, "SKIP_TESTS"), "Full validation is required before publishing.");
  const skipVersionBump = setting(env, "SKIP_VERSION_BUMP");

  if (channel === "nightly") {
    requireCondition(!buildOnly && !skipVersionBump && !instructions,
      "A nightly always gets a new version and generated notes, so it takes no other options");
    // A workflow of its own: a worker without nightly support has none by this
    // name, and cannot mistake the request for a stable release.
    return { channel, workflow: "rbxport-release-nightly", input: {} };
  }
  requireCondition(!instructions || (!skipVersionBump && !buildOnly),
    "--notes-instructions needs a new version, so it cannot be used with SKIP_VERSION_BUMP=true or --build-only");
  const input = { publish: !buildOnly, skipVersionBump };
  if (instructions) input.notesInstructions = instructions;
  return { channel, workflow: "rbxport-release", input };
}

function command(program, args, capture = false) {
  const result = spawnSync(program, args, {
    encoding: "utf8",
    stdio: capture ? ["ignore", "pipe", "pipe"] : "inherit",
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    const detail = capture ? result.stderr.trim() : "";
    throw new Error(detail || `${program} ${args.join(" ")} failed`);
  }
  return capture ? result.stdout.trim() : "";
}

function requireCondition(condition, message) {
  if (!condition) throw new Error(message);
}

function usage() {
  return `Usage: npm run deploy [-- OPTIONS]

Starts a release in Hatchet from the exact clean, pushed dev tip.

Options:
  --channel stable|nightly   stable (default) publishes the next version to
                             everyone. nightly publishes a prerelease to the
                             nightly channel only, leaving dev and main alone,
                             and takes no other options
  --build-only               Build and sign the installers, then stop. Publishes
                             nothing and changes no branch or tag
  --notes-instructions TEXT  Extra instructions for the release-notes curator,
                             for this release only (or RELEASE_NOTES_INSTRUCTIONS)

Environment:
  HATCHET_PROFILE          Hatchet CLI profile to use (default: development)
  SKIP_VERSION_BUMP=true   Reuse the current version`;
}

function deploy() {
  const request = releaseRequest(process.argv.slice(2), process.env);

  command("git", ["fetch", "origin", "dev", "main", "--tags"]);
  requireCondition(command("git", ["branch", "--show-current"], true) === "dev", "npm run deploy must run from dev");
  requireCondition(command("git", ["status", "--porcelain"], true) === "", "npm run deploy requires a clean working tree");

  const head = command("git", ["rev-parse", "HEAD"], true);
  const remoteDev = command("git", ["rev-parse", "origin/dev"], true);
  requireCondition(head === remoteDev, "local dev is not the pushed dev tip");

  const ancestry = spawnSync("git", ["merge-base", "--is-ancestor", "origin/main", "HEAD"], { stdio: "inherit" });
  if (ancestry.error) throw ancestry.error;
  requireCondition(ancestry.status === 0, "main is not an ancestor of dev");

  const input = { ...request.input, expectedDevSha: head };
  const directory = mkdtempSync(join(tmpdir(), "rbxport-deploy-"));
  try {
    const file = join(directory, "input.json");
    writeFileSync(file, JSON.stringify(input));
    const started = command("hatchet", [
      "trigger", "manual", "--workflow", request.workflow, "--json", file,
      "--profile", process.env.HATCHET_PROFILE || "development", "--output", "json",
    ], true);
    const kind = request.channel === "nightly" ? "Nightly" : input.publish ? "Release" : "Build-only run";
    console.log(`${kind} started from ${head.slice(0, 7)}: ${JSON.parse(started).runId}`);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  if (process.argv.includes("--help") || process.argv.includes("-h")) {
    console.log(usage());
  } else {
    try {
      deploy();
    } catch (error) {
      console.error(`deploy: ${error.message}`);
      process.exitCode = 1;
    }
  }
}
