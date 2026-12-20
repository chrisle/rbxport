# Updates

[Documentation](../README.md)

RBXport downloads updates in the background and installs them after you quit.
Preferences › About has the settings:

- **Download updates** turns automatic checks on or off, and **Update
  frequency** sets how often they run. **Check for updates** always works.
- **Update channel** chooses which builds you get.

## Stable or Nightly

**Stable** is the default. You only get finished releases.

**Nightly** gets builds of the latest development work. They are newer but less
tested, so [back up your library](backups.md) first. You also get every stable
release that is newer than your build.

To install a nightly yourself, use these links. They always give the newest one.

| System | Latest nightly |
| --- | --- |
| Mac, Apple silicon | <https://download.rbxport.com/nightly/rbxport-nightly-darwin-aarch64.dmg> |
| Mac, Intel | <https://download.rbxport.com/nightly/rbxport-nightly-darwin-x86_64.dmg> |
| Windows | <https://download.rbxport.com/nightly/rbxport-nightly-windows-x86_64-setup.exe> |
| Linux AppImage | <https://download.rbxport.com/nightly/rbxport-nightly-linux-x86_64.AppImage> |
| Debian, Ubuntu | <https://download.rbxport.com/nightly/rbxport-nightly-linux-x86_64.deb> |

## Going back to Stable

Set **Update channel** to **Stable**. RBXport does not install an older version
over a newer one, so your nightly build stays until a newer stable version is
released, and then updates to it. To go back sooner, quit RBXport and install
the stable version from the download page yourself.

## Other installs

Copies from the Microsoft Store and Nix are updated by the Store and by Nix,
so the update channel does not affect them. The [APT repository](apt.md) and
[Homebrew](homebrew.md) carry stable releases only.

With a nightly installed on Debian or Ubuntu, `apt` treats `1.14.0-nightly…` as
newer than `1.14.0`. Update with the app, or reinstall the stable package.
