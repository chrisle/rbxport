#!/usr/bin/env node

/**
 * Verify a clean, pushed dev tip and submit it to the manual Kestra release flow.
 */
import { spawnSync } from "node:child_process";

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

Starts projects.rbxport.release in Kestra from the exact clean, pushed dev tip.

Options:
  --notes-instructions TEXT  Extra instructions for the release-notes curator,
                             for this release only (or RELEASE_NOTES_INSTRUCTIONS)

Environment:
  KESTRACTL_HOST            URL of the RBXport Kestra instance
  SKIP_TESTS=true          Skip release validation tests
  SKIP_VERSION_BUMP=true   Reuse the current version`;
}

function deploy() {
  const instructions = notesInstructions(process.argv.slice(2));
  const skipTests = setting("SKIP_TESTS");
  const skipVersionBump = setting("SKIP_VERSION_BUMP");

  command("git", ["fetch", "origin", "dev", "main", "--tags"]);
  requireCondition(command("git", ["branch", "--show-current"], true) === "dev", "npm run deploy must run from dev");
  requireCondition(command("git", ["status", "--porcelain"], true) === "", "npm run deploy requires a clean working tree");

  const head = command("git", ["rev-parse", "HEAD"], true);
  const remoteDev = command("git", ["rev-parse", "origin/dev"], true);
  requireCondition(head === remoteDev, "local dev is not the pushed dev tip");

  const ancestry = spawnSync("git", ["merge-base", "--is-ancestor", "origin/main", "HEAD"], { stdio: "inherit" });
  if (ancestry.error) throw ancestry.error;
  requireCondition(ancestry.status === 0, "main is not an ancestor of dev");

  requireCondition(!instructions || skipVersionBump !== "true",
    "--notes-instructions cannot be used with SKIP_VERSION_BUMP=true");
  requireCondition(process.env.KESTRACTL_HOST, "set KESTRACTL_HOST to the RBXport Kestra instance");

  const args = [
    "executions", "run", "projects.rbxport", "release",
    "--input", "publish_release=true",
    "--input", `expected_dev_sha=${head}`,
    "--input", `skip_tests=${skipTests}`,
    "--input", `skip_version_bump=${skipVersionBump}`,
  ];
  if (instructions) args.push("--input", `notes_instructions=${instructions}`);
  command("kestractl", args);
  console.log(`Kestra release started from ${head.slice(0, 7)}.`);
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
