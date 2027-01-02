# ADR-0017: Signed Linux package repositories

- Status: Proposed
- Date: 2027-01-02

The design follows sofka's package repositories
(<https://github.com/nklmilojevic/sofka>, commit 91ad233, MIT OR Apache-2.0),
rebuilt on k9rs's own tools: cargo-dist archives and a Rust xtask instead of
GoReleaser and Python.

## Context

A GitHub release gives Linux users an archive they must update by hand. apt, dnf,
zypper, pacman and apk update k9rs with the system if it comes from a signed
repository. The musl binary is static, so one package per architecture serves
every distribution version. Repositories add something the project did not have:
long-lived signing keys that users trust.

## Decision

- **Packages** come from one `packaging/nfpm.yaml`, built by nfpm from a
  container pinned by digest. They hold the binary, the licences, completions and
  man pages, and depend on `ca-certificates`.
- **`cargo xtask pkgrepo`** lays out the tree, and distro containers index and
  sign it with their own tools. The xtask gains no dependency.
- **Signed with** one OpenPGP key (RSA 4096, sign-only) for apt, rpm and pacman,
  and one RSA 4096 key for apk. RPMs and pacman packages are signed themselves;
  deb and apk packages are covered by the checksums in the signed indexes. apt
  gets `InRelease` only.
- **Versions:** prereleases are spelled `~rc.1` (deb, rpm), `rc1` (pacman) and
  `_rc1` (apk), so each sorts below its release. Only full releases are published.
- **Retention:** the last five releases; pacman's database lists one version, so
  Arch gets the newest only. Every publish rebuilds the tree from the releases.
  Packages are reproducible (binary's time stamp, fixed build host and RPM
  signing time), so a cached copy still matches new indexes.
- **Keys** are made offline by a maintainer. CI gets copies as the secrets
  `PKG_GPG_PRIVATE_KEY` and `PKG_APK_RSA_PRIVATE_KEY` of the `packages`
  environment, which needs required reviewers. They are written to the runner's
  temporary directory with mode 0600, removed in an `always()` step, and seen only
  by containers without a network.
- **Publishing** runs in its own workflow after `Release`, from the default
  branch, and is off until `PKG_REPOS_ENABLED` is set.
- **Not decided: the host.** `https://packages.example.invalid/k9rs` is a
  placeholder; the workflow stops at an artifact.

Whatever the host, it must upload packages first, then the other metadata, and
last the files clients fetch first (`InRelease`, `repomd.xml` and its signature,
`k9rs.db*` and `k9rs.files*`, `APKINDEX.tar.gz`). A CDN must not cache metadata,
or it can serve a new index with an old signature. Files that leave the indexes
should stay for a week for clients holding older ones. A host that replaces the
whole site at once (a GitHub Pages deployment) gives the first for free but keeps
nothing old, and has size limits.

## Consequences

- A stolen signing key lets its holder serve packages every user's machine will
  install as root. There is no revocation that reaches users: rotating means
  publishing a new public key, asking users to install it, and signing with it.
  Keep the master copy offline and plan the rotation before an expiry forces it.
- The digests of the signing images and of nfpm are updated by hand.
- The pinned images still install tools from their distribution's mirrors, which
  are trusted for the signing step.
- The publish job cannot be exercised before the keys exist. Pull requests run
  everything else with throwaway keys, on x86_64 only; the aarch64 packages are
  installed in a container only when `verify` runs on an arm64 machine.
- The package's licence field must follow the crates' (a test checks it).

## Alternatives considered

- **Each distribution's own build tool** (`dpkg-deb`, `rpmbuild`, `makepkg`,
  `abuild`): four recipes, and the last two need an unprivileged build user, to
  package one prebuilt file.
- **A hosted repository service:** no key custody, but a third party holds the
  signing key and the availability of every user's updates.
- **Official distribution archives:** they build from source under their own
  rules and on their own schedule; worth pursuing separately.
