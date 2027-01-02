# Publishing k9rs for the first time

A guide for someone who has never released to a package manager. Do the
one-off setup once; after that every release is the short checklist in
[RELEASING.md](RELEASING.md).

The big picture: **you publish one thing, a GitHub release**. cargo-dist builds
it from a pushed tag. Every package manager then points at the files in that
release (Homebrew, AUR, winget, `cargo binstall`) or rebuilds from the tagged
source (Nix, crates.io, Docker).

| Channel | Who runs it | Effort per release | Do it when |
| --- | --- | --- | --- |
| GitHub release + `curl \| sh` / PowerShell installers | CI (cargo-dist) | none | first release |
| Homebrew, your own tap | CI (cargo-dist) | none | first release |
| crates.io (`cargo install`) | you, or CI later | a few commands | first release |
| `cargo binstall` | nobody: it reads crates.io + GitHub | none | free with crates.io |
| AUR (`k9rs-bin`) | you | 5 minutes | when an Arch user asks, or right away |
| Nix flake in this repo | you | update one hash | first release |
| nixpkgs | nixpkgs maintainers after your PR | a PR, then a bot mostly | after a few releases |
| winget | Microsoft after your PR | one command | first release or later |
| Docker image | not set up in CI yet | one command | if people ask |
| apt, rpm, pacman, apk repositories | CI, after you approve it | one click | once you can look after signing keys |
| homebrew-core (`brew install k9rs` with no tap) | Homebrew maintainers | a PR | once the repo is popular enough |

## 0. Before anything: where the code lives

The project lives in the **`cwam`** GitHub organization: `https://github.com/cwam/k9rs`
(decided 2026-12-26). Every packaging file, the crate metadata, the release workflow
and the README already use it, as do the Homebrew tap `cwam/homebrew-tap`, the
container image `ghcr.io/cwam/k9rs` and the winget id `cwam.k9rs`.

1. Create the empty repository `cwam/k9rs` (public, SHA-256 object format: done
   2026-12-26) and push `main` to it:
   `git remote add origin git@github.com:cwam/k9rs.git && git push -u origin main`.
2. In the repository settings, allow GitHub Actions to create releases
   (Settings → Actions → General → Workflow permissions: *Read and write*).
3. Claim the other names before announcing anything (whoever holds a name
   controls what it serves): the crates (section 4), the AUR package (section 6)
   and the winget id (section 8). `k9rs` and `k9rs-core` were still free on
   crates.io on 2026-12-26.

The release workflow is already in `.github/workflows/release.yml`; nothing else
is needed for GitHub releases.

## 1. Secrets, tokens and keys you will create

A **token** is a password for a program. Instead of a CI job logging in as
you, it sends a long random string that you created, gave only the rights it
needs, and can revoke at any time. You will make these:

| Name | Made at | Rights | Stored in | Used by |
| --- | --- | --- | --- | --- |
| `HOMEBREW_TAP_TOKEN` | GitHub → Settings → Developer settings → Personal access tokens | write to the **tap** repo only | Actions secret on the **k9rs** repo | the release workflow's `publish-homebrew-formula` job |
| crates.io API token | crates.io → Account settings → API tokens | `publish-new`, `publish-update` | your machine (`cargo login`) | `cargo publish` |
| AUR SSH key | `ssh-keygen` on your machine | push to AUR packages you maintain | `~/.ssh/aur` + your AUR profile | `git push` to the AUR |
| GitHub token for winget (optional) | same place as the tap token | `public_repo` | passed to `wingetcreate --token` | opening the winget PR |

Why does Homebrew need its own token? The release workflow already gets a
built-in `GITHUB_TOKEN`, but GitHub limits that token to the repository the
workflow runs in. The formula is committed to a **different** repository
(`homebrew-tap`), so the job needs a token that can write there.

Never paste a token into a file, an issue, a chat or a commit. If one leaks,
revoke it on the site that issued it and make a new one.

## 2. GitHub release (cargo-dist)

Already configured in `[workspace.metadata.dist]` in the root `Cargo.toml`.
To see what a release would contain without making one:

```sh
cargo install cargo-dist --version 0.34.0 --locked
dist plan
```

The first real release is the checklist in RELEASING.md, for version `0.1.0`
(what the workspace already says). Watch the *Actions*
tab. When it is green, the *Releases* page has archives for Linux, macOS and
Windows, checksums, `k9rs-installer.sh` and `k9rs-installer.ps1`.

Tip: make the first tag a pre-release, `v0.1.0-rc.1`. cargo-dist marks it as a
pre-release on GitHub and does not publish it to Homebrew, so you can check the
archives safely. A tag must equal the workspace version, so **bump to
`0.1.0-rc.1` before tagging** (the root `Cargo.toml`, both places of RELEASING.md
step 2), and back to `0.1.0` for the real release.

## 3. Homebrew (your own tap)

A *tap* is just a GitHub repository whose name starts with `homebrew-`. Users
run `brew install cwam/tap/k9rs`; brew clones `github.com/cwam/homebrew-tap`
and reads `Formula/k9rs.rb`. cargo-dist writes that file for you on each
release.

1. Create an empty public repository `homebrew-tap` under the same owner
   (`cwam/homebrew-tap`). Add a README; it must have at least one commit.
2. Create the token. Fine-grained is safer:
   GitHub → Settings → Developer settings → Personal access tokens →
   *Fine-grained tokens* → *Generate new token*.
   - Resource owner: the `cwam` organization.
   - Repository access: *Only select repositories* → `homebrew-tap`.
   - Permissions → Repository → **Contents: Read and write**.
   - Expiration: up to a year; put a reminder in your calendar to renew it.
   (A classic token with the `repo` scope also works; it can write to every
   repository you own, so prefer the fine-grained one.)
   An org may need to allow fine-grained tokens first: org Settings →
   *Personal access tokens*.
3. In the **k9rs** repository: Settings → Secrets and variables → Actions →
   *New repository secret*. Name `HOMEBREW_TAP_TOKEN`, value the token.
   With the GitHub CLI: `gh secret set HOMEBREW_TAP_TOKEN -R cwam/k9rs`.
4. Release. The `publish-homebrew-formula` job commits `Formula/k9rs.rb`.
5. Test: `brew install cwam/tap/k9rs && k9rs --version`.

### Later: homebrew-core

Getting into the main Homebrew repository means `brew install k9rs` works with
no tap. Homebrew only accepts projects that show interest beyond the author.
Its current policy is at least 30 forks, 30 watchers or 75 stars, raised to 90
forks, 90 watchers or 225 stars when the author submits it, and the repository
must be at least 30 days old
([Package Acceptance Policy](https://docs.brew.sh/Package-Acceptance-Policy)).
homebrew-core builds from source, so its formula differs from the tap's
(binary) one: use `brew create --rust <tarball url>`, follow the
[Formula Cookbook](https://docs.brew.sh/Formula-Cookbook), and open a PR to
`Homebrew/homebrew-core`. Often a user does this for you once the tool is popular.

## 4. crates.io

This gives `cargo install k9rs`, and it is what `cargo binstall k9rs` looks up.

1. Sign in at <https://crates.io> with GitHub and verify your email
   (Account settings). Publishing is refused without a verified email.
2. Account settings → API tokens → *New token*. Scopes: `publish-new` and
   `publish-update`. Crate pattern: `k9rs*`. Copy it once; it is not shown again.
3. On your machine: `cargo login` and paste it. It is saved in
   `~/.cargo/credentials.toml`.
4. Check the crate names are free: `cargo search k9rs`. Names are first come,
   first served, and a published version can never be deleted, only *yanked*
   (hidden from new installs). So publish only what you mean to.
5. Check that `git status --porcelain` prints nothing (in this SHA-256 repository
   cargo cannot check for uncommitted files itself; see RELEASING.md), then
   `cargo publish --workspace --dry-run`, then `cargo publish --workspace`.
   Cargo publishes the ten crates in dependency order and waits for each to
   appear in the index before the next.

The `k9rs-*` libraries are published because the binary depends on them; that
is normal for a Rust workspace.

### Later: publish from CI without a stored token

crates.io supports *Trusted Publishing*: after the first manual publish, you
tell crates.io (crate → Settings → Trusted Publishing) which repository and
workflow may publish, and the workflow gets a short-lived token through
`rust-lang/crates-io-auth-action`. No long-lived token is stored anywhere.
This is worth doing once releases are routine; it needs a small extra
publish job, which is not written yet.

## 5. `cargo binstall`

Nothing to do. `crates/k9rs/Cargo.toml` has `[package.metadata.binstall]`
pointing at the cargo-dist archive names. Once k9rs is on crates.io and the
GitHub release exists, `cargo binstall k9rs` downloads the prebuilt binary.

## 6. AUR (Arch Linux)

The AUR is a set of git repositories, one per package, each holding a
`PKGBUILD` (a shell script describing how to install) and `.SRCINFO` (its
metadata in a fixed format). `packaging/aur/PKGBUILD` is the `k9rs-bin`
package: it installs the release binary.

One-off setup:

1. Make an account at <https://aur.archlinux.org> (*Register*).
2. Make an SSH key just for the AUR: `ssh-keygen -t ed25519 -f ~/.ssh/aur`.
   Paste `~/.ssh/aur.pub` into *My Account* → *SSH Public Key*.
3. Add to `~/.ssh/config`:

   ```
   Host aur.archlinux.org
     IdentityFile ~/.ssh/aur
     User aur
   ```

Each release (you need an Arch environment for `makepkg`; on a Mac use
`docker run --rm -it -v "$PWD":/pkg archlinux` and `pacman -Syu base-devel`,
then run as a normal user, not root):

```sh
git clone ssh://aur@aur.archlinux.org/k9rs-bin.git   # empty the first time
cp packaging/aur/PKGBUILD k9rs-bin/ && cd k9rs-bin
# set pkgver=X.Y.Z, pkgrel=1
updpkgsums                     # replaces SKIP with real sha256 sums
makepkg -si                    # build and install it to test
makepkg --printsrcinfo > .SRCINFO
git add PKGBUILD .SRCINFO && git commit -m "Update to X.Y.Z" && git push
```

The first push creates the package. Users install it with an AUR helper:
`paru -S k9rs-bin` or `yay -S k9rs-bin`.

## 7. Nix

Two separate things:

- **The flake in this repo** (`packaging/nix/flake.nix`). Anyone with Nix can
  run `nix run github:cwam/k9rs?dir=packaging/nix`. You only keep its source
  hash right. After tagging:
  1. Set `version`.
  2. Build once with `hash = pkgs.lib.fakeHash;`. Nix fails and prints the real
     hash (`got: sha256-…`); paste it in. This "build, copy the hash it wanted"
     loop is the normal Nix workflow. There is no `cargoHash` here: the flake
     reads the crates from `Cargo.lock` (`cargoLock.lockFile`).
  3. `nix build ./packaging/nix && ./result/bin/k9rs --version`.
  Nix runs on macOS: install it with the Determinate Systems installer or
  from <https://nixos.org/download>.

- **nixpkgs** (so `nix-shell -p k9rs` and NixOS users get it). That is a pull
  request to `NixOS/nixpkgs`:
  1. Fork nixpkgs. Add yourself to `maintainers/maintainer-list.nix` in a
     commit of its own (`maintainers: add <you>`).
  2. Add `pkgs/by-name/k9/k9rs/package.nix` using
     `rustPlatform.buildRustPackage` (the derivation in our flake is the
     starting point), fetching the tag with `fetchFromGitHub`. nixpkgs
     prefers `cargoHash` to `cargoLock.lockFile`, so use the same fake-hash
     trick for both `hash` and `cargoHash`.
  3. `nix-build -A k9rs` from the nixpkgs checkout, then open the PR with the
     title `k9rs: init at X.Y.Z` and fill in the template.
  After it is merged, a bot (`r-ryantm`) opens update PRs for new releases;
  you just approve them as maintainer.

## 8. winget (Windows)

winget packages are YAML manifests in the `microsoft/winget-pkgs` repository.
Microsoft's bots validate and scan each PR, then it is merged.

1. On a Windows machine (or a VM): `winget install wingetcreate`.
2. First release: `wingetcreate new <url of k9rs-x86_64-pc-windows-msvc.zip>`
   and answer the prompts (the files in `packaging/winget/` show the answers),
   or copy those files, set `InstallerSha256`, and `wingetcreate submit`.
3. Later releases: `wingetcreate update cwam.k9rs --version X.Y.Z --urls <zip url> --submit --token <github token>`.
4. The first PR asks you to sign Microsoft's contributor licence agreement (a
   bot comment with a link). Bots then add labels; `Validation-Completed`
   means it will be merged. Fix anything a bot flags within 10 days or the PR
   is closed.

Users then run `winget install cwam.k9rs`.

## 9. Docker

`packaging/Dockerfile` builds a static binary into a distroless image. It is
not published by CI yet. The free option is GitHub Container Registry:

```sh
echo "$GITHUB_TOKEN" | docker login ghcr.io -u <you> --password-stdin   # token with write:packages
docker build -f packaging/Dockerfile -t ghcr.io/cwam/k9rs:X.Y.Z .
docker push ghcr.io/cwam/k9rs:X.Y.Z
```

Then make the package public (GitHub → the org → *Packages* → k9rs →
*Package settings*). A TUI in a container is a niche use (it needs your
kubeconfig mounted), so this can wait until someone asks.

## 10. Linux package repositories

Signed repositories, so that `apt upgrade` and friends update k9rs
([ADR-0017](adr/0017-linux-package-repositories.md); users read
[PACKAGES.md](PACKAGES.md)). Try it first, with throwaway keys and nothing
published; it needs only Docker:

```sh
cargo xtask pkgrepo verify
```

One-off set-up:

1. **Make the keys on a machine that is offline**, in a directory you will back
   up to encrypted offline storage and then delete:

   ```sh
   export GNUPGHOME="$(mktemp -d)"
   gpg --batch --pinentry-mode loopback --passphrase '' \
       --quick-gen-key 'k9rs packages <ADDRESS>' rsa4096 sign never
   gpg --armor --export-secret-keys > gpg.asc
   gpg --fingerprint
   openssl genrsa -out apk.rsa 4096
   openssl rsa -in apk.rsa -pubout | openssl sha256
   ```

   CI signs unattended, so its copy has no passphrase: protect the backup.
   GnuPG also writes a revocation certificate (`openpgp-revocs.d/`); keep it
   with the backup.
2. **Publish the fingerprint** of the OpenPGP key where users can compare it:
   put it in place of `<FINGERPRINT>` in PACKAGES.md (keep the spaces out), and
   repeat it somewhere that the repository host cannot change.
3. **Create the environment** `packages` (Settings → Environments) with required
   reviewers and deployment limited to the default branch. Add the two secrets
   **to the environment**, not the repository:
   `gh secret set PKG_GPG_PRIVATE_KEY --env packages < gpg.asc` and
   `gh secret set PKG_APK_RSA_PRIVATE_KEY --env packages < apk.rsa`.
4. **Choose the host and DNS name** (GitHub Pages branch or object storage; read
   ADR-0017 on upload order and caching). Replace
   `https://packages.example.invalid/k9rs` in PACKAGES.md, in `BASE_URL`
   (`xtask/src/pkgrepo.rs`) and, for the deb `maintainer` address,
   `packaging/nfpm.yaml`.
5. **Write the upload step** where `.github/workflows/package-repos.yml` says
   `TODO(maintainer)`. It is the one part no test has run.
6. Set the repository variable: `gh variable set PKG_REPOS_ENABLED --body true`.
   Then run the workflow by hand and follow PACKAGES.md on a real machine.

## Order for the very first release

1. Section 0: repo home. Section 1: create the tap repo and `HOMEBREW_TAP_TOKEN`.
2. Bump the version to `0.1.0-rc.1`, commit, tag `v0.1.0-rc.1`, push; check the
   GitHub release archives.
3. Bump back to `0.1.0` and release `v0.1.0` (RELEASING.md). CI makes the release
   and the Homebrew formula.
4. crates.io (section 4). `cargo binstall` now works too.
5. Nix flake hashes (section 7).
6. AUR and winget whenever you have an Arch or Windows environment handy.
