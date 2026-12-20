/**
 * What the update channel means for a version. The backend decides what is
 * offered (`src-tauri/src/update.rs`); this is what the interface says about it.
 */
import type { UpdateChannel } from "./preferences";

/** A nightly build's version: `1.14.0-nightly.202612190300`. */
export function isPrerelease(version: string): boolean {
  return version.includes("-");
}

/** Whether the channel carries this version. Stable carries no prerelease. */
export function channelAllows(channel: UpdateChannel, version: string): boolean {
  return channel === "nightly" || !isPrerelease(version);
}

/**
 * Where a version's release notes are. The website lists stable releases only;
 * `scripts/publish-nightly.sh` uploads a nightly's beside its installers.
 */
export function releaseNotesUrl(version: string | null): string {
  if (version === null) return "https://rbxport.com/whats-new/";
  return isPrerelease(version)
    ? `https://download.rbxport.com/nightly/rbxport-${version}-release-notes.txt`
    : `https://rbxport.com/whats-new/#v${version}`;
}
