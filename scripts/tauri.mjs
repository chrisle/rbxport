import cli from "@tauri-apps/cli";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

// Tauri applies this config to rustc and the app shared by DMG and updater.
// Insert it first so an explicit user config still takes precedence.
export function tauriArgs(args, platform = process.platform, arch = process.arch) {
  if (!["build", "bundle", "dev"].includes(args[0])) return args;
  const options = args.includes("--") ? args.slice(0, args.indexOf("--")) : args;
  const index = options.findIndex(arg => arg === "-t" || arg === "--target");
  const target = index >= 0
    ? options[index + 1]
    : options.find(arg => arg.startsWith("--target=") || arg.startsWith("-t="))?.split("=")[1];
  const intel = target ? target === "x86_64-apple-darwin" : platform === "darwin" && arch === "x64";
  if (!intel) return args;
  const config = fileURLToPath(new URL("../src-tauri/tauri.high-sierra.conf.json", import.meta.url));
  return [args[0], "--config", config, ...args.slice(1)];
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    await cli.run(tauriArgs(process.argv.slice(2)), "pnpm tauri");
  } catch (error) {
    cli.logError(error.message);
    process.exitCode = 1;
  }
}
