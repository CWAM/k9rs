//! `cargo xtask pkgrepo verify`: use the repositories the way a user does, in
//! one container per distribution, over HTTP from another container.

use std::fs;
use std::path::{Path, PathBuf};

use super::{
    Arch, BASE_URL, DEB_TOOL, Format, KEEP, Staged, Version, build_tree, built_at, copy,
    copy_files, create_dir, docker, file_name, fresh_dir, io, options, owner, package_dir,
    repo_file, root, stage_files, volume,
};

/// The client documentation, whose set-up snippets are run as written.
const DOC: &str = include_str!("../../../docs/PACKAGES.md");
/// Serves the trees. `busybox:stable`.
const HTTPD: &str =
    "busybox@sha256:73aaf090f3d85aa34ee199857f03fa3a95c8ede2ffd4cc2cdb5b94e566b11662";
/// Builds the static binary, as `packaging/Dockerfile` does.
const RUST: &str = "rust:1.97-alpine";
/// A version below every real one, for the package that is upgraded from.
const OLDER: &str = "0.0.1";

/// A distribution, and how to operate its package manager.
struct Client {
    image: &'static str,
    format: Format,
    /// Which set-up snippet of the documentation.
    snippet: &'static str,
    /// Makes the minimal image behave like an installed system.
    prepare: &'static str,
    /// The installed version.
    installed: &'static str,
    /// The configuration files that name the repository.
    config: &'static str,
    upgrade: &'static str,
    files: &'static str,
    remove: &'static str,
    /// Succeeds if `$1` sorts below `$2`.
    older: &'static str,
}

const APT: Client = Client {
    image: "ubuntu:22.04",
    format: Format::Deb,
    snippet: "apt",
    prepare: "export DEBIAN_FRONTEND=noninteractive\n\
        echo 'APT::Get::Assume-Yes \"true\";' > /etc/apt/apt.conf.d/90k9rs\n\
        apt-get update -qq\n\
        apt-get install -qq curl ca-certificates > /dev/null",
    installed: "dpkg-query -W -f '${Version}' k9rs",
    config: "/etc/apt/sources.list.d/k9rs.list",
    upgrade: "apt-get update\napt-get upgrade",
    files: "dpkg -L k9rs",
    remove: "apt-get remove k9rs",
    older: "dpkg --compare-versions \"$1\" lt \"$2\"",
};

const CLIENTS: [Client; 6] = [
    APT,
    Client {
        image: "debian:stable",
        ..APT
    },
    Client {
        image: "fedora:latest",
        format: Format::Rpm,
        snippet: "dnf",
        prepare: "echo assumeyes=True >> /etc/dnf/dnf.conf",
        installed: "rpm -q --qf '%{VERSION}-%{RELEASE}' k9rs",
        config: "/etc/yum.repos.d/k9rs.repo",
        upgrade: "dnf --refresh upgrade k9rs",
        files: "rpm -ql k9rs",
        remove: "dnf remove k9rs",
        older: "test \"$(rpm --eval \"%{lua:print(rpm.vercmp('$1', '$2'))}\")\" = -1",
    },
    Client {
        image: "opensuse/tumbleweed",
        format: Format::Rpm,
        snippet: "zypper",
        prepare: "zypper() { command zypper --non-interactive --gpg-auto-import-keys \"$@\"; }",
        installed: "rpm -q --qf '%{VERSION}-%{RELEASE}' k9rs",
        config: "/etc/zypp/repos.d/*.repo",
        upgrade: "zypper refresh k9rs\nzypper update k9rs",
        files: "rpm -ql k9rs",
        remove: "zypper remove k9rs",
        older: "test \"$(rpm --eval \"%{lua:print(rpm.vercmp('$1', '$2'))}\")\" = -1",
    },
    Client {
        image: "archlinux:base",
        format: Format::Arch,
        snippet: "pacman",
        // The sandbox needs Landlock, which emulation does not offer.
        prepare: "pacman-key --init > /dev/null 2>&1\n\
            pacman-key --populate archlinux > /dev/null 2>&1\n\
            pacman() { command pacman --noconfirm --disable-sandbox \"$@\"; }",
        installed: "pacman -Q k9rs | cut -d ' ' -f 2",
        config: "/etc/pacman.conf",
        upgrade: "pacman -Syu",
        files: "pacman -Qlq k9rs",
        remove: "pacman -R k9rs",
        older: "test \"$(vercmp \"$1\" \"$2\")\" = -1",
    },
    Client {
        image: "alpine:3.23",
        format: Format::Apk,
        snippet: "apk",
        prepare: ":",
        installed: "apk list --installed k9rs 2> /dev/null | cut -d ' ' -f 1 | sed 's/^k9rs-//'",
        config: "/etc/apk/repositories",
        upgrade: "apk update\napk upgrade",
        files: "apk info -L k9rs | sed 's,^,/,'",
        remove: "apk del k9rs",
        older: "test \"$(apk version -t \"$1\" \"$2\")\" = '<'",
    },
];

impl Client {
    /// pacman's image, and so its package, is amd64 only.
    fn arch(&self) -> Arch {
        if self.format == Format::Arch {
            Arch::X86_64
        } else {
            Arch::host()
        }
    }

    fn run(&self, network: &str, script: &str) -> Result<(), String> {
        docker(&[
            "run",
            "--rm",
            &format!("--network={network}"),
            &format!("--platform=linux/{}", self.arch().go()),
            self.image,
            "sh",
            "-euc",
            script,
        ])
    }

    /// The documented commands, against the repository at `url`.
    fn commands(&self, url: &str, fingerprint: &str) -> Result<String, String> {
        Ok(snippet(DOC, self.snippet)?
            .replace(BASE_URL, url)
            .replace("<FINGERPRINT>", fingerprint))
    }

    /// What comes before the documented commands.
    fn preamble(&self) -> String {
        format!("sudo() {{ \"$@\"; }}\n{}", self.prepare)
    }

    fn setup(&self, url: &str, fingerprint: &str) -> Result<String, String> {
        Ok(format!(
            "{}\n{}",
            self.preamble(),
            self.commands(url, fingerprint)?
        ))
    }

    /// The set-up must not install anything from a repository whose signatures
    /// do not match the trusted key. Any of its commands may fail.
    fn refusal(&self, url: &str, fingerprint: &str) -> Result<String, String> {
        Ok(format!(
            "{}\nset +e\n{}\ntest ! -e /usr/bin/k9rs",
            self.preamble(),
            self.commands(url, fingerprint)?
        ))
    }

    fn check(&self, version: &str) -> String {
        format!(
            "got=$({})\necho \"installed: $got\"\ntest \"$got\" = '{version}'\nk9rs --version",
            self.installed
        )
    }

    fn removal(&self) -> String {
        format!("{}\ntest ! -e /usr/bin/k9rs", self.remove)
    }

    /// Install from `/old`, upgrade from `/new`, remove.
    fn lifecycle(&self, fingerprint: &str, new: &Version) -> Result<String, String> {
        let old = Version::parse(OLDER)?;
        let mut steps = vec![
            self.setup("http://repo/old", fingerprint)?,
            self.check(&old.full(self.format)),
            "echo '--- a new release is published'".into(),
            format!("sed -i 's,//repo/old,//repo/new,g' {}", self.config),
            self.upgrade.into(),
            self.check(&new.full(self.format)),
            format!("{} > /tmp/files", self.files),
        ];
        for file in [
            "/usr/share/doc/k9rs/COPYING",
            "/usr/share/doc/k9rs/NOTICE",
            "/usr/share/doc/k9rs/THIRD-PARTY-LICENSES.md",
            "/usr/share/man/man1/k9rs.1.gz",
            "/usr/share/bash-completion/completions/k9rs",
        ] {
            steps.push(format!("grep -qx '{file}' /tmp/files"));
        }
        steps.push(self.removal());
        Ok(steps.join("\n"))
    }

    /// Check that this format's own comparison sorts prereleases as intended.
    fn ordering(&self) -> Result<String, String> {
        let order = [
            "0.1.0",
            "0.2.0-alpha.1",
            "0.2.0-rc.1",
            "0.2.0-rc.2",
            "0.2.0-rc.10",
            "0.2.0",
        ];
        let mut script = format!("older() {{ {}; }}", self.older);
        for pair in order.windows(2) {
            let low = Version::parse(pair[0])?.full(self.format);
            let high = Version::parse(pair[1])?.full(self.format);
            script = format!("{script}\nolder '{low}' '{high}'");
        }
        Ok(script)
    }
}

/// The fenced block that follows `<!-- pkgrepo:NAME -->`.
fn snippet(doc: &str, name: &str) -> Result<String, String> {
    let marker = format!("<!-- pkgrepo:{name} -->\n```sh\n");
    let from = doc.split_once(&marker).map(|(_, rest)| rest);
    from.and_then(|rest| rest.split_once("\n```"))
        .map(|(body, _)| body.to_owned())
        .ok_or_else(|| format!("docs/PACKAGES.md has no `{name}` snippet"))
}

/// Deletes the throwaway keys, however the run ends.
struct Keys(PathBuf);

impl Keys {
    fn generate(dir: PathBuf) -> Result<Self, String> {
        fresh_dir(&dir)?;
        let keys = Self(dir);
        DEB_TOOL.prepare()?;
        DEB_TOOL.run("keygen.sh", &[volume(&keys.0, "/keys")?])?;
        Ok(keys)
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            eprintln!("xtask pkgrepo: delete {} yourself: {e}", self.0.display());
        }
    }
}

/// An HTTP server for `dir` on a private Docker network, under the name `repo`.
struct Server {
    network: String,
}

impl Server {
    fn start(dir: &Path) -> Result<Self, String> {
        let server = Self {
            network: format!("k9rs-pkgrepo-{}", std::process::id()),
        };
        docker(&["network", "create", &server.network])?;
        docker(&[
            "run",
            "--detach",
            "--rm",
            &format!("--name={}", server.network),
            &format!("--network={}", server.network),
            "--network-alias=repo",
            &format!("--volume={}", volume(dir, "/srv:ro")?),
            HTTPD,
            "httpd",
            "-f",
            "-h",
            "/srv",
        ])?;
        Ok(server)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        for args in [["rm", "--force"], ["network", "rm"]] {
            if let Err(e) = docker(&[args[0], args[1], &self.network]) {
                eprintln!("xtask pkgrepo: {e}");
            }
        }
    }
}

/// Build the static binary for `arch` in a container, from this checkout.
fn binary(arch: Arch, work: &Path) -> Result<PathBuf, String> {
    let target = work.join(format!("build-{}", arch.name()));
    let cargo = work.join(format!("cargo-{}", arch.name()));
    create_dir(&target)?;
    create_dir(&cargo)?;
    // ring and psm compile C and assembly, hence build-base.
    let command = format!(
        "apk add -q build-base\n\
         cargo build --release --locked --package k9rs --bin k9rs\n\
         chown -R {} /target /cargo",
        owner()?
    );
    docker(&[
        "run",
        "--rm",
        &format!("--platform=linux/{}", arch.go()),
        "--env=CARGO_TARGET_DIR=/target",
        "--env=CARGO_HOME=/cargo",
        // The toolchain is in the image; only its proxies move with CARGO_HOME.
        "--env=RUSTUP_HOME=/usr/local/rustup",
        &format!("--volume={}", volume(&root(), "/src:ro")?),
        &format!("--volume={}", volume(&target, "/target")?),
        &format!("--volume={}", volume(&cargo, "/cargo")?),
        "--workdir=/src",
        RUST,
        "sh",
        "-euc",
        &command,
    ])?;
    Ok(target.join("release/k9rs"))
}

/// The static binaries `verify` needs, and this checkout's completions and man
/// pages.
fn binaries(work: &Path) -> Result<Vec<(Arch, PathBuf)>, String> {
    // Both write below the target directory; `stage_files` fails if they did not.
    let _ = crate::completions::run();
    let _ = crate::man::run();
    let arches: &[Arch] = if Arch::host() == Arch::X86_64 {
        &[Arch::X86_64]
    } else {
        &[Arch::Aarch64, Arch::X86_64]
    };
    arches
        .iter()
        .map(|&arch| Ok((arch, binary(arch, work)?)))
        .collect()
}

/// This checkout staged in `dir` as a release of each of `versions`.
fn stage_checkout(
    binaries: &[(Arch, PathBuf)],
    versions: &[&str],
    dir: &Path,
) -> Result<Vec<Staged>, String> {
    let assets = crate::dist_assets::dir().map_err(|e| e.to_string())?;
    let (completions, man) = (assets.join("completions"), assets.join("man"));
    let mut staged = Vec::new();
    for (arch, built) in binaries {
        for version in versions {
            let dir = dir.join(format!("{version}-{}", arch.name()));
            fresh_dir(&dir)?;
            io(built, fs::copy(built, dir.join("k9rs")))?;
            stage_files(&dir, &[&root()], &completions, &man, built_at(built)?)?;
            staged.push(Staged {
                version: Version::parse(version)?,
                arch: *arch,
                dir,
            });
        }
    }
    Ok(staged)
}

/// The packages of the older release must come out byte for byte the same when
/// it is published again beside a newer one, or caches serve stale files.
fn check_reproducible(old: &Path, new: &Path) -> Result<(), String> {
    let version = Version::parse(OLDER)?;
    // pacman keeps one version, so its older package is not in the new tree.
    for format in [Format::Deb, Format::Rpm, Format::Apk] {
        let file = Path::new(&package_dir(format, Arch::host())).join(file_name(
            format,
            &version,
            Arch::host(),
        ));
        let read = |tree: &Path| io(&tree.join(&file), fs::read(tree.join(&file)));
        if read(old)? != read(new)? {
            return Err(format!("{} differs between two builds", file.display()));
        }
    }
    println!("rebuilt deb, rpm and apk packages are byte-identical");
    Ok(())
}

fn fingerprint(tree: &Path) -> Result<String, String> {
    let file = tree.join("k9rs.fingerprint");
    Ok(io(&file, fs::read_to_string(&file))?.trim().to_owned())
}

/// Run `script` for every client and report all results.
fn each_client(
    what: &str,
    network: &str,
    script: impl Fn(&Client) -> Result<String, String>,
) -> Result<(), String> {
    let mut results = Vec::new();
    for client in &CLIENTS {
        println!("\n==> {what}: {} ({})", client.image, client.arch().name());
        let passed = client.run(network, &script(client)?);
        if let Err(e) = &passed {
            eprintln!("{e}");
        }
        results.push((client, passed.is_ok()));
    }
    println!("\n{what}:");
    for (client, passed) in &results {
        let outcome = if *passed { "ok" } else { "FAILED" };
        println!(
            "  {:<22} {:<8} {outcome}",
            client.image,
            client.arch().name()
        );
    }
    if results.iter().all(|(_, passed)| *passed) {
        Ok(())
    } else {
        Err(format!("{what} failed"))
    }
}

/// The full test: build, publish twice, and use it as a user would.
fn from_checkout(work: &Path) -> Result<(), String> {
    let binaries = binaries(work)?;
    let current = env!("CARGO_PKG_VERSION");
    let new_version = Version::parse(current)?;
    // Staged twice, as two publishes would: the older packages must not change.
    let older = stage_checkout(&binaries, &[OLDER], &work.join("stage-old"))?;
    let staged = stage_checkout(&binaries, &[OLDER, current], &work.join("stage-new"))?;
    let serve = work.join("serve");
    fresh_dir(&serve)?;
    let (old, new, forged) = (serve.join("old"), serve.join("new"), serve.join("forged"));
    {
        let keys = Keys::generate(work.join("keys"))?;
        build_tree(&older, &keys.0, &old, "http://repo/old", KEEP)?;
        build_tree(&staged, &keys.0, &new, "http://repo/new", KEEP)?;
        // Signed by someone else's key, but offering the real public keys.
        let other = Keys::generate(work.join("other-keys"))?;
        build_tree(&staged, &other.0, &forged, "http://repo/forged", KEEP)?;
        for key in ["k9rs.asc", "alpine/k9rs.rsa.pub"] {
            copy(&new.join(key), &forged.join(key))?;
        }
    }
    check_reproducible(&old, &new)?;
    let print = fingerprint(&new)?;
    let server = Server::start(&serve)?;
    each_client("version ordering", "none", Client::ordering)?;
    each_client("install, upgrade, remove", &server.network, |client| {
        client.lifecycle(&print, &new_version)
    })?;
    each_client("a forged signature is refused", &server.network, |client| {
        client.refusal("http://repo/forged", &print)
    })
}

/// Check a tree built for publishing: every client installs its newest release.
fn built_tree(tree: &Path, work: &Path) -> Result<(), String> {
    let serve = work.join("serve");
    fresh_dir(&serve)?;
    copy_tree(tree, &serve.join("repo"))?;
    let repo = serve.join("repo/rpm/k9rs.repo");
    io(&repo, fs::write(&repo, repo_file("http://repo/repo")))?;
    let list = tree.join("k9rs.versions");
    let versions = io(&list, fs::read_to_string(&list))?;
    let newest = versions.lines().last().ok_or("k9rs.versions is empty")?;
    let newest = newest.rsplit_once('-').map_or(newest, |(v, _)| v);
    let newest = Version::parse(&newest.replace('~', "-"))?;
    let print = fingerprint(tree)?;
    let server = Server::start(&serve)?;
    each_client("install and remove", &server.network, |client| {
        Ok([
            client.setup("http://repo/repo", &print)?,
            client.check(&newest.full(client.format)),
            client.removal(),
        ]
        .join("\n"))
    })
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    copy_files(from, to)?;
    for entry in io(from, fs::read_dir(from))? {
        let path = io(from, entry)?.path();
        if let Some(name) = path.file_name().filter(|_| path.is_dir()) {
            copy_tree(&path, &to.join(name))?;
        }
    }
    Ok(())
}

/// Run `cargo xtask pkgrepo verify`.
pub(super) fn run(args: &[String]) -> Result<(), String> {
    let [tree] = options(args, &["--tree"])?[..] else {
        return Err("internal: option count".into());
    };
    // Ctrl-C reaches the docker children too: they fail, and the guards clean up.
    ctrlc::set_handler(|| {}).map_err(|e| e.to_string())?;
    let work = crate::dist_assets::dir().map_err(|e| e.to_string())?;
    let work = work.with_file_name("pkgrepo");
    create_dir(&work)?;
    match tree {
        Some(tree) => built_tree(Path::new(tree), &work),
        None => from_checkout(&work),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_client_has_a_documented_snippet() {
        for client in &CLIENTS {
            let setup = client.setup("http://repo/x", "ABCD").unwrap();
            assert!(setup.contains("http://repo/x"), "{}", client.image);
            assert!(!setup.contains(BASE_URL) && !setup.contains("<FINGERPRINT>"));
        }
    }
}
