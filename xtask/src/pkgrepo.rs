//! `cargo xtask pkgrepo <build|verify>`: signed apt, rpm, pacman and apk
//! repositories made from the musl archives of a release (ADR-0017). Everything
//! that is not plain file handling runs in Docker: a pinned nfpm builds the
//! packages and distro images index and sign them.
//!
// Idea from sofka (https://github.com/nklmilojevic/sofka, scripts/package_repos.py @ 91ad233), MIT OR Apache-2.0, Copyright (c) 2026 Nikola Milojević.

mod verify;

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::SystemTime;

const USAGE: &str = "usage: cargo xtask pkgrepo <build|verify>

  build   make the signed repositories from release archives
    --releases <DIR>   one folder vX.Y.Z per release, holding its musl
                       .tar.xz archives, completion scripts and man pages
    --keys <DIR>       gpg.asc (armoured private key) and apk.rsa (PEM)
    --out <DIR>        the repository tree; must be empty or absent
    --base-url <URL>   where the tree will be served
    --keep <N>         releases to keep in the repositories (default: 5)
  verify  install, upgrade and remove k9rs through the repositories in distro
          containers. Without options it builds k9rs and uses throwaway keys.
    --tree <DIR>       check this built tree instead (install and remove only)

Needs Docker.";

/// The placeholder URL the repositories are published under, until a maintainer
/// picks the host (docs/PUBLISHING.md). The same text is in docs/PACKAGES.md.
const BASE_URL: &str = "https://packages.example.invalid/k9rs";
/// Releases kept in the repositories.
const KEEP: usize = 5;

// Images that see the signing keys are pinned by digest (ADR-0017).
/// nfpm 2.49.2.
const NFPM: &str = "ghcr.io/goreleaser/nfpm@sha256:e99e1949b642d2062086ad5d26e83259ff063ee5e05d7dfec2d031af6d3e9c61";
/// `debian:trixie-slim`.
const DEBIAN: &str =
    "debian@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979";
/// `fedora:43`.
const FEDORA: &str =
    "fedora@sha256:f01112b9a1f1d0504ad962d9adfa401425033f8ab067e0a821904ebdde5b8ca5";
/// `archlinux:base`, which exists for amd64 only.
const ARCHLINUX: &str =
    "archlinux@sha256:2ae190ae22928877ca9c8c3b6f4843db3462597fea2c376958402e05715f731c";
/// `alpine:3.23`.
const ALPINE: &str =
    "alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

/// Files of `/usr/share/doc/k9rs`, beside the `licenses/` directory.
const DOCS: [&str; 6] = [
    "COPYING",
    "NOTICE",
    "LICENSE-APACHE",
    "LICENSE-MIT",
    "UNLICENSE",
    "THIRD-PARTY-LICENSES.md",
];
/// Completion scripts the packages install.
const COMPLETIONS: [&str; 3] = ["k9rs.bash", "k9rs.fish", "_k9rs"];
/// Man pages the packages install.
const MAN: [&str; 3] = ["k9rs.1", "k9rs-config.1", "k9rs-config-import.1"];

/// A package format, and with it a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Deb,
    Rpm,
    Arch,
    Apk,
}

impl Format {
    const ALL: [Self; 4] = [Self::Deb, Self::Rpm, Self::Arch, Self::Apk];

    /// The name nfpm gives the format.
    fn packager(self) -> &'static str {
        match self {
            Self::Deb => "deb",
            Self::Rpm => "rpm",
            Self::Arch => "archlinux",
            Self::Apk => "apk",
        }
    }

    /// The package release number that follows the version.
    fn release(self) -> &'static str {
        if self == Self::Apk { "0" } else { "1" }
    }
}

/// A released architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    const ALL: [Self; 2] = [Self::X86_64, Self::Aarch64];

    /// The architecture of this machine.
    fn host() -> Self {
        if cfg!(target_arch = "aarch64") {
            Self::Aarch64
        } else {
            Self::X86_64
        }
    }

    /// The name in Rust targets, rpm, pacman and apk.
    fn name(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    /// The name in Debian, Docker platforms and nfpm.
    fn go(self) -> &'static str {
        match self {
            Self::X86_64 => "amd64",
            Self::Aarch64 => "arm64",
        }
    }

    /// The release archive cargo-dist makes: `{name}-{target}.tar.xz`.
    fn archive(self) -> String {
        format!("k9rs-{}-unknown-linux-musl.tar.xz", self.name())
    }
}

/// A release version: `X.Y.Z` with an optional `-alpha`, `-beta`, `-pre` or
/// `-rc`, each with an optional `.N`. Ordered as `SemVer` orders these.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    core: (u64, u64, u64),
    pre: Option<(String, Option<u64>)>,
}

impl Version {
    /// Parse a version or a `v` tag. Other prerelease spellings are refused,
    /// because apk knows no others and the formats must agree.
    fn parse(text: &str) -> Result<Self, String> {
        let bad = || format!("`{text}` is not a version the package formats can express");
        let number = |part: &str| {
            let plain = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            plain.then(|| part.parse().ok()).flatten().ok_or_else(bad)
        };
        let bare = text.strip_prefix('v').unwrap_or(text);
        let (core, pre) = match bare.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (bare, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        let [major, minor, patch] = parts[..] else {
            return Err(bad());
        };
        let pre = match pre {
            None => None,
            Some(pre) => {
                let (label, n) = match pre.split_once('.') {
                    Some((label, n)) => (label, Some(number(n)?)),
                    None => (pre, None),
                };
                if !["alpha", "beta", "pre", "rc"].contains(&label) {
                    return Err(bad());
                }
                Some((label.to_owned(), n))
            }
        };
        Ok(Self {
            core: (number(major)?, number(minor)?, number(patch)?),
            pre,
        })
    }

    /// The version as `format` spells it, so that its own comparison sorts a
    /// prerelease below the release.
    fn package(&self, format: Format) -> String {
        let (major, minor, patch) = self.core;
        let mut text = format!("{major}.{minor}.{patch}");
        if let Some((label, n)) = &self.pre {
            let n = n.map(|n| n.to_string());
            match format {
                Format::Deb | Format::Rpm => {
                    text = format!("{text}~{label}");
                    if let Some(n) = n {
                        text = format!("{text}.{n}");
                    }
                }
                Format::Arch => text = format!("{text}{label}{}", n.unwrap_or_default()),
                Format::Apk => text = format!("{text}_{label}{}", n.unwrap_or_default()),
            }
        }
        text
    }

    /// Version and package release, as package managers print them.
    fn full(&self, format: Format) -> String {
        let r = if format == Format::Apk { "r" } else { "" };
        format!("{}-{r}{}", self.package(format), format.release())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The package file name in the repository.
fn file_name(format: Format, version: &Version, arch: Arch) -> String {
    let full = version.full(format);
    match format {
        Format::Deb => format!("k9rs_{full}_{}.deb", arch.go()),
        Format::Rpm => format!("k9rs-{full}.{}.rpm", arch.name()),
        Format::Arch => format!("k9rs-{full}-{}.pkg.tar.zst", arch.name()),
        // apk derives the name it downloads from the index: no architecture.
        Format::Apk => format!("k9rs-{full}.apk"),
    }
}

/// The directory of a package, below the root of the tree.
fn package_dir(format: Format, arch: Arch) -> String {
    match format {
        Format::Deb => "deb/pool/main/k/k9rs".into(),
        Format::Rpm => format!("rpm/{}", arch.name()),
        Format::Arch => format!("arch/{}", arch.name()),
        Format::Apk => format!("alpine/{}", arch.name()),
    }
}

/// The versions a repository of `format` holds: the newest `keep`, oldest
/// first. pacman's database lists one version per package, so Arch gets one.
fn retain(format: Format, mut versions: Vec<Version>, keep: usize) -> Vec<Version> {
    versions.sort();
    versions.dedup();
    let keep = if format == Format::Arch { 1 } else { keep };
    versions.split_off(versions.len().saturating_sub(keep))
}

/// The files the repositories must hold for `arches`, beside the packages.
fn indexes(arches: &BTreeSet<&'static str>) -> Vec<String> {
    let mut files: Vec<String> = ["k9rs.asc", "k9rs.fingerprint", "rpm/k9rs.repo"]
        .map(String::from)
        .to_vec();
    files.push("alpine/k9rs.rsa.pub".into());
    files.push("deb/dists/stable/InRelease".into());
    for arch in Arch::ALL.into_iter().filter(|a| arches.contains(a.name())) {
        let (name, go) = (arch.name(), arch.go());
        files.push(format!("deb/dists/stable/main/binary-{go}/Packages.gz"));
        files.push(format!("rpm/{name}/repodata/repomd.xml"));
        files.push(format!("rpm/{name}/repodata/repomd.xml.asc"));
        for db in ["db", "db.sig", "files", "files.sig"] {
            files.push(format!("arch/{name}/k9rs.{db}"));
        }
        files.push(format!("alpine/{name}/APKINDEX.tar.gz"));
    }
    files
}

/// The dnf and zypper repository file.
fn repo_file(base_url: &str) -> String {
    format!(
        "[k9rs]\nname=k9rs\nbaseurl={base_url}/rpm/$basearch\nenabled=1\ngpgcheck=1\n\
         repo_gpgcheck=1\ngpgkey={base_url}/k9rs.asc\n"
    )
}

/// The workspace root.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn io<T>(path: &Path, result: std::io::Result<T>) -> Result<T, String> {
    result.map_err(|e| format!("{}: {e}", path.display()))
}

fn create_dir(path: &Path) -> Result<(), String> {
    io(path, fs::create_dir_all(path))
}

/// Remove `path` and make it again, empty.
fn fresh_dir(path: &Path) -> Result<(), String> {
    if path.exists() {
        io(path, fs::remove_dir_all(path))?;
    }
    create_dir(path)
}

/// Copy a file, world-readable: packages take the mode from the staged file.
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    io(from, fs::copy(from, to))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        io(
            to,
            fs::set_permissions(to, fs::Permissions::from_mode(0o644)),
        )?;
    }
    Ok(())
}

/// Copy every file of `from` into `to`, one level deep.
fn copy_files(from: &Path, to: &Path) -> Result<(), String> {
    create_dir(to)?;
    for entry in io(from, fs::read_dir(from))? {
        let path = io(from, entry)?.path();
        if let Some(name) = path.file_name().filter(|_| path.is_file()) {
            copy(&path, &to.join(name))?;
        }
    }
    Ok(())
}

/// Run a program, failing on a non-zero exit.
fn run_program<S: AsRef<OsStr>>(program: &str, args: &[S]) -> Result<(), String> {
    let status = Command::new(program).args(args).status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{program} failed: {s}")),
        Err(e) => Err(format!("cannot run {program}: {e}")),
    }
}

fn docker<S: AsRef<OsStr>>(args: &[S]) -> Result<(), String> {
    run_program("docker", args)
}

/// `uid:gid` of the caller, so that containers hand their output back.
fn owner() -> Result<String, String> {
    let id = |flag: &str| {
        let out = Command::new("id").arg(flag).output();
        let out = out.map_err(|e| format!("cannot run id: {e}"))?;
        Ok::<_, String>(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    Ok(format!("{}:{}", id("-u")?, id("-g")?))
}

/// A `--volume` argument.
fn volume(host: &Path, inside: &str) -> Result<String, String> {
    let host = io(host, fs::canonicalize(host))?;
    Ok(format!("{}:{inside}", host.display()))
}

/// The files of one release for one architecture, ready for nfpm: `k9rs`,
/// `doc/`, `completions/` and `man/` in `dir`.
struct Staged {
    version: Version,
    arch: Arch,
    dir: PathBuf,
}

/// Give `path` and everything below it the modification time `time`. Packages
/// record those times, so this makes two builds of one release identical.
fn stamp(path: &Path, time: SystemTime) -> Result<(), String> {
    if path.is_dir() {
        for entry in io(path, fs::read_dir(path))? {
            stamp(&io(path, entry)?.path(), time)?;
        }
    }
    // Windows cannot open a directory like this; packages are not built there.
    #[cfg(unix)]
    io(
        path,
        fs::File::open(path).and_then(|f| f.set_modified(time)),
    )?;
    #[cfg(not(unix))]
    let _ = time;
    Ok(())
}

/// When `binary` was built.
fn built_at(binary: &Path) -> Result<SystemTime, String> {
    io(binary, fs::metadata(binary).and_then(|m| m.modified()))
}

/// Fill `dir` beside an already copied binary. Documents come from `sources`,
/// first match wins; completions and man pages from the two other directories.
/// Everything is dated `built`.
fn stage_files(
    dir: &Path,
    sources: &[&Path],
    completions: &Path,
    man: &Path,
    built: SystemTime,
) -> Result<(), String> {
    let doc = dir.join("doc");
    create_dir(&doc)?;
    for name in DOCS {
        let from = sources.iter().map(|s| s.join(name)).find(|p| p.is_file());
        let from = from.ok_or_else(|| format!("no {name} for the package"))?;
        copy(&from, &doc.join(name))?;
    }
    if let Some(licenses) = sources
        .iter()
        .map(|s| s.join("licenses"))
        .find(|p| p.is_dir())
    {
        copy_files(&licenses, &doc.join("licenses"))?;
    }
    for (from, names, to) in [(completions, COMPLETIONS, "completions"), (man, MAN, "man")] {
        create_dir(&dir.join(to))?;
        for name in names {
            copy(&from.join(name), &dir.join(to).join(name))?;
        }
    }
    for name in MAN {
        // -n leaves out the time stamp, so the package stays reproducible.
        let page = dir.join("man").join(name);
        run_program("gzip", &[OsStr::new("-9nf"), page.as_os_str()])?;
    }
    stamp(dir, built)
}

/// Unpack one release folder for `arch` into `work`.
fn stage_release(
    release: &Path,
    version: &Version,
    arch: Arch,
    work: &Path,
) -> Result<Staged, String> {
    let archive = release.join(arch.archive());
    if !archive.is_file() {
        return Err(format!("missing {}", archive.display()));
    }
    let dir = work.join(format!("{}-{}", version.full(Format::Deb), arch.name()));
    let unpacked = dir.join("unpacked");
    fresh_dir(&unpacked)?;
    let args = [
        "-xJf".as_ref(),
        archive.as_os_str(),
        "-C".as_ref(),
        unpacked.as_os_str(),
    ];
    run_program("tar", &args)?;
    // cargo-dist puts everything in one folder named like the archive.
    let inner = unpacked.join(arch.archive().trim_end_matches(".tar.xz"));
    let binary = dir.join("k9rs");
    // `fs::copy`, not `copy`: nfpm.yaml sets the binary's mode itself.
    io(&inner, fs::copy(inner.join("k9rs"), &binary))?;
    // tar keeps the time the release build wrote.
    let built = built_at(&inner.join("k9rs"))?;
    stage_files(&dir, &[&inner, &root()], release, release, built)?;
    Ok(Staged {
        version: version.clone(),
        arch,
        dir,
    })
}

/// The release folders `vX.Y.Z` in `releases`, newest `keep`.
fn releases(releases: &Path, keep: usize) -> Result<Vec<(Version, PathBuf)>, String> {
    let mut found = Vec::new();
    for entry in io(releases, fs::read_dir(releases))? {
        let path = io(releases, entry)?.path();
        if path.is_dir() {
            let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
            found.push((Version::parse(name)?, path.clone()));
        }
    }
    if found.is_empty() {
        return Err(format!("no vX.Y.Z folders in {}", releases.display()));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found.split_off(found.len().saturating_sub(keep)))
}

/// `SOURCE_DATE_EPOCH` for a package: when its binary was built. Packaging the
/// same release twice then gives the same bytes.
fn epoch(binary: &Path) -> Result<u64, String> {
    built_at(binary)?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| format!("{}: {e}", binary.display()))
}

/// Write one package into `tree`.
fn package(staged: &Staged, format: Format, tree: &Path) -> Result<(), String> {
    let dir = package_dir(format, staged.arch);
    create_dir(&tree.join(&dir))?;
    let target = format!(
        "/out/{dir}/{}",
        file_name(format, &staged.version, staged.arch)
    );
    copy(
        &root().join("packaging/nfpm.yaml"),
        &staged.dir.join("nfpm.yaml"),
    )?;
    docker(&[
        "run",
        "--rm",
        "--network=none",
        // Goes into the RPM header as the build host.
        "--hostname=k9rs-build",
        &format!("--user={}", owner()?),
        &format!("--env=K9RS_ARCH={}", staged.arch.go()),
        &format!("--env=K9RS_VERSION={}", staged.version.package(format)),
        &format!("--env=K9RS_RELEASE={}", format.release()),
        &format!(
            "--env=SOURCE_DATE_EPOCH={}",
            epoch(&staged.dir.join("k9rs"))?
        ),
        &format!("--volume={}", volume(&staged.dir, "/stage:ro")?),
        &format!("--volume={}", volume(tree, "/out")?),
        "--workdir=/stage",
        NFPM,
        "package",
        "--packager",
        format.packager(),
        "--target",
        &target,
    ])
}

/// An image with the tools to index and sign one repository.
struct Tool {
    tag: &'static str,
    base: &'static str,
    install: &'static str,
    platform: Option<&'static str>,
    script: &'static str,
}

const DEB_TOOL: Tool = Tool {
    tag: "k9rs-pkgrepo-deb",
    base: DEBIAN,
    install: "apt-get update -qq && apt-get install -y -qq apt-utils gnupg openssl >/dev/null",
    platform: None,
    script: "deb.sh",
};

const TOOLS: [Tool; 4] = [
    DEB_TOOL,
    Tool {
        tag: "k9rs-pkgrepo-rpm",
        base: FEDORA,
        install: "dnf install -y -q createrepo_c rpm-sign gnupg2 >/dev/null",
        platform: None,
        script: "rpm.sh",
    },
    Tool {
        tag: "k9rs-pkgrepo-arch",
        base: ARCHLINUX,
        install: "true",
        platform: Some("linux/amd64"),
        script: "arch.sh",
    },
    Tool {
        tag: "k9rs-pkgrepo-apk",
        base: ALPINE,
        install: "apk add -q abuild openssl",
        platform: None,
        script: "apk.sh",
    },
];

impl Tool {
    /// Build the image. The tools are installed here, where there is a network
    /// and no key; the container that gets the key has no network.
    fn prepare(&self) -> Result<(), String> {
        use std::io::Write as _;
        let mut args = vec!["build", "--quiet", "--tag", self.tag];
        if let Some(platform) = self.platform {
            args.extend(["--platform", platform]);
        }
        args.push("-");
        let mut child = Command::new("docker")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot run docker: {e}"))?;
        let dockerfile = format!("FROM {}\nRUN {}\n", self.base, self.install);
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(dockerfile.as_bytes())
                .map_err(|e| format!("docker build: {e}"))?;
        }
        match child.wait() {
            Ok(s) if s.success() => Ok(()),
            _ => Err(format!("cannot build the {} image", self.tag)),
        }
    }

    /// Run a script of `packaging/pkgrepo` with no network, almost no
    /// capabilities, and the given volumes.
    fn run(&self, script: &str, volumes: &[String]) -> Result<(), String> {
        let scripts = volume(&root().join("packaging/pkgrepo"), "/scripts:ro")?;
        let mut args: Vec<String> = [
            "run",
            "--rm",
            "--network=none",
            "--cap-drop=ALL",
            // To read the caller's 0600 keys, write the tree and hand it back.
            "--cap-add=CHOWN",
            "--cap-add=DAC_OVERRIDE",
            "--cap-add=FOWNER",
            "--security-opt=no-new-privileges",
        ]
        .map(String::from)
        .to_vec();
        if let Some(platform) = self.platform {
            args.push(format!("--platform={platform}"));
        }
        for v in volumes.iter().chain([&scripts]) {
            args.push(format!("--volume={v}"));
        }
        // The first mount is the output: give it to the caller afterwards.
        let target = volumes
            .first()
            .and_then(|v| v.rsplit(':').next())
            .ok_or("no output volume")?;
        let command = format!(". /scripts/{script}; chown -R {} {target}", owner()?);
        args.extend([self.tag, "sh", "-euc", &command].map(String::from));
        docker(&args)
    }
}

/// Make the packages, indexes and signatures in the empty directory `tree`.
fn build_tree(
    staged: &[Staged],
    keys: &Path,
    tree: &Path,
    base_url: &str,
    keep: usize,
) -> Result<(), String> {
    create_dir(tree)?;
    if io(tree, fs::read_dir(tree))?.next().is_some() {
        return Err(format!("{} is not empty", tree.display()));
    }
    let versions: Vec<Version> = staged.iter().map(|s| s.version.clone()).collect();
    let mut packages = Vec::new();
    for format in Format::ALL {
        let kept = retain(format, versions.clone(), keep);
        for item in staged.iter().filter(|s| kept.contains(&s.version)) {
            package(item, format, tree)?;
            packages.push(Path::new(&package_dir(format, item.arch)).join(file_name(
                format,
                &item.version,
                item.arch,
            )));
        }
    }
    let repo = tree.join("rpm/k9rs.repo");
    io(&repo, fs::write(&repo, repo_file(base_url)))?;
    for tool in &TOOLS {
        tool.prepare()?;
        tool.run(
            tool.script,
            &[volume(tree, "/repo")?, volume(keys, "/keys:ro")?],
        )?;
    }
    let listed = retain(Format::Deb, versions, keep);
    let listed: Vec<String> = listed.iter().map(|v| v.full(Format::Deb)).collect();
    let list = tree.join("k9rs.versions");
    io(&list, fs::write(&list, listed.join("\n") + "\n"))?;

    let arches: BTreeSet<_> = staged.iter().map(|s| s.arch.name()).collect();
    let missing: Vec<String> = indexes(&arches)
        .into_iter()
        .map(PathBuf::from)
        .chain(packages)
        .filter(|f| !tree.join(f).is_file())
        .map(|f| f.display().to_string())
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "repository files are missing: {}",
            missing.join(", ")
        ))
    }
}

/// `--name value` pairs after the subcommand.
fn options<'a>(args: &'a [String], names: &[&str]) -> Result<Vec<Option<&'a str>>, String> {
    let mut values = vec![None; names.len()];
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let at = names.iter().position(|n| n == flag);
        let at = at.ok_or_else(|| format!("unknown option `{flag}`"))?;
        let value = rest.next().ok_or_else(|| format!("{flag} needs a value"))?;
        values[at] = Some(value.as_str());
    }
    Ok(values)
}

fn build(args: &[String]) -> Result<(), String> {
    let names = ["--releases", "--keys", "--out", "--base-url", "--keep"];
    let [from, keys, out, base_url, keep] = options(args, &names)?[..] else {
        return Err("internal: option count".into());
    };
    let (Some(from), Some(keys), Some(out)) = (from, keys, out) else {
        return Err("build needs --releases, --keys and --out".into());
    };
    let keep = match keep.map(str::parse) {
        None => KEEP,
        Some(Ok(n)) if n > 0 => n,
        Some(_) => return Err("--keep needs a number above 0".into()),
    };
    let work = crate::dist_assets::dir().map_err(|e| e.to_string())?;
    let work = work.with_file_name("pkgrepo").join("stage");
    fresh_dir(&work)?;
    let mut staged = Vec::new();
    // A repository is published for both architectures or not at all.
    for (version, release) in releases(Path::new(from), keep)? {
        for arch in Arch::ALL {
            staged.push(stage_release(&release, &version, arch, &work)?);
        }
    }
    build_tree(
        &staged,
        Path::new(keys),
        Path::new(out),
        base_url.unwrap_or(BASE_URL).trim_end_matches('/'),
        keep,
    )
}

/// Run `cargo xtask pkgrepo`.
pub fn run(args: &[String]) -> ExitCode {
    let result = match args.split_first() {
        Some((sub, rest)) if sub == "build" => build(rest),
        Some((sub, rest)) if sub == "verify" => verify::run(rest),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask pkgrepo: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_are_spelled_per_format() {
        let all = |text: &str| Format::ALL.map(|f| v(text).full(f));
        assert_eq!(all("v0.1.0"), ["0.1.0-1", "0.1.0-1", "0.1.0-1", "0.1.0-r0"]);
        assert_eq!(
            all("0.2.0-rc.1"),
            ["0.2.0~rc.1-1", "0.2.0~rc.1-1", "0.2.0rc1-1", "0.2.0_rc1-r0"]
        );
        assert_eq!(v("0.2.0-beta").package(Format::Deb), "0.2.0~beta");
        assert_eq!(v("0.2.0-beta").package(Format::Apk), "0.2.0_beta");
    }

    #[test]
    fn unpackageable_versions_are_refused() {
        for text in [
            "0.2",
            "0.2.0.1",
            "0.2.0+1",
            "0.2.0-dev.1",
            "0.2.0-rc.1.2",
            "0.x.0",
            "latest",
        ] {
            assert!(Version::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn prereleases_sort_below_their_release() {
        let order = [
            "0.1.0",
            "0.2.0-alpha.1",
            "0.2.0-beta.1",
            "0.2.0-rc.2",
            "0.2.0-rc.10",
            "0.2.0",
            "0.10.0",
        ];
        assert!(order.windows(2).all(|pair| v(pair[0]) < v(pair[1])));
    }

    #[test]
    fn file_names_follow_each_format() {
        let names = Format::ALL.map(|f| file_name(f, &v("0.1.0"), Arch::Aarch64));
        assert_eq!(
            names,
            [
                "k9rs_0.1.0-1_arm64.deb",
                "k9rs-0.1.0-1.aarch64.rpm",
                "k9rs-0.1.0-1-aarch64.pkg.tar.zst",
                "k9rs-0.1.0-r0.apk",
            ]
        );
    }

    #[test]
    fn layout() {
        let dirs = Format::ALL.map(|f| package_dir(f, Arch::X86_64));
        assert_eq!(
            dirs,
            [
                "deb/pool/main/k/k9rs",
                "rpm/x86_64",
                "arch/x86_64",
                "alpine/x86_64"
            ]
        );
        let files = indexes(&BTreeSet::from(["x86_64"]));
        for file in [
            "deb/dists/stable/InRelease",
            "deb/dists/stable/main/binary-amd64/Packages.gz",
            "rpm/x86_64/repodata/repomd.xml.asc",
            "arch/x86_64/k9rs.db.sig",
            "alpine/x86_64/APKINDEX.tar.gz",
        ] {
            assert!(files.iter().any(|f| f == file), "{file}");
        }
        assert!(
            !files
                .iter()
                .any(|f| f.contains("aarch64") || f.contains("arm64"))
        );
    }

    #[test]
    fn the_newest_releases_are_kept() {
        let all: Vec<_> = ["0.3.0", "0.1.0", "0.10.0", "0.2.0"].map(v).to_vec();
        assert_eq!(
            retain(Format::Deb, all.clone(), 2),
            [v("0.3.0"), v("0.10.0")]
        );
        assert_eq!(retain(Format::Apk, all.clone(), 9).len(), 4);
        assert_eq!(retain(Format::Arch, all, 5), [v("0.10.0")]);
    }

    #[test]
    fn archives_are_the_ones_dist_builds() {
        let manifest = include_str!("../../Cargo.toml");
        for arch in Arch::ALL {
            let target = format!("\"{}-unknown-linux-musl\"", arch.name());
            assert!(manifest.contains(&target), "{target}");
        }
    }

    #[test]
    fn the_package_licence_covers_the_crates() {
        let nfpm = include_str!("../../packaging/nfpm.yaml");
        let licence = nfpm.lines().find(|l| l.starts_with("license:")).unwrap();
        for entry in fs::read_dir(root().join("crates")).unwrap() {
            let manifest = fs::read_to_string(entry.unwrap().path().join("Cargo.toml")).unwrap();
            for line in manifest.lines().filter(|l| l.starts_with("license = ")) {
                for term in line.trim_end_matches('"').split(" AND ").skip(1) {
                    assert!(
                        licence.contains(&format!("AND {term}")),
                        "nfpm.yaml lacks {term}"
                    );
                }
            }
        }
    }

    /// The workflow holds signing keys: keep what it runs and reads fixed.
    #[test]
    fn the_workflow_pins_actions_and_names_only_its_secrets() {
        let workflow = include_str!("../../.github/workflows/package-repos.yml");
        let mut actions = 0;
        for line in workflow.lines().map(str::trim) {
            let Some(action) = line.trim_start_matches("- ").strip_prefix("uses:") else {
                continue;
            };
            let pin = action.split_once('@').map_or("", |(_, pin)| pin);
            let sha = pin.split_whitespace().next().unwrap_or_default();
            assert!(
                sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
                "{line}"
            );
            assert!(pin.contains("# "), "no version comment: {line}");
            actions += 1;
        }
        assert!(actions > 0);
        let mut secrets = BTreeSet::new();
        for (_, rest) in workflow
            .match_indices("secrets")
            .map(|(i, m)| (i, &workflow[i + m.len()..]))
        {
            if let Some(name) = rest.strip_prefix('.') {
                let end = name.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
                secrets.insert(&name[..end.unwrap_or(name.len())]);
            } else {
                assert!(!rest.starts_with(['[', ':']), "indirect use of secrets");
            }
        }
        assert_eq!(
            secrets,
            BTreeSet::from(["PKG_APK_RSA_PRIVATE_KEY", "PKG_GPG_PRIVATE_KEY"])
        );
    }
}
