#!/usr/bin/env bash
# Publishes the release .deb as RBXport's signed APT repository under apt/ in
# the download bucket. The release flow runs this last, after the update feed
# is verified, so a failure here never delays the feed. See
# docs/development/releases.md#apt-repository.
#
# Environment:
#   RELEASE_VERSION        X.Y.Z being released (required)
#   DEB                    release .deb (default out/rbxport-$RELEASE_VERSION-linux-x86_64.deb)
#   BUCKET, ENDPOINT       R2 bucket and S3 endpoint; AWS_* credentials as for the feed upload
#   APT_SIGNING_KEY        armored secret key from the protected release secret store
#   APT_SIGNING_PASSPHRASE optional passphrase for that key
#   CDN_BASE_URL           optional; when set the published files are re-fetched and verified
#   SOURCE_DATE_EPOCH      optional Release date; defaults to the checked-out commit time
#
# Without APT_SIGNING_KEY or the .deb nothing is published and the script
# exits 0 with a warning. The key is imported into a temporary GNUPGHOME that
# is removed on exit and never appears in an argument or in output.
set -euo pipefail

: "${RELEASE_VERSION:?RELEASE_VERSION is required}"
if [[ ! "$RELEASE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "The APT repository carries stable releases only, not $RELEASE_VERSION" >&2
  exit 1
fi
deb="${DEB:-out/rbxport-${RELEASE_VERSION}-linux-x86_64.deb}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ -z "${APT_SIGNING_KEY:-}" ]; then
  echo "::warning::APT_SIGNING_KEY is not configured; the APT repository was not updated."
  exit 0
fi
if [ ! -f "$deb" ]; then
  echo "::warning::No Linux .deb at $deb; the APT repository was not updated."
  exit 0
fi
: "${BUCKET:?BUCKET is required}" "${ENDPOINT:?ENDPOINT is required}"
for tool in gpg dpkg-deb aws node; do
  command -v "$tool" >/dev/null || { echo "::error::$tool is required to publish the APT repository"; exit 1; }
done

work="$(mktemp -d)"
export GNUPGHOME="$work/gnupg"
mkdir -m 700 "$GNUPGHOME"
trap 'gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf "$work"' EXIT
repo="$work/apt"
s3=(--endpoint-url "$ENDPOINT" --no-progress)

printf '%s\n' "$APT_SIGNING_KEY" | gpg --batch --quiet --import
fpr="$(gpg --batch --list-secret-keys --with-colons | awk -F: '/^fpr:/ { print $10; exit }')"
test -n "$fpr"

aws s3 sync "s3://$BUCKET/apt/pool" "$repo/pool" "${s3[@]}"
node "$here/apt-repo.mjs" add --root "$repo" --deb "$deb"
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct HEAD)}" \
  node "$here/apt-repo.mjs" build --root "$repo" --keep 5
node "$here/apt-repo.mjs" sign --root "$repo" --key "$fpr"
gpg --batch --armor --export "$fpr" > "$repo/rbxport.asc"

# Never publish what the exported public key cannot verify.
verify="$work/verify"
mkdir -m 700 "$verify"
GNUPGHOME="$verify" gpg --batch --quiet --import "$repo/rbxport.asc"
GNUPGHOME="$verify" gpg --batch --verify "$repo/dists/stable/InRelease"
GNUPGHOME="$verify" gpg --batch --verify "$repo/dists/stable/Release.gpg" "$repo/dists/stable/Release"

put() { # file key cache-control
  aws s3 cp "$1" "s3://$BUCKET/$2" "${s3[@]}" --cache-control "$3"
}
immutable="public, max-age=31536000, immutable"

# Payloads first, indexes next, the signed Release files last; pool files
# beyond the retention window are deleted only after the new indexes are live.
aws s3 sync "$repo/pool" "s3://$BUCKET/apt/pool" "${s3[@]}" --cache-control "$immutable"
for rel in main/binary-amd64/Packages main/binary-amd64/Packages.gz; do
  put "$repo/dists/stable/$rel" "apt/dists/stable/$rel" "public, max-age=60"
done
put "$repo/rbxport.asc" apt/rbxport.asc "public, max-age=3600"
for f in Release Release.gpg InRelease; do
  put "$repo/dists/stable/$f" "apt/dists/stable/$f" "public, max-age=60"
done
aws s3 sync "$repo/pool" "s3://$BUCKET/apt/pool" --delete "${s3[@]}" --cache-control "$immutable"

if [ -n "${CDN_BASE_URL:-}" ]; then
  curl -fsSL --retry 5 --retry-all-errors --retry-delay 5 \
    "$CDN_BASE_URL/apt/dists/stable/InRelease" -o "$work/published-InRelease"
  GNUPGHOME="$verify" gpg --batch --verify "$work/published-InRelease"
  curl -fsI --retry 5 --retry-all-errors --retry-delay 5 \
    "$CDN_BASE_URL/apt/pool/main/r/rbxport/rbxport_${RELEASE_VERSION}_amd64.deb" >/dev/null
fi
echo "APT repository published for ${RELEASE_VERSION} (key ${fpr: -16})."
