# Nix package for k9rs. Stub: `src` points at a GitHub tag, so it builds only
# after the release tag exists and `hash` is filled in (see README.md here).
{
  description = "k9rs, a Kubernetes terminal UI (Rust rewrite of k9s)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        version = "0.0.1";
        src = pkgs.fetchFromGitHub {
          owner = "k9rs";
          repo = "k9rs";
          rev = "v${version}";
          # Replace with the real hash: `nix-prefetch-url --unpack <tarball-url>`.
          hash = pkgs.lib.fakeHash;
        };
      in
      {
        packages.default = pkgs.rustPlatform.buildRustPackage {
          pname = "k9rs";
          inherit version src;

          cargoLock.lockFile = "${src}/Cargo.lock";
          cargoBuildFlags = [ "--package" "k9rs" "--bin" "k9rs" ];
          # Some crates compile C (ring, aws-lc-sys).
          nativeBuildInputs = [ pkgs.cmake pkgs.perl ];
          # The test suite is run in CI; skip it in the sandboxed build.
          doCheck = false;

          meta = {
            description = "A Kubernetes terminal UI, a Rust rewrite of k9s";
            homepage = "https://github.com/k9rs/k9rs";
            license = with pkgs.lib.licenses; [ unlicense mit ];
            mainProgram = "k9rs";
          };
        };

        packages.k9rs = self.packages.${system}.default;
      });
}
