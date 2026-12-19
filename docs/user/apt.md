# Install RBXport with APT (Debian and Ubuntu)

[Documentation](../README.md) · [Using RBXport on Linux](linux.md) · [Releases](../development/releases.md)

RBXport publishes a signed APT repository beside its other downloads, so
`apt` can install RBXport and update it with the rest of your system. The
repository republishes the same `.deb` that is on the download page; there is
no separate build per Ubuntu or Debian release. It carries 64-bit x86
(`amd64`) packages only, in one suite, `stable`, and one component, `main`.

Status: the repository is published only once the release owner has
configured the signing key (see [Releases](../development/releases.md#apt-repository)).
Until then the URLs below do not exist; use the `.deb` or AppImage download.

## Add the repository

Download the signing key and the source, then install.

```sh
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSL https://download.rbxport.com/apt/rbxport.asc -o /etc/apt/keyrings/rbxport.asc

sudo tee /etc/apt/sources.list.d/rbxport.sources >/dev/null <<'EOF'
Types: deb
URIs: https://download.rbxport.com/apt
Suites: stable
Components: main
Architectures: amd64
Signed-By: /etc/apt/keyrings/rbxport.asc
EOF

sudo apt update
sudo apt install rbxport
```

`Signed-By` limits that key to this repository only; it is not added to the
system-wide trust store. Compare the key fingerprint with the one the
release owner publishes before trusting it:

```sh
gpg --show-keys --with-fingerprint /etc/apt/keyrings/rbxport.asc
```

## Update and remove

```sh
sudo apt update && sudo apt install --only-upgrade rbxport   # or: sudo apt upgrade
sudo apt remove rbxport
sudo rm /etc/apt/sources.list.d/rbxport.sources /etc/apt/keyrings/rbxport.asc
```

The repository keeps the five newest versions, so
`sudo apt install rbxport=<version>` can step back to a recent release.
Older versions remain on the download page only while the installer
retention covers them.

## How this relates to the built-in updater

The in-app updater is unchanged. A copy installed from the `.deb` (with or
without APT) can still offer an update from RBXport's update feed. For this
build the updater never installs by itself: it stages the download and
installs the same `.deb` through a password prompt only when you choose
Restart Now. Both routes install the identical package, so the version APT
records stays correct whichever you use.

To avoid two prompts for one release, pick one route. If you use APT, update
with `apt` and dismiss the in-app update; the AppImage keeps its own silent
updater and is unaffected. The feed is published first and the APT repository
last in a release, so for a short time after a release `apt update` may not yet
list the version the app announces.

The repository carries stable releases only. See [Updates](updates.md) for the
Nightly channel and how `apt` treats a nightly build.

## Not included

There is no Launchpad PPA, Snap package, or per-release rebuild. Other
distributions can keep using the AppImage, and Nix users use the flake
([Nix](nix.md)).
