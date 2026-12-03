#!/usr/bin/env node
/**
 * Warns when the WebKitGTK the Linux installers are built against is older than
 * the series that fixes the exit-time EGL/GBM heap corruption (#566; WebKit
 * bugs 305909, 315577). The AppImage bundles the build host's WebKitGTK, so
 * the build host decides what its users run; the deb uses the user's own.
 *
 * It warns and exits 0 rather than failing: a failure after the release tag is
 * cut would leave a half-published release. Make it a failure only once the build
 * host is known to meet the baseline.
 *
 * Run: node scripts/webkitgtk-baseline.mjs <pkg-config version>
 * Keep MINIMUM in step with src-tauri/src/webkit_baseline.rs.
 */
import { pathToFileURL } from "node:url";

export const MINIMUM = [2, 54];

/** Whether a "major.minor[.micro]" version is older than MINIMUM; null if unparsable. */
export function isOlder(version) {
  const match = /^(\d+)\.(\d+)(?:\.\d+)?/.exec(version.trim());
  if (!match) return null;
  const [major, minor] = [Number(match[1]), Number(match[2])];
  return major !== MINIMUM[0] ? major < MINIMUM[0] : minor < MINIMUM[1];
}

export function message(version) {
  const older = isOlder(version);
  if (older === null) return `::warning::could not read the WebKitGTK version "${version}"`;
  if (!older) return `WebKitGTK ${version} meets the ${MINIMUM.join(".")} baseline`;
  return `::warning::WebKitGTK ${version} is older than ${MINIMUM.join(".")}; the AppImage built here bundles it and can crash at exit (#566)`;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  console.log(message(process.argv[2] ?? ""));
}
