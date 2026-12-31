MixWire brings live meters, effects, saved profiles and an editable routing graph to the desktop.

## Linux x86-64

Use PipeWire with WirePlumber. Install the DEB on Ubuntu 24.04 or compatible systems, the RPM on recent Fedora systems, or the Arch binary with `sudo pacman -U ./mixwire-bin-*.pkg.tar.zst`. The AUR source bundle contains PKGBUILD and .SRCINFO for local builds and submission.

For Nix, run `nix run github:ejb1123/MixWire/@TAG@`. The Nix archive also contains the pinned flake and full source.

## macOS preview

The universal app supports Apple silicon and Intel. Install the DMG manually or use Homebrew.

```sh
brew tap ejb1123/mixwire https://github.com/ejb1123/MixWire.git
brew install --cask ejb1123/mixwire/mixwire
```

The app is ad-hoc signed and has no Apple notarization. Gatekeeper may block launch. Use an installed virtual audio cable for app routing. Native audio hardware validation is pending.

SHA256SUMS covers the attached packages.
