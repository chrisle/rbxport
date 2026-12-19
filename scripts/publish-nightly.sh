#!/usr/bin/env bash
# Publishes a nightly: installers and nightly/latest.json under nightly/ in the
# download bucket, and a GitHub prerelease. It never writes the stable feed,
# release-notes.json, the APT repository, the Nix pin or the Store. See
# docs/development/releases.md#channels.
#
# Run from a checkout of the nightly's tag, with the tag already pushed.
#
# Environment:
#   RELEASE_VERSION   X.Y.Z-nightly.YYYYMMDDHHMM (required)
#   BUCKET, ENDPOINT  R2 bucket and S3 endpoint; AWS_* credentials
#   CDN_BASE_URL      public download base, https://download.rbxport.com
#   GH_TOKEN          GitHub token that may create releases
#   OUT               installer directory (default out)
#   GH_REPO           repository (default chrisle/rbxport)
set -euo pipefail

: "${RELEASE_VERSION:?RELEASE_VERSION is required}"
if [[ ! "$RELEASE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{12}$ ]]; then
  echo "$RELEASE_VERSION is not a nightly version" >&2
  exit 1
fi
: "${BUCKET:?BUCKET is required}" "${ENDPOINT:?ENDPOINT is required}"
: "${CDN_BASE_URL:?CDN_BASE_URL is required}" "${GH_TOKEN:?GH_TOKEN is required}"
export GH_REPO="${GH_REPO:-chrisle/rbxport}"
for tool in aws curl gh node; do
  command -v "$tool" >/dev/null || { echo "$tool is required to publish a nightly" >&2; exit 1; }
done

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${OUT:-out}"
tag="v$RELEASE_VERSION"
name="$out/rbxport-$RELEASE_VERSION"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
s3=(--endpoint-url "$ENDPOINT")
download() { curl -fsSL --retry 5 --retry-all-errors --retry-delay 5 "$@"; }

# Fails if an installer or signature is missing, before anything is uploaded.
node "$here/nightly.mjs" feed "$out" "$work/latest.json"
node "$here/release-notes.mjs" validate release-notes.json "$RELEASE_VERSION"

# A late rerun must not take the feed back to an older nightly.
status="$(curl -sS -o "$work/current.json" -w '%{http_code}' "$CDN_BASE_URL/nightly/latest.json")"
case "$status" in
  200) node "$here/nightly.mjs" newer "$RELEASE_VERSION" "$work/current.json" ;;
  404) ;;
  *) echo "The nightly feed answered HTTP $status" >&2; exit 1 ;;
esac

for file in "$name"-*; do
  case "$file" in *.msix) continue ;; esac
  aws s3 cp "$file" "s3://$BUCKET/nightly/$(basename "$file")" "${s3[@]}" --no-progress \
    --cache-control "public, max-age=31536000, immutable"
done

# The prerelease comes before the feed, so a nightly on offer always has one.
# --latest=false keeps it from ever being the repository's latest release.
if ! gh release view "$tag" >/dev/null 2>&1; then
  node -e '
    const notes = JSON.parse(require("fs").readFileSync("release-notes.json", "utf8"));
    const note = notes.find((entry) => entry.version === process.argv[1]);
    console.log("Nightly build. It is less tested than a stable release; back up your library first.\n");
    console.log("Changes since the last stable release:\n");
    for (const change of note.changes) console.log(`- ${change}`);
  ' "$RELEASE_VERSION" > "$work/notes.md"
  gh release create "$tag" --verify-tag --prerelease --latest=false \
    --title "RBXport $RELEASE_VERSION" --notes-file "$work/notes.md" \
    "$name-darwin-aarch64.dmg" "$name-darwin-x86_64.dmg" "$name-windows-x86_64-setup.exe" \
    "$name-linux-x86_64.AppImage" "$name-linux-x86_64.deb"
fi
test "$(gh release view "$tag" --json isPrerelease,isDraft --jq '.isPrerelease and (.isDraft | not)')" = true

aws s3 cp "$work/latest.json" "s3://$BUCKET/nightly/latest.json" "${s3[@]}" --no-progress \
  --content-type application/json --cache-control "public, max-age=60"

download "$CDN_BASE_URL/nightly/latest.json" -o "$work/published.json"
node -e '
  const feed = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
  if (feed.version !== process.argv[2]) throw new Error(`the nightly feed still says ${feed.version}`);
  for (const { url } of [...Object.values(feed.platforms), ...Object.values(feed.downloads)]) console.log(url);
' "$work/published.json" "$RELEASE_VERSION" > "$work/urls"
while IFS= read -r url; do download -I "$url" >/dev/null; done < "$work/urls"

# Keep the five newest nightlies. GitHub prereleases and tags stay.
aws s3api list-objects-v2 --bucket "$BUCKET" --prefix nightly/ "${s3[@]}" \
  --query 'Contents[].Key' --output json > "$work/keys.json"
node "$here/nightly.mjs" prune "$work/keys.json" 5 > "$work/delete.json"
if [ "$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).Objects.length' "$work/delete.json")" -gt 0 ]; then
  aws s3api delete-objects --bucket "$BUCKET" "${s3[@]}" --delete "file://$work/delete.json"
fi
echo "Published $tag on the nightly channel."
