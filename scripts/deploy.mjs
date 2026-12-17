#!/usr/bin/env node

/**
 * Verify a clean, pushed dev tip and start the release workflow in Hatchet.
 */
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

function notesInstructions(argv) {
  const index = argv.indexOf("--notes-instructions");
  if (index === -1) return process.env.RELEASE_NOTES_INSTRUCTIONS ?? "";
  const value = argv[index + 1];
  if (!value || value.startsWith("--")) throw new Error("--notes-instructions needs text");
  return value;
}

function setting(name) {
  const value = process.env[name] ?? "false";
  if (value !== "true" && value !== "false") {
    throw new Error(`${name} must be true or false`);
  }
  return value;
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
  return `Usage: npm run deploy [-- --notes-instructions "TEXT"]

Starts the rbxport-release workflow in Hatchet from the exact clean, pushed dev tip.

Options:
  --build-only               Build and sign the installers, then stop. Publishes
                             nothing and changes no branch or tag
  --notes-instructions TEXT  Extra instructions for the release-notes curator,
                             for this release only (or RELEASE_NOTES_INSTRUCTIONS)

Environment:
  HATCHET_PROFILE          Hatchet CLI profile to use (default: development)
  SKIP_VERSION_BUMP=true   Reuse the current version`;
}

function deploy() {
  const instructions = notesInstructions(process.argv.slice(2));
  requireCondition(setting("SKIP_TESTS") !== "true", "Full validation is required before fast-forwarding main.");
  const skipVersionBump = setting("SKIP_VERSION_BUMP");
  const buildOnly = process.argv.includes("--build-only");

  command("git", ["fetch", "origin", "dev", "main", "--tags"]);
  requireCondition(command("git", ["branch", "--show-current"], true) === "dev", "npm run deploy must run from dev");
  requireCondition(command("git", ["status", "--porcelain"], true) === "", "npm run deploy requires a clean working tree");

  const head = command("git", ["rev-parse", "HEAD"], true);
  const remoteDev = command("git", ["rev-parse", "origin/dev"], true);
  requireCondition(head === remoteDev, "local dev is not the pushed dev tip");

  const ancestry = spawnSync("git", ["merge-base", "--is-ancestor", "origin/main", "HEAD"], { stdio: "inherit" });
  if (ancestry.error) throw ancestry.error;
  requireCondition(ancestry.status === 0, "main is not an ancestor of dev");

  requireCondition(!instructions || (skipVersionBump !== "true" && !buildOnly),
    "--notes-instructions needs a new version, so it cannot be used with SKIP_VERSION_BUMP=true or --build-only");

  const input = { publish: !buildOnly, expectedDevSha: head, skipVersionBump: skipVersionBump === "true" };
  if (instructions) input.notesInstructions = instructions;
  const directory = mkdtempSync(join(tmpdir(), "rbxport-deploy-"));
  try {
    const file = join(directory, "input.json");
    writeFileSync(file, JSON.stringify(input));
    const started = command("hatchet", [
      "trigger", "manual", "--workflow", "rbxport-release", "--json", file,
      "--profile", process.env.HATCHET_PROFILE || "development", "--output", "json",
    ], true);
    console.log(`${buildOnly ? "Build-only run" : "Release"} started from ${head.slice(0, 7)}: ${JSON.parse(started).runId}`);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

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
