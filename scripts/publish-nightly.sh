#!/usr/bin/env bash
# Publishes a nightly: installers and nightly/latest.json under nightly/ in the
# download bucket, and the fixed links to the newest one. It never writes the
# stable feed, release-notes.json, the APT repository, the Nix pin or the Store. See
# docs/development/releases.md#channels.
#
# Run from a checkout of the nightly's tag.
#
# Environment:
#   RELEASE_VERSION   X.Y.Z-nightly.YYYYMMDDHHMM (required)
#   BUCKET, ENDPOINT  R2 bucket and S3 endpoint; AWS_* credentials
#   CDN_BASE_URL      public download base, https://download.rbxport.com
#   OUT               installer directory (default out)
set -euo pipefail

: "${RELEASE_VERSION:?RELEASE_VERSION is required}"
if [[ ! "$RELEASE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{12}$ ]]; then
  echo "$RELEASE_VERSION is not a nightly version" >&2
  exit 1
fi
: "${BUCKET:?BUCKET is required}" "${ENDPOINT:?ENDPOINT is required}"
: "${CDN_BASE_URL:?CDN_BASE_URL is required}"
for tool in aws curl node; do
  command -v "$tool" >/dev/null || { echo "$tool is required to publish a nightly" >&2; exit 1; }
done

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${OUT:-out}"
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

# The page "What's new" opens in the app.
node -e '
  const notes = JSON.parse(require("fs").readFileSync("release-notes.json", "utf8"));
  const note = notes.find((entry) => entry.version === process.argv[1]);
  console.log(`RBXport ${note.version}\n\nChanges since the last stable release:\n`);
  for (const change of note.changes) console.log(`- ${change}`);
' "$RELEASE_VERSION" > "$work/notes.txt"
notes="nightly/rbxport-$RELEASE_VERSION-release-notes.txt"
aws s3 cp "$work/notes.txt" "s3://$BUCKET/$notes" "${s3[@]}" --no-progress \
  --content-type "text/plain; charset=utf-8" --cache-control "public, max-age=31536000, immutable"
download -I "$CDN_BASE_URL/$notes" >/dev/null

aws s3 cp "$work/latest.json" "s3://$BUCKET/nightly/latest.json" "${s3[@]}" --no-progress \
  --content-type application/json --cache-control "public, max-age=60"

download "$CDN_BASE_URL/nightly/latest.json" -o "$work/published.json"
node -e '
  const feed = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
  if (feed.version !== process.argv[2]) throw new Error(`the nightly feed still says ${feed.version}`);
  for (const { url } of [...Object.values(feed.platforms), ...Object.values(feed.downloads)]) console.log(url);
' "$work/published.json" "$RELEASE_VERSION" > "$work/urls"
while IFS= read -r url; do download -I "$url" >/dev/null; done < "$work/urls"

# The links people are given. Only now, so they never name a broken nightly.
for suffix in darwin-aarch64.dmg darwin-x86_64.dmg windows-x86_64-setup.exe linux-x86_64.AppImage linux-x86_64.deb; do
  aws s3 cp "$name-$suffix" "s3://$BUCKET/nightly/rbxport-nightly-$suffix" "${s3[@]}" --no-progress \
    --cache-control "public, max-age=60"
  download -I "$CDN_BASE_URL/nightly/rbxport-nightly-$suffix" >/dev/null
done

# Keep the five newest nightlies. Tags stay, and so do the fixed links.
aws s3api list-objects-v2 --bucket "$BUCKET" --prefix nightly/ "${s3[@]}" \
  --query 'Contents[].Key' --output json > "$work/keys.json"
node "$here/nightly.mjs" prune "$work/keys.json" 5 > "$work/delete.json"
if [ "$(node -p 'JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).Objects.length' "$work/delete.json")" -gt 0 ]; then
  aws s3api delete-objects --bucket "$BUCKET" "${s3[@]}" --delete "file://$work/delete.json"
fi
echo "Published $RELEASE_VERSION on the nightly channel."
