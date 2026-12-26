# Homebrew

[Documentation](../README.md)

RBXport on macOS can be installed with a Homebrew Cask. The cask downloads
the same signed and notarized disk image published at
`download.rbxport.com`; it is not a separate build.

**High Sierra** users need the Intel DMG from a release targeting 10.13.6.
Open the DMG and drag RBXport to Applications. Support is experimental and
requires Safari 13.1.2. Releases through 1.14.1 require macOS 11.

Status: the cask is prepared in this repository
(`packaging/homebrew/Casks/rbxport.rb`) but is **not yet accepted by
Homebrew**. Until it is, install from the file:

```sh
brew install --cask ./packaging/homebrew/Casks/rbxport.rb
```

After the release owner's submission is accepted (see
[Homebrew packaging](../development/homebrew.md)) the command is:

```sh
brew install --cask rbxport
```

## Update

RBXport updates itself, so Homebrew treats it as self-updating:
`brew upgrade` skips it. `brew upgrade --cask --greedy rbxport` installs the
newest cask version.

## Uninstall

```sh
brew uninstall --cask rbxport          # removes the app
brew uninstall --cask --zap rbxport    # also removes caches, preferences,
                                       # saved window state and logs
```

`--zap` never touches your rekordbox library, your music, or RBXport's
backups and grid edits (`~/Library/Application Support/rbxport/backups`
and the rest of that folder except `logs`). Delete those yourself only when
you no longer need them.
