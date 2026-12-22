# AUR: k9rs-bin

`PKGBUILD` installs the static musl release binary for `x86_64` and `aarch64`,
plus the completions and man pages that cargo-dist publishes as separate assets.

To publish after a release is tagged (see docs/RELEASING.md):

1. Set `pkgver` to the new version and reset `pkgrel` to `1`.
2. Replace the `SKIP` checksums: `updpkgsums` (needs the release assets online).
3. Test: `makepkg -si` in a clean checkout, then `namcap PKGBUILD`.
4. Regenerate `.SRCINFO`: `makepkg --printsrcinfo > .SRCINFO`.
5. Push to the AUR git repository `ssh://aur@aur.archlinux.org/k9rs-bin.git`
   (the AUR account needs its SSH key registered).

Not verified: `makepkg` was not run. The archive layout (a top folder named
`k9rs-<target>/`) and the completion asset names follow cargo-dist 0.34 but
were only checked by a local `dist build --artifacts=global`.
