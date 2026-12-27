//! Copy files between a pod and this machine over a native tar stream on exec
//! (k9s ask #658). The container needs a `tar` binary, as with `kubectl cp`.
//!
//! What comes out of a container is untrusted: see [`extract`] for the path
//! rules. Regular files, directories and symlinks are copied (a symlink as a
//! symlink, as `tar` does); hard links and special files are skipped and
//! reported in [`CopyStats::skipped`], as are downloaded symlinks that would
//! lead out of the copy.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use k8s_openapi::api::core::v1::Pod;
use kube::Client;
use kube::api::{Api, AttachParams, AttachedProcess};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::exec::{ExitStatus, classify_kube_error};

/// GNU tar reads pipes in records of this size.
const RECORD: u64 = 10 * 1024;
const CHUNK: usize = 32 * 1024;

/// A container to copy from or to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodTarget {
    /// Namespace.
    pub ns: String,
    /// Pod name.
    pub pod: String,
    /// Container name.
    pub container: String,
}

/// What a copy moved.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyStats {
    /// Regular files copied.
    pub files: u64,
    /// Bytes of file content copied.
    pub bytes: u64,
    /// Symlinks copied.
    pub links: u64,
    /// Entries left out (devices, links leading out of the copy, …).
    pub skipped: Vec<String>,
}

/// Why a copy failed.
#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    /// There is no `tar` in the container.
    #[error("container {0} has no `tar` binary, which copying needs")]
    NoTar(String),
    /// The archive tried to write outside the destination.
    #[error("refusing unsafe path in the archive: {0}")]
    Unsafe(String),
    /// The remote command failed.
    #[error("{0}")]
    Remote(String),
    /// A local file problem.
    #[error("{0}")]
    Local(String),
    /// The API server refused.
    #[error("{0}")]
    Api(String),
}

fn local(what: &Path) -> impl FnOnce(io::Error) -> CopyError + '_ {
    move |e| CopyError::Local(format!("{}: {e}", what.display()))
}

/// Split a remote path into the directory to run `tar -C` in and the entry name.
pub fn split_remote(path: &str) -> Result<(String, String), CopyError> {
    let trimmed = path.trim_end_matches('/');
    let (dir, name) = match trimmed.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some((dir, name)) => (dir, name),
        None => (".", trimmed),
    };
    if name.is_empty() || name == "." || name == ".." {
        return Err(CopyError::Remote(format!(
            "{path:?} does not name a file or directory"
        )));
    }
    Ok((dir.to_owned(), name.to_owned()))
}

/// The normal components of an archive path: absolute paths and `..` are refused.
fn safe_parts(path: &Path) -> Result<Vec<&std::ffi::OsStr>, CopyError> {
    let mut out = Vec::new();
    for c in path.components() {
        match c {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            _ => return Err(CopyError::Unsafe(path.display().to_string())),
        }
    }
    Ok(out)
}

/// `true` if something at or between `root` and `path` is a symlink, so that
/// writing there could leave the destination.
fn crosses_symlink(root: &Path, path: &Path) -> bool {
    path.ancestors()
        .take_while(|p| p.starts_with(root))
        .any(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()))
}

/// May a symlink `depth` directories below the destination point at `to`
/// without leading out of it? `..` is only accepted at the start: after a name
/// that is itself a link, it would not go where it reads.
fn stays_inside(to: &Path, depth: usize) -> bool {
    let (mut up, mut down) = (0, false);
    for c in to.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if !down => up += 1,
            Component::Normal(_) => down = true,
            _ => return false,
        }
    }
    up <= depth
}

/// Make `at` a symlink to `to`, replacing a file or link but not a directory.
/// `false` if it could not be one.
fn make_link(root: &Path, at: &Path, to: &Path) -> Result<bool, CopyError> {
    let Some(parent) = at.parent() else {
        return Ok(false);
    };
    // Where `..` leads from is only known if no parent is itself a link.
    if parent.starts_with(root) && crosses_symlink(root, parent) {
        return Ok(false);
    }
    fs::create_dir_all(parent).map_err(local(parent))?;
    match fs::symlink_metadata(at) {
        Ok(m) if m.is_dir() => return Ok(false),
        Ok(_) => fs::remove_file(at).map_err(local(at))?,
        Err(_) => {}
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(to, at).map_err(local(at))?;
        Ok(true)
    }
    // Windows links need privileges and a known target type.
    #[cfg(not(unix))]
    {
        let _ = to;
        Ok(false)
    }
}

/// Unpack `archive`, whose entries must all be `name` or below it, to `dest`
/// (which takes `name`'s place).
///
/// Absolute paths, `..`, and entries outside `name` abort the extraction.
/// Nothing is written through a symlink, and a file appears under its name only
/// once it is complete. Symlinks are made after everything else, and only if
/// they are relative and stay inside `dest`.
pub fn extract(
    archive: impl Read,
    name: &str,
    dest: &Path,
    progress: &AtomicU64,
) -> Result<CopyStats, CopyError> {
    let bad = |e: io::Error| CopyError::Remote(format!("broken archive: {e}"));
    let mut stats = CopyStats::default();
    let mut seen = false;
    let mut links = Vec::new();
    let mut archive = tar::Archive::new(archive);
    for entry in archive.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        let path = entry.path().map_err(bad)?.into_owned();
        let parts = safe_parts(&path)?;
        let Some((first, rest)) = parts.split_first() else {
            continue;
        };
        if *first != name {
            return Err(CopyError::Unsafe(path.display().to_string()));
        }
        seen = true;
        let mut target = dest.to_path_buf();
        target.extend(rest);
        let kind = entry.header().entry_type();
        if kind.is_symlink() {
            let to = entry
                .link_name()
                .map_err(bad)?
                .map(std::borrow::Cow::into_owned);
            match to {
                Some(to) if !rest.is_empty() && stays_inside(&to, rest.len() - 1) => {
                    links.push((path, target, to));
                }
                _ => stats.skipped.push(path.display().to_string()),
            }
            continue;
        }
        if !(kind.is_dir() || kind.is_file()) {
            stats.skipped.push(path.display().to_string());
            continue;
        }
        if crosses_symlink(dest, &target) {
            return Err(CopyError::Unsafe(format!(
                "{} would be written through a local symlink",
                path.display()
            )));
        }
        if kind.is_dir() {
            fs::create_dir_all(&target).map_err(local(&target))?;
            continue;
        }
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(local(parent))?;
        // Only Unix sets anything on the builder.
        #[cfg_attr(not(unix), expect(unused_mut))]
        let mut staged = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Permission bits only (never setuid, setgid or sticky), asked
            // for at creation so that the umask applies, as with `tar`.
            let mode = entry.header().mode().unwrap_or(0o644) & 0o777;
            staged.permissions(fs::Permissions::from_mode(mode));
        }
        let mut file = staged.tempfile_in(parent).map_err(local(parent))?;
        let size = entry.header().size().map_err(bad)?;
        let mut buf = vec![0; CHUNK];
        let mut got = 0;
        loop {
            let n = entry.read(&mut buf).map_err(bad)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(local(&target))?;
            got += n as u64;
            progress.fetch_add(n as u64, Ordering::Relaxed);
        }
        if got != size {
            return Err(CopyError::Remote("the archive ended early".into()));
        }
        file.persist(&target)
            .map_err(|e| CopyError::Local(format!("{}: {}", target.display(), e.error)))?;
        stats.files += 1;
        stats.bytes += got;
    }
    if !seen {
        return Err(CopyError::Remote(format!("{name}: nothing was received")));
    }
    for (path, at, to) in links {
        if make_link(dest, &at, &to)? {
            stats.links += 1;
        } else {
            stats.skipped.push(path.display().to_string());
        }
    }
    // Drain the padding so the sender is not cut off.
    io::copy(&mut archive.into_inner(), &mut io::sink()).map_err(bad)?;
    Ok(stats)
}

struct Counting<'a, R> {
    inner: R,
    total: &'a AtomicU64,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.total.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

struct Padded<W> {
    inner: W,
    written: u64,
}

impl<W: Write> Write for Padded<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Pack the file or directory `source` as the entry `name`, padded to a whole
/// tar record. Symlinks below `source` go as symlinks; special files are
/// skipped.
pub fn pack(
    out: impl Write,
    source: &Path,
    name: &str,
    progress: &AtomicU64,
) -> Result<CopyStats, CopyError> {
    let sent = |e: io::Error| CopyError::Remote(format!("sending the archive: {e}"));
    let mut stats = CopyStats::default();
    let mut tar = tar::Builder::new(Padded {
        inner: out,
        written: 0,
    });
    let mut todo = vec![(source.to_path_buf(), PathBuf::from(name))];
    while let Some((path, entry)) = todo.pop() {
        // The path the user named may be a link; links below it are not followed.
        let meta = if path == source {
            fs::metadata(&path)
        } else {
            fs::symlink_metadata(&path)
        }
        .map_err(local(&path))?;
        let mut header = tar::Header::new_gnu();
        header.set_metadata_in_mode(&meta, tar::HeaderMode::Complete);
        header.set_uid(0);
        header.set_gid(0);
        if meta.is_dir() {
            header.set_size(0);
            tar.append_data(&mut header, &entry, io::empty())
                .map_err(sent)?;
            for child in fs::read_dir(&path).map_err(local(&path))? {
                let child = child.map_err(local(&path))?;
                todo.push((child.path(), entry.join(child.file_name())));
            }
        } else if meta.is_file() {
            let file = fs::File::open(&path).map_err(local(&path))?;
            let len = meta.len();
            header.set_size(len);
            // A file that changes meanwhile must not corrupt the stream.
            let body = file.chain(io::repeat(0)).take(len);
            let body = Counting {
                inner: body,
                total: progress,
            };
            tar.append_data(&mut header, &entry, body).map_err(sent)?;
            stats.files += 1;
            stats.bytes += len;
        } else if meta.is_symlink() {
            let to = fs::read_link(&path).map_err(local(&path))?;
            header.set_size(0);
            tar.append_link(&mut header, &entry, to).map_err(sent)?;
            stats.links += 1;
        } else {
            stats.skipped.push(path.display().to_string());
        }
    }
    let mut out = tar.into_inner().map_err(sent)?;
    let pad = (RECORD - out.written % RECORD) % RECORD;
    io::copy(&mut io::repeat(0).take(pad), &mut out).map_err(sent)?;
    out.flush().map_err(sent)?;
    Ok(stats)
}

/// Blocking reader over chunks from the async side.
struct ChannelReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: io::Cursor<Vec<u8>>,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = Read::read(&mut self.buf, out)?;
            if n > 0 || out.is_empty() {
                return Ok(n);
            }
            match self.rx.blocking_recv() {
                Some(chunk) => self.buf = io::Cursor::new(chunk),
                None => return Ok(0),
            }
        }
    }
}

/// Blocking writer handing chunks to the async side.
struct ChannelWriter(mpsc::Sender<Vec<u8>>);

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(CHUNK);
        self.0
            .blocking_send(buf[..n].to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Aborts the exec connection if the copy is dropped (cancelled).
struct Process(AttachedProcess);

impl Drop for Process {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn exec(
    client: &Client,
    target: &PodTarget,
    command: Vec<String>,
    stdin: bool,
) -> Result<Process, CopyError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), &target.ns);
    let params = AttachParams {
        stdin,
        stdout: true,
        stderr: true,
        tty: false,
        container: Some(target.container.clone()),
        max_stdin_buf_size: Some(CHUNK * 2),
        max_stdout_buf_size: Some(CHUNK * 2),
        max_stderr_buf_size: Some(CHUNK * 2),
    };
    api.exec(&target.pod, command, &params)
        .await
        .map(Process)
        .map_err(|e| CopyError::Api(classify_kube_error(e).to_string()))
}

async fn read_text(stream: Option<impl tokio::io::AsyncRead + Unpin>) -> String {
    let mut out = Vec::new();
    if let Some(s) = stream {
        // Bounded: it is only an error message. The rest is drained.
        let mut s = s;
        let _ = (&mut s).take(8 * 1024).read_to_end(&mut out).await;
        let _ = tokio::io::copy(&mut s, &mut tokio::io::sink()).await;
    }
    String::from_utf8_lossy(&out).trim().to_owned()
}

/// Turn how the remote command ended into an error.
fn check(target: &PodTarget, status: ExitStatus, stderr: &str) -> Result<(), CopyError> {
    let (code, message) = match status {
        ExitStatus::Success => return Ok(()),
        ExitStatus::Code(c) => (Some(c), String::new()),
        ExitStatus::Failed(m) => (None, m),
    };
    let text = format!("{message} {stderr}");
    let missing = code == Some(127)
        || text.contains("executable file not found")
        || (text.contains("tar") && text.contains("stat /") && text.contains("no such file"));
    if missing {
        return Err(CopyError::NoTar(target.container.clone()));
    }
    Err(CopyError::Remote(match (stderr.is_empty(), code) {
        (false, _) => format!("tar: {}", stderr.lines().next().unwrap_or_default()),
        (true, Some(c)) => format!("tar exited with status {c}"),
        (true, None) => message,
    }))
}

async fn finish(process: &mut Process) -> ExitStatus {
    let status = process.0.take_status();
    match status {
        Some(s) => match s.await {
            Some(s) => ExitStatus::from_status(&s),
            None => ExitStatus::Failed("no exit status from the server".into()),
        },
        None => ExitStatus::Failed("no exit status from the server".into()),
    }
}

/// Where a download of `name` to `local` ends up: inside `local` if that is an
/// existing directory or ends with a separator, else at `local` itself.
pub fn download_destination(local: &Path, name: &str) -> PathBuf {
    if local.is_dir() || local.as_os_str().to_string_lossy().ends_with('/') {
        local.join(name)
    } else {
        local.to_path_buf()
    }
}

/// Copy the file or directory `remote` of the container to `local_path`.
/// `progress` counts file bytes; drop the future to cancel.
pub async fn download(
    client: &Client,
    target: &PodTarget,
    remote: &str,
    local_path: &Path,
    progress: Arc<AtomicU64>,
) -> Result<CopyStats, CopyError> {
    let (dir, name) = split_remote(remote)?;
    let dest = download_destination(local_path, &name);
    let arg = if name.starts_with('-') {
        format!("./{name}")
    } else {
        name.clone()
    };
    let command = ["tar", "cf", "-", "-C", &dir, &arg]
        .map(str::to_owned)
        .to_vec();
    let mut process = exec(client, target, command, false).await?;
    let mut stdout = process
        .0
        .stdout()
        .ok_or_else(|| CopyError::Api("no stdout stream".into()))?;
    let stderr = process.0.stderr();
    let (tx, rx) = mpsc::channel(4);
    let unpack = tokio::task::spawn_blocking(move || {
        let reader = ChannelReader {
            rx,
            buf: io::Cursor::default(),
        };
        extract(reader, &name, &dest, &progress)
    });
    let pump = async move {
        let mut buf = vec![0; CHUNK];
        loop {
            match stdout.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).await.is_err() {
                        // Extraction gave up; keep draining so `tar` can exit.
                        let _ = tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await;
                        break;
                    }
                }
            }
        }
    };
    let status = finish(&mut process);
    let ((), errors, status) = tokio::join!(pump, read_text(stderr), status);
    let unpacked = unpack
        .await
        .map_err(|e| CopyError::Local(format!("extraction failed: {e}")))?;
    match unpacked {
        Err(e @ (CopyError::Unsafe(_) | CopyError::Local(_))) => Err(e),
        other => check(target, status, &errors).and(other),
    }
}

/// Is `path` a directory in the container? Unknown (no `test`) counts as no.
async fn is_remote_dir(client: &Client, target: &PodTarget, path: &str) -> bool {
    let command = ["test", "-d", path].map(str::to_owned).to_vec();
    let Ok(mut process) = exec(client, target, command, false).await else {
        return false;
    };
    let (out, err) = (process.0.stdout(), process.0.stderr());
    let status = finish(&mut process);
    let (_, _, status) = tokio::join!(read_text(out), read_text(err), status);
    status.success()
}

/// Run `argv` in the container to completion.
async fn run_tool(client: &Client, target: &PodTarget, argv: &[&str]) -> Result<(), ToolError> {
    let command = argv.iter().map(|a| (*a).to_owned()).collect();
    let mut process = exec(client, target, command, false)
        .await
        .map_err(ToolError::Other)?;
    let (out, stderr) = (process.0.stdout(), process.0.stderr());
    let status = finish(&mut process);
    let (_, errors, status) = tokio::join!(read_text(out), read_text(stderr), status);
    let tool = argv.first().copied().unwrap_or_default();
    let why = match status {
        ExitStatus::Success => return Ok(()),
        ExitStatus::Code(127) => return Err(ToolError::Missing),
        ExitStatus::Failed(m) if m.contains("executable file not found") => {
            return Err(ToolError::Missing);
        }
        ExitStatus::Failed(m) => m,
        ExitStatus::Code(c) => format!("exited with status {c}"),
    };
    let why = errors.lines().next().map_or(why, str::to_owned);
    Err(ToolError::Other(CopyError::Remote(format!(
        "{tool}: {why}"
    ))))
}

enum ToolError {
    /// The container has no such program.
    Missing,
    Other(CopyError),
}

impl ToolError {
    fn into_copy(self, tool: &str) -> CopyError {
        match self {
            Self::Missing => CopyError::Remote(format!("the container has no `{tool}`")),
            Self::Other(e) => e,
        }
    }
}

/// The temporary directory an upload is unpacked into. Dropping it before
/// [`Staging::remove`] (a cancelled upload) removes it in the background.
struct Staging {
    client: Client,
    target: PodTarget,
    path: String,
    armed: bool,
}

impl Staging {
    /// Make one inside `dir`; `None` if the container cannot (no `mkdir`).
    async fn create(
        client: &Client,
        target: &PodTarget,
        dir: &str,
    ) -> Result<Option<Self>, CopyError> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "{:x}-{:x}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        // Armed before the call: it may succeed although we stop waiting.
        let mut staging = Self {
            client: client.clone(),
            target: target.clone(),
            path: format!("{}/.k9rs-upload-{unique}", dir.trim_end_matches('/')),
            armed: true,
        };
        match run_tool(client, target, &["mkdir", &staging.path]).await {
            Ok(()) => Ok(Some(staging)),
            Err(e) => {
                staging.armed = false;
                match e {
                    ToolError::Missing => Ok(None),
                    ToolError::Other(e) => Err(e),
                }
            }
        }
    }

    /// Move the unpacked `name` to `dir/name`. A directory that already exists
    /// there is merged into, as `tar` would have done.
    async fn commit(&self, dir: &str, name: &str, is_dir: bool) -> Result<(), CopyError> {
        let from = format!("{}/{name}", self.path);
        let to = format!("{}/{name}", dir.trim_end_matches('/'));
        let exists_as_dir = is_remote_dir(&self.client, &self.target, &to).await;
        let contents = format!("{from}/.");
        let argv: [&str; 4] = match (is_dir, exists_as_dir) {
            (true, true) => ["cp", "-Rp", &contents, &to],
            (false, true) => {
                return Err(CopyError::Remote(format!("{to} is a directory")));
            }
            _ => ["mv", "-f", &from, &to],
        };
        run_tool(&self.client, &self.target, &argv)
            .await
            .map_err(|e| e.into_copy(argv[0]))
    }

    async fn remove(mut self) {
        self.armed = false;
        remove_tree(&self.client, &self.target, &self.path).await;
    }
}

async fn remove_tree(client: &Client, target: &PodTarget, path: &str) {
    if let Err(ToolError::Other(e)) = run_tool(client, target, &["rm", "-rf", path]).await {
        tracing::warn!(error = %e, path, "cannot remove the upload's temporary directory");
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (client, target, path) = (self.client.clone(), self.target.clone(), self.path.clone());
        runtime.spawn(async move {
            remove_tree(&client, &target, &path).await;
            // The remote `tar` may still have been writing.
            tokio::time::sleep(Duration::from_secs(1)).await;
            remove_tree(&client, &target, &path).await;
        });
    }
}

/// Copy the local file or directory `source` to `remote` in the container:
/// into it if it is a directory there (or ends with `/`), else as it.
/// `progress` counts file bytes; drop the future to cancel.
///
/// The archive is unpacked under a temporary name in the destination directory
/// and moved into place once it is complete, so a cancelled or failed copy
/// leaves what was there before. A container without `mkdir` gets the archive
/// unpacked in place.
pub async fn upload(
    client: &Client,
    target: &PodTarget,
    source: &Path,
    remote: &str,
    progress: Arc<AtomicU64>,
) -> Result<CopyStats, CopyError> {
    let is_dir = fs::metadata(source).map_err(local(source))?.is_dir();
    let into = remote.ends_with('/') || is_remote_dir(client, target, remote).await;
    let (dir, name) = if into {
        let name = source
            .canonicalize()
            .map_err(local(source))?
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| CopyError::Local("the source has no file name".into()))?;
        (remote.to_owned(), name)
    } else {
        split_remote(remote)?
    };
    let staging = Staging::create(client, target, &dir).await?;
    let unpack_in = staging.as_ref().map_or(dir.as_str(), |s| s.path.as_str());
    let command = ["tar", "xf", "-", "-C", unpack_in]
        .map(str::to_owned)
        .to_vec();
    let mut process = exec(client, target, command, true).await?;
    let mut stdin = process
        .0
        .stdin()
        .ok_or_else(|| CopyError::Api("no stdin stream".into()))?;
    let (out, stderr) = (process.0.stdout(), process.0.stderr());
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(4);
    let source = source.to_path_buf();
    let packed_as = name.clone();
    let packing = tokio::task::spawn_blocking(move || {
        pack(ChannelWriter(tx), &source, &packed_as, &progress)
    });
    let pump = async move {
        let mut sent = true;
        while let Some(chunk) = rx.recv().await {
            if stdin.write_all(&chunk).await.is_err() {
                sent = false;
                break;
            }
        }
        // Stops the packer if the remote stopped reading; why it did is in
        // the exit status.
        drop(rx);
        if sent {
            let _ = stdin.shutdown().await;
        }
        // Held until the remote is done: dropping it could cut the stream.
        std::future::pending::<std::convert::Infallible>().await
    };
    let status = finish(&mut process);
    let results = async { tokio::join!(read_text(out), read_text(stderr), status) };
    let (_, errors, status) = tokio::select! {
        r = results => r,
        never = pump => match never {},
    };
    let packed = packing
        .await
        .map_err(|e| CopyError::Local(format!("packing failed: {e}")))?;
    let sent = match packed {
        Err(e @ CopyError::Local(_)) => Err(e),
        other => check(target, status, &errors).and(other),
    };
    let Some(staging) = staging else { return sent };
    let done = match sent {
        Ok(stats) => staging.commit(&dir, &name, is_dir).await.map(|()| stats),
        Err(e) => Err(e),
    };
    staging.remove().await;
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An archive with one entry whose name is written verbatim (the builder
    /// itself refuses `..`).
    fn raw(path: &str, kind: tar::EntryType, data: &[u8]) -> Vec<u8> {
        let mut h = tar::Header::new_gnu();
        h.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
        h.set_entry_type(kind);
        h.set_size(data.len() as u64);
        h.set_mode(0o4755);
        h.set_cksum();
        let mut b = tar::Builder::new(Vec::new());
        b.append(&h, data).unwrap();
        b.into_inner().unwrap()
    }

    #[test]
    fn traversal_and_absolute_paths_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out/x");
        for bad in ["../evil", "x/../../evil", "/etc/evil", "other/file"] {
            let a = raw(bad, tar::EntryType::Regular, b"pwn");
            let got = extract(&a[..], "x", &dest, &AtomicU64::new(0));
            assert!(matches!(got, Err(CopyError::Unsafe(_))), "{bad}: {got:?}");
        }
        assert!(!tmp.path().join("evil").exists() && !tmp.path().join("out/evil").exists());
    }

    /// SEC-7: a container cannot make files the umask would not allow.
    #[cfg(unix)]
    #[test]
    fn downloaded_permission_bits_go_through_the_umask() {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let tmp = tempfile::tempdir().unwrap();
        let mode = |p: &std::path::Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let probe = tmp.path().join("probe");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o777)
            .open(&probe)
            .unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(2);
        h.set_mode(0o777);
        let mut b = tar::Builder::new(Vec::new());
        b.append_data(&mut h, "x", &b"ok"[..]).unwrap();
        let f = tmp.path().join("f");
        extract(&b.into_inner().unwrap()[..], "x", &f, &AtomicU64::new(0)).unwrap();
        assert_eq!(mode(&f), mode(&probe));
    }

    #[cfg(unix)]
    #[test]
    fn links_leading_out_are_skipped_and_local_links_not_followed() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("d");
        let a = raw("x", tar::EntryType::Symlink, b"");
        let got = extract(&a[..], "x", &dest, &AtomicU64::new(0)).unwrap();
        assert_eq!((got.files, got.skipped.len()), (0, 1));
        assert!(!dest.exists());

        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&dest).unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("sub")).unwrap();
        let a = raw("x/sub/f", tar::EntryType::Regular, b"pwn");
        let got = extract(&a[..], "x", &dest, &AtomicU64::new(0));
        assert!(matches!(got, Err(CopyError::Unsafe(_))), "{got:?}");
        assert!(!outside.join("f").exists());

        // setuid is not carried over.
        let f = tmp.path().join("f");
        extract(
            &raw("x", tar::EntryType::Regular, b"ok")[..],
            "x",
            &f,
            &AtomicU64::new(0),
        )
        .unwrap();
        assert_eq!(
            fs::metadata(&f).unwrap().permissions().mode() & 0o7777,
            0o755
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_copied_and_those_leading_out_are_not_made() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("a")).unwrap();
        fs::write(src.join("a/f"), b"hello").unwrap();
        for (at, to) in [
            ("near", "a/f"),
            ("a/up", "../a/f"),
            ("dir", "a"),
            ("dangling", "nothing"),
            ("absolute", "/etc/passwd"),
            ("out", "../x"),
            ("a/out", "../../x"),
            // Lexically inside, but `dir/..` is wherever `dir` leads.
            ("sly", "dir/../.."),
        ] {
            symlink(to, src.join(at)).unwrap();
        }
        let mut archive = Vec::new();
        let packed = pack(&mut archive, &src, "n", &AtomicU64::new(0)).unwrap();
        assert_eq!((packed.files, packed.links), (1, 8));
        let dest = tmp.path().join("copy");
        let got = extract(&archive[..], "n", &dest, &AtomicU64::new(0)).unwrap();
        assert_eq!((got.files, got.links), (1, 4), "{got:?}");
        assert_eq!(got.skipped.len(), 4, "{got:?}");
        for (at, to) in [("near", "a/f"), ("a/up", "../a/f"), ("dangling", "nothing")] {
            assert_eq!(fs::read_link(dest.join(at)).unwrap(), Path::new(to), "{at}");
        }
        assert_eq!(fs::read(dest.join("dir/f")).unwrap(), b"hello");
        for at in ["absolute", "out", "a/out", "sly"] {
            assert!(fs::symlink_metadata(dest.join(at)).is_err(), "{at}");
        }
        // A second copy over the first replaces the links.
        let again = extract(&archive[..], "n", &dest, &AtomicU64::new(0)).unwrap();
        assert_eq!(again.links, 4);
    }

    #[test]
    fn a_directory_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("a")).unwrap();
        fs::write(src.join("a/f"), b"hello").unwrap();
        fs::write(src.join("g"), vec![7; 100_000]).unwrap();
        let mut archive = Vec::new();
        let sent = AtomicU64::new(0);
        pack(&mut archive, &src, "n", &sent).unwrap();
        assert_eq!(archive.len() as u64 % RECORD, 0);
        assert_eq!(sent.load(Ordering::Relaxed), 100_005);
        let dest = tmp.path().join("copy");
        let got = extract(&archive[..], "n", &dest, &AtomicU64::new(0)).unwrap();
        assert_eq!((got.files, got.bytes), (2, 100_005));
        assert_eq!(fs::read(dest.join("a/f")).unwrap(), b"hello");
    }

    #[test]
    fn remote_paths_split() {
        let s = |p| split_remote(p).ok();
        let pair = |d: &str, n: &str| Some((d.to_owned(), n.to_owned()));
        assert_eq!(s("/var/log/app/"), pair("/var/log", "app"));
        assert_eq!(s("/x"), pair("/", "x"));
        assert_eq!(s("x"), pair(".", "x"));
        assert_eq!(s("/"), None);
        assert_eq!(s("/a/.."), None);
        assert_eq!(
            download_destination(Path::new("/nonexistent/"), "f"),
            Path::new("/nonexistent/f")
        );
    }
}
