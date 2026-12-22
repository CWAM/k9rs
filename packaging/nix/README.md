# Nix flake

`flake.nix` packages `k9rs` with `rustPlatform.buildRustPackage`, fetching the
source from the GitHub tag `v<version>`.

To publish or use it:

1. Tag the release (see docs/RELEASING.md) so `v<version>` exists on GitHub.
2. Get the source hash: `nix-prefetch-url --unpack https://github.com/k9rs/k9rs/archive/refs/tags/v<version>.tar.gz`,
   convert it with `nix hash convert --hash-algo sha256 --to sri <hash>`, and put
   it in `hash` in `flake.nix` (replacing `pkgs.lib.fakeHash`).
3. Check: `nix build ./packaging/nix` and `nix flake check ./packaging/nix`.
4. To include it in nixpkgs, copy the `packages.default` derivation into a
   `pkgs/by-name/k9/k9rs/package.nix` and open a pull request.

Not built yet: no Nix build has been run for this stub. The C build inputs
(`cmake`, `perl`) are a guess based on `ring` and `aws-lc-sys`.
