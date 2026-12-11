# Arch package

`PKGBUILD` is the release package recipe for Arch Linux and the AUR.

Before submitting it, update the version and source checksum:

```sh
cd packaging/arch
updpkgsums
makepkg --printsrcinfo > .SRCINFO
makepkg --syncdeps --cleanbuild
namcap PKGBUILD
namcap ./*.pkg.tar.zst
```

For an AUR submission, copy `PKGBUILD` and `.SRCINFO` into a package repository named `niri-display-modes`. Do not commit built packages or the Rust `target/` directory.
