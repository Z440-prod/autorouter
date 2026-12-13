//! Isolated Git staging and sandboxed verification, ported from `fusion_git.py`.
//! No hook, filter, replace object, global configuration or network protocol is ever consulted.

use super::{Fail, sha256, toolchain::Toolchain};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::unix::{ffi::OsStringExt, fs::PermissionsExt, process::CommandExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::LazyLock,
    time::{Duration, Instant},
};

pub const MAX_FILE: usize = 48_000;
const MAX_PATCH: usize = 512_000;
/// Python's `os.defpath`: the only executable search path children get.
const DEFPATH: &str = "/bin:/usr/bin";

macro_rules! pattern {
    ($visibility:vis $name:ident, $text:expr) => {
        $visibility static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($text).expect("valid pattern"));
    };
}
pattern!(
    pub SENSITIVE,
    r"(?i)(?:^|/)(?:\.(?:env(?:\.[^/]+)?|git[^/]*|ssh|aws|config|codex|claude|netrc|npmrc|pypirc|docker|kube|gnupg|hg|svn)|credentials?|secrets?|id_rsa|id_ed25519|auth\.json)(?:/|$)|\.(?:pem|p12|pfx|key)$"
);
pattern!(
    PROTECTED,
    r"(?i)(?:^|/)(?:tests?|specs?|__tests__|fixtures)(?:/|$)|(?:^|/)(?:conftest\.py|pytest\.ini|tox\.ini|justfile|(?:gnu)?makefile|package(?:-lock)?\.json|pyproject\.toml|cargo\.toml|go\.mod|test_[^/]+|[^/]+(?:[._](?:test|spec))(?:\.[^/]+)?)(?:/|$)"
);
pattern!(PATH_NAME, r"^[a-zA-Z0-9_@.+ -][a-zA-Z0-9_@.+ /-]{0,239}$");
pattern!(
    pub GIT_METADATA,
    r"(?:^|/)\.(?:gitignore|gitattributes|gitleaksignore|github)(?:/|$)"
);
// Only actual secret material withholds a whole file from a command copy.
pattern!(
    pub MATERIAL,
    r#"-----BEGIN [A-Z ]*PRIVATE KEY-----\s+[A-Za-z0-9+/=]{20,}|\bsk-[A-Za-z0-9_-]{16,}|\bgh[pousr]_[A-Za-z0-9]{30,}|\bgithub_pat_[A-Za-z0-9_]{30,}|\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|\beyJ[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{12,}\.[A-Za-z0-9_-]{16,}|(?i:api[_-]?key|access[_-]?token|password|secret)["']?\s*[:=]\s*["'][^"'\s]{12,}["']"#
);

pub fn check_path(name: &str) -> Result<(), Fail> {
    let bad = !PATH_NAME.is_match(name)
        || name
            .split('/')
            .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"))
        || name.starts_with('-')
        || SENSITIVE.is_match(name);
    if bad {
        return Err(Fail::Invalid("Invalid or sensitive repository path".into()));
    }
    Ok(())
}

pub fn protected(path: &str, rules: &[String]) -> bool {
    PROTECTED.is_match(path) || rules.iter().any(|rule| scope_within(path, rule))
}

fn scope_within(path: &str, rule: &str) -> bool {
    path == rule
        || path
            .strip_prefix(rule)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn scope_conflict(path: &str, other: &str) -> bool {
    scope_within(path, other) || scope_within(other, path)
}

/// Runs a child to completion with a deadline, feeding `input` and collecting both streams.
fn capture(mut command: Command, input: Option<&[u8]>, timeout: Duration) -> Result<Output, Fail> {
    let fail = |e: std::io::Error| Fail::Runtime(e.to_string());
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(fail)?;
    let stdin = child.stdin.take();
    let (mut out, mut err) = (
        child.stdout.take().ok_or_else(missing)?,
        child.stderr.take().ok_or_else(missing)?,
    );
    std::thread::scope(|scope| {
        scope.spawn(move || {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                let _ = stdin.write_all(input);
            }
        });
        let out = scope.spawn(move || {
            let mut data = Vec::new();
            out.read_to_end(&mut data).map(|_| data)
        });
        let err = scope.spawn(move || {
            let mut data = Vec::new();
            err.read_to_end(&mut data).map(|_| data)
        });
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().map_err(fail)? {
                break status;
            }
            if started.elapsed() > timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Fail::Runtime("A Git command timed out".into()));
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        Ok(Output {
            status,
            stdout: out.join().map_err(|_| missing())?.map_err(fail)?,
            stderr: err.join().map_err(|_| missing())?.map_err(fail)?,
        })
    })
}

fn missing() -> Fail {
    Fail::Runtime("A child process stream is unavailable".into())
}

pub fn run_git(
    at: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    check: bool,
) -> Result<Output, Fail> {
    let mut command = Command::new("git");
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.attributesFile=/dev/null",
            "--no-pager",
            "-C",
        ])
        .arg(at)
        .args(args)
        .env_clear()
        .envs([
            ("PATH", DEFPATH),
            ("LANG", "C.UTF-8"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_ALLOW_PROTOCOL", "file"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_AUTHOR_NAME", "AutoRouter"),
            ("GIT_AUTHOR_EMAIL", "autorouter@localhost"),
            ("GIT_COMMITTER_NAME", "AutoRouter"),
            ("GIT_COMMITTER_EMAIL", "autorouter@localhost"),
        ]);
    let output = capture(command, input, Duration::from_secs(30))?;
    if check && !output.status.success() {
        // Raw Git and file data never reach terminal control sequences.
        let code = output.status.code().unwrap_or(-1);
        return Err(Fail::Runtime(format!(
            "Git {} failed (exit {code})",
            args[0]
        )));
    }
    Ok(output)
}

pub fn git(at: &Path, args: &[&str]) -> Result<Vec<u8>, Fail> {
    Ok(run_git(at, args, None, true)?.stdout)
}

fn line(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

pub fn head(at: &Path) -> Result<String, Fail> {
    Ok(line(git(at, &["rev-parse", "--verify", "HEAD"])?))
}

/// The tracked tree of one revision.
#[derive(Clone)]
pub struct Project {
    pub root: PathBuf,
    pub revision: String,
    /// path -> (mode, kind, object id)
    pub entries: BTreeMap<String, (String, String, String)>,
}

impl Project {
    pub fn new(root: &Path, revision: &str) -> Result<Self, Fail> {
        let listing = git(root, &["ls-tree", "-r", "-z", revision])?;
        let mut entries = BTreeMap::new();
        for record in listing.split(|&b| b == 0).filter(|r| !r.is_empty()) {
            let record = String::from_utf8_lossy(record);
            let (info, path) = record.split_once('\t').ok_or_else(missing)?;
            let mut info = info.split_whitespace().map(str::to_owned);
            let entry = (
                info.next().ok_or_else(missing)?,
                info.next().ok_or_else(missing)?,
                info.next().ok_or_else(missing)?,
            );
            entries.insert(path.to_owned(), entry);
        }
        Ok(Self {
            root: root.to_owned(),
            revision: revision.to_owned(),
            entries,
        })
    }

    pub fn validate_path(&self, name: &str) -> Result<(), Fail> {
        check_path(name)?;
        let mode = self.entries.get(name).map(|e| e.0.as_str());
        let file_parent = Path::new(name)
            .ancestors()
            .skip(1)
            .filter_map(Path::to_str)
            .any(|p| self.entries.contains_key(p));
        if !matches!(mode, None | Some("100644" | "100755")) || file_parent {
            return Err(Fail::Invalid(format!(
                "{name} must be a regular file beneath the repository root"
            )));
        }
        let prefix = format!("{name}/");
        if mode.is_none() && self.entries.keys().any(|p| p.starts_with(&prefix)) {
            return Err(Fail::Invalid(format!("{name} is a directory")));
        }
        Ok(())
    }

    /// `{path, blob, text}`; a missing file has null content.
    pub fn read(&self, name: &str) -> Result<Value, Fail> {
        self.validate_path(name)?;
        let Some((_, _, oid)) = self.entries.get(name) else {
            return Ok(json!({"path": name, "blob": null, "text": null}));
        };
        let size: usize = line(git(&self.root, &["cat-file", "-s", oid])?)
            .parse()
            .map_err(|_| missing())?;
        if size > MAX_FILE {
            return Err(Fail::Invalid(format!(
                "{name} exceeds the whole-file context limit"
            )));
        }
        let text = String::from_utf8(git(&self.root, &["cat-file", "blob", oid])?)
            .map_err(|_| Fail::Invalid(format!("{name} is not UTF-8 text")))?;
        if text.contains('\0') || super::protocol::secret(&text) {
            return Err(Fail::Invalid(format!(
                "{name} contains binary or credential-like content"
            )));
        }
        Ok(json!({"path": name, "blob": oid, "text": text}))
    }

    /// Committed bytes for many paths with one Git process.
    pub fn blobs(&self, paths: &[&str]) -> Result<BTreeMap<String, Vec<u8>>, Fail> {
        let mut out = BTreeMap::new();
        if paths.is_empty() {
            return Ok(out);
        }
        let mut request = String::new();
        for path in paths {
            let entry = self.entries.get(*path).ok_or_else(missing)?;
            request.push_str(&format!("{}\n", entry.2));
        }
        let batch = run_git(
            &self.root,
            &["cat-file", "--batch"],
            Some(request.as_bytes()),
            true,
        )?
        .stdout;
        let mut rest = batch.as_slice();
        for path in paths {
            let end = rest.iter().position(|&b| b == b'\n').ok_or_else(missing)?;
            let header = String::from_utf8_lossy(&rest[..end]);
            let size: usize = header
                .rsplit(' ')
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(missing)?;
            let data = rest.get(end + 1..end + 1 + size).ok_or_else(missing)?;
            out.insert((*path).to_owned(), data.to_vec());
            rest = rest.get(end + size + 2..).ok_or_else(missing)?;
        }
        Ok(out)
    }
}

pub fn safe(path: &str) -> bool {
    check_path(path).is_ok()
}

/// A private bare repository beside the task, borrowing the project's objects.
pub struct Staging<'a> {
    project: &'a Project,
    directory: PathBuf,
    pub repo: PathBuf,
}

fn text(path: &Path) -> Result<&str, Fail> {
    path.to_str()
        .ok_or_else(|| Fail::Runtime("The task path is not UTF-8".into()))
}

impl<'a> Staging<'a> {
    pub fn new(project: &'a Project, directory: &Path) -> Result<Self, Fail> {
        let repo = directory.join("git");
        if !repo.join("HEAD").exists() {
            fs::create_dir_all(&repo).map_err(|e| Fail::Runtime(e.to_string()))?;
            fs::set_permissions(&repo, fs::Permissions::from_mode(0o700))
                .map_err(|e| Fail::Runtime(e.to_string()))?;
            let format = line(git(&project.root, &["rev-parse", "--show-object-format"])?);
            git(
                &repo,
                &[
                    "init",
                    "--bare",
                    "--template=",
                    &format!("--object-format={format}"),
                ],
            )?;
            let objects = git(
                &project.root,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ],
            )?;
            fs::write(repo.join("objects/info/alternates"), objects)
                .map_err(|e| Fail::Runtime(e.to_string()))?;
        }
        git(&repo, &["update-ref", "refs/heads/base", &project.revision])?;
        Ok(Self {
            project,
            directory: directory.to_owned(),
            repo,
        })
    }

    pub fn remove(&self, label: &str) -> Result<(), Fail> {
        let path = self.directory.join(label);
        if path.is_dir() {
            git(&self.repo, &["worktree", "remove", "--force", text(&path)?])?;
        }
        Ok(())
    }

    /// Applies owned edits (`{path, text|null}`) on `base` and returns the commit and paths.
    pub fn commit(
        &self,
        label: &str,
        base: &str,
        edits: &[Value],
        message: &str,
    ) -> Result<(String, Vec<String>), Fail> {
        let path = self.directory.join(label);
        self.remove(label)?;
        git(
            &self.repo,
            &[
                "worktree",
                "add",
                "--detach",
                "--quiet",
                "--no-checkout",
                text(&path)?,
                base,
            ],
        )?;
        git(&path, &["read-tree", base])?;
        let other;
        let project = if base == self.project.revision {
            self.project
        } else {
            other = Project::new(&self.repo, base)?;
            &other
        };
        let mut owned = Vec::new();
        for edit in edits {
            let name = edit["path"].as_str().ok_or_else(missing)?;
            owned.push(name);
            project.validate_path(name)?;
            let old = project.entries.get(name);
            match edit["text"].as_str() {
                None => {
                    if old.is_none() {
                        return Err(Fail::Invalid("Cannot delete an absent file".into()));
                    }
                    git(&path, &["update-index", "--force-remove", "--", name])?;
                }
                Some(content) => {
                    let mode = old.map_or("100644", |e| e.0.as_str());
                    let oid = line(
                        run_git(
                            &path,
                            &["hash-object", "-w", "--no-filters", "--stdin"],
                            Some(content.as_bytes()),
                            true,
                        )?
                        .stdout,
                    );
                    git(
                        &path,
                        &[
                            "update-index",
                            "--add",
                            "--cacheinfo",
                            &format!("{mode},{oid},{name}"),
                        ],
                    )?;
                }
            }
        }
        let tree = line(git(&path, &["write-tree"])?);
        let diff = git(
            &path,
            &[
                "diff",
                "--cached",
                "--no-ext-diff",
                "--name-only",
                "--no-renames",
                "-z",
                base,
            ],
        )?;
        let mut paths: Vec<String> = diff
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| {
                std::ffi::OsString::from_vec(p.to_vec())
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        paths.sort();
        if paths.iter().any(|p| !owned.contains(&p.as_str())) {
            return Err(Fail::Invalid("Staged changes exceed file ownership".into()));
        }
        if paths.is_empty() {
            return Ok((base.to_owned(), paths));
        }
        let commit = line(git(
            &path,
            &["commit-tree", &tree, "-p", base, "-m", message],
        )?);
        git(
            &self.repo,
            &[
                "update-ref",
                &format!("refs/heads/results/{label}"),
                &commit,
            ],
        )?;
        Ok((commit, paths))
    }

    pub fn patch(&self, base: &str, commit: &str) -> Result<Vec<u8>, Fail> {
        let patch = git(
            &self.repo,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--binary",
                base,
                commit,
            ],
        )?;
        if patch.len() > MAX_PATCH {
            return Err(Fail::Invalid("Patch exceeds the integration limit".into()));
        }
        Ok(patch)
    }
}

/// What a sandboxed command may see beyond the system directories.
#[derive(Default)]
pub struct Sandbox<'a> {
    pub writable: bool,
    /// (host, sandbox) directories bound read-only.
    pub mounts: &'a [(PathBuf, String)],
    pub toolchain: Option<&'a Toolchain>,
    pub build: Option<&'a Path>,
}

/// The Bubblewrap command line for one check: no network, no capabilities, a cleared environment
/// and bounded resources.
pub fn verification_argv(
    command: &[String],
    tree: &Path,
    timeout: f64,
    sandbox: &Sandbox,
) -> Result<Vec<String>, Fail> {
    let search: String = sandbox
        .toolchain
        .iter()
        .flat_map(|t| t.bins.iter().map(String::as_str))
        .chain([DEFPATH])
        .collect::<Vec<_>>()
        .join(":");
    let find = |name: &str, path: &str| {
        path.split(':').map(|d| Path::new(d).join(name)).find(|p| {
            fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    };
    let (Some(bwrap), true) = (
        find("bwrap", DEFPATH),
        Path::new("/usr/bin/prlimit").is_file(),
    ) else {
        return Err(Fail::Runtime(
            "Verified writes require Linux Bubblewrap and prlimit".into(),
        ));
    };
    pattern!(EXECUTABLE, r"^[A-Za-z0-9_.+-]+$");
    let name = command.first().map_or("", String::as_str);
    if !EXECUTABLE.is_match(name) {
        return Err(Fail::Invalid(
            "Verification executable must be a system command name".into(),
        ));
    }
    let program = find(name, &search).ok_or_else(|| {
        Fail::Invalid(format!(
            "Verification command {name} is not on the system PATH or a registered toolchain"
        ))
    })?;
    let mut args: Vec<String> = [
        &bwrap.to_string_lossy(),
        "--unshare-all",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--clearenv",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let mut add = |items: &[&str]| args.extend(items.iter().map(|s| (*s).to_owned()));
    for directory in ["/usr", "/bin", "/lib", "/lib64"] {
        if Path::new(directory).is_dir() {
            add(&["--ro-bind", directory, directory]);
        }
    }
    if sandbox.toolchain.is_some() {
        // Compiler driver symlinks and the loader cache; nothing else from /etc.
        for item in ["/etc/alternatives", "/etc/ld.so.cache"] {
            add(&["--ro-bind-try", item, item]);
        }
    }
    add(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    let bind = if sandbox.writable {
        "--bind"
    } else {
        "--ro-bind"
    };
    add(&[bind, text(tree)?, "/repo"]);
    for (source, target) in sandbox.mounts {
        add(&["--ro-bind", text(source)?, target]);
    }
    let mut environment: Vec<(String, String)> = Vec::new();
    if let Some(toolchain) = sandbox.toolchain {
        let build = sandbox.build.ok_or_else(|| {
            Fail::Invalid("A toolchain needs a disposable build directory".into())
        })?;
        environment = toolchain.env.clone();
        environment.push(("TMPDIR".into(), "/tmp".into()));
        environment.push(("XDG_CACHE_HOME".into(), "/build/cache".into()));
        // Writable build space first, so read-only dependency caches can be bound inside it.
        add(&["--bind", text(build)?, "/build"]);
        for (source, target) in &toolchain.mounts {
            add(&["--ro-bind", source, target]);
        }
        if !toolchain.libs.is_empty() {
            environment.push(("LD_LIBRARY_PATH".into(), toolchain.libs.join(":")));
        }
    }
    add(&["--chdir", "/repo"]);
    for (key, value) in &environment {
        add(&["--setenv", key, value]);
    }
    add(&["--setenv", "HOME", "/tmp", "--setenv", "PATH", &search]);
    add(&["--setenv", "LANG", "C.UTF-8"]);
    add(&["--setenv", "PYTHONDONTWRITEBYTECODE", "1"]);
    let processors = std::thread::available_parallelism().map_or(1, usize::from) as u64;
    let scale = if sandbox.toolchain.is_some() {
        processors
    } else {
        1
    };
    let cpu = format!("--cpu={}", (timeout as u64).max(1) * scale);
    add(&["--", "/usr/bin/prlimit", &cpu]);
    // Compilers need far larger files and address space than a bare test command.
    if sandbox.toolchain.is_some() {
        add(&["--fsize=4294967296", "--as=68719476736", "--nofile=4096"]);
    } else {
        add(&["--fsize=1048576", "--as=2147483648", "--nofile=256"]);
    }
    add(&["--", &program.to_string_lossy()]);
    args.extend(command[1..].iter().cloned());
    Ok(args)
}

/// Runs a check in the sandbox and returns its receipt.
pub fn verify(
    command: &[String],
    tree: &Path,
    log: &Path,
    timeout: f64,
    sandbox: &Sandbox,
) -> Result<Value, Fail> {
    let io = |e: std::io::Error| Fail::Runtime(e.to_string());
    let args = verification_argv(command, tree, timeout, sandbox)?;
    let started = Instant::now();
    let stream = fs::File::create(log).map_err(io)?;
    let mut child = Command::new(&args[0])
        .args(&args[1..])
        .env_clear()
        .envs([("PATH", DEFPATH), ("LANG", "C.UTF-8")])
        .stdin(Stdio::null())
        .stdout(stream.try_clone().map_err(io)?)
        .stderr(stream)
        .process_group(0)
        .spawn()
        .map_err(io)?;
    let code = loop {
        if let Some(status) = child.try_wait().map_err(io)? {
            break status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(1));
        }
        if started.elapsed().as_secs_f64() >= timeout || super::interrupted() {
            if let Some(group) = rustix::process::Pid::from_raw(child.id() as i32) {
                let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
            }
            child.wait().map_err(io)?;
            if super::interrupted() {
                return Err(Fail::Interrupted);
            }
            break 124;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let output = fs::read(log).map_err(io)?;
    let empty_unittest = command.iter().any(|a| a == "unittest")
        && output
            .split(|&b| b == b'\n')
            .any(|l| l.starts_with(b"Ran 0 tests in "));
    Ok(json!({
        "argv": command, "exit_code": code, "passed": code == 0 && !empty_unittest,
        "elapsed": super::milliseconds(started.elapsed()),
        "log": log.file_name().and_then(|n| n.to_str()), "sha256": sha256(&output),
    }))
}

fn current(path: &Path, branch: &str) -> Result<Option<String>, Fail> {
    let found = run_git(
        path,
        &["rev-parse", "--verify", "--quiet", branch],
        None,
        false,
    )?;
    Ok(found
        .status
        .success()
        .then(|| String::from_utf8_lossy(&found.stdout).trim().to_owned()))
}

/// `{repository: branch}` and `{repository: published commit}`.
pub type Published = (Map<String, Value>, Map<String, Value>);

/// Creates the task branch in every repository, or in none. The journal records each step so that
/// an interrupted publication can be inspected and undone. Entries: name, path, staging, commit,
/// head. Returns name -> branch.
pub fn publish_all(journal: &Path, task: &str, mut repos: Vec<Value>) -> Result<Published, Fail> {
    let branch = format!("refs/heads/autorouter/fusion/{task}");
    let field = |item: &Value, key: &str| item[key].as_str().unwrap_or_default().to_owned();
    let mut mine = owned(journal);
    for item in &mut repos {
        let mut ours = mine.remove(&field(item, "name")).unwrap_or_default();
        if let Some(Value::String(commit)) =
            item.as_object_mut().and_then(|i| i.shift_remove("owned"))
            && !commit.is_empty()
        {
            ours.insert(commit);
        }
        item["state"] = "pending".into();
        item["ours"] = json!(ours);
    }
    let write = |status: &str, repos: &[Value]| {
        let data = json!({"task": task, "branch": branch, "status": status, "repos": repos});
        super::atomic(journal, data.to_string().as_bytes())
    };
    write("preparing", &repos)?;
    for index in 0..repos.len() {
        if let Err(error) = prepare(&mut repos[index], &branch, task) {
            write("aborted", &repos)?;
            return Err(error);
        }
    }
    complete(journal, task, &branch, repos)
}

fn journalled(
    journal: &Path,
    task: &str,
    branch: &str,
    status: &str,
    repos: &[Value],
) -> Result<(), Fail> {
    let data = json!({"task": task, "branch": branch, "status": status, "repos": repos});
    super::atomic(journal, data.to_string().as_bytes())
}

/// Moves the prepared branches, journalling each step; a failure removes what this task created.
fn complete(
    journal: &Path,
    task: &str,
    branch: &str,
    mut repos: Vec<Value>,
) -> Result<Published, Fail> {
    let field = |item: &Value, key: &str| item[key].as_str().unwrap_or_default().to_owned();
    let write = |status: &str, repos: &[Value]| journalled(journal, task, branch, status, repos);
    write("committing", &repos)?;
    for index in 0..repos.len() {
        let path = PathBuf::from(field(&repos[index], "path"));
        let commit = field(&repos[index], "commit");
        let moved = (|| {
            if current(&path, branch)?.as_deref() == Some(&commit) {
                return Ok(());
            }
            repos[index]["state"] = "creating".into();
            write("committing", &repos)?;
            let previous = field(&repos[index], "previous");
            let change = if previous.is_empty() {
                format!("create {branch} {commit}")
            } else {
                format!("update {branch} {commit} {previous}")
            };
            let operations = format!(
                "start\nverify HEAD {}\n{change}\nprepare\ncommit\n",
                field(&repos[index], "head")
            );
            run_git(
                &path,
                &["update-ref", "--stdin"],
                Some(operations.as_bytes()),
                true,
            )?;
            Ok::<(), Fail>(())
        })();
        if let Err(error) = moved {
            undo(&mut repos, branch)?;
            write("rolled-back", &repos)?;
            return Err(Fail::Runtime(format!(
                "Publication failed and was rolled back: {error}"
            )));
        }
        repos[index]["state"] = "published".into();
        write("committing", &repos)?;
    }
    write("complete", &repos)?;
    Ok(repos
        .iter()
        .map(|item| {
            let name = field(item, "name");
            (
                (name.clone(), branch.to_owned().into()),
                (name, field(item, "commit").into()),
            )
        })
        .unzip())
}

fn read_journal(journal: &Path) -> Result<Value, Fail> {
    let raw = fs::read(journal).map_err(|e| Fail::Runtime(e.to_string()))?;
    serde_json::from_slice(&raw).map_err(|e| Fail::Invalid(e.to_string()))
}

/// Undoes an operator-selected publication. Anything moved since is left for the user.
pub fn rollback(journal: &Path) -> Result<Value, Fail> {
    let mut data = read_journal(journal)?;
    let branch = data["branch"].as_str().unwrap_or_default().to_owned();
    let mut repos = data["repos"].as_array().cloned().unwrap_or_default();
    undo(&mut repos, &branch)?;
    let clean = repos.iter().all(|r| r["state"] == "rolled-back");
    data["repos"] = repos.into();
    data["status"] = if clean {
        "rolled-back"
    } else {
        "needs-recovery"
    }
    .into();
    super::atomic(journal, data.to_string().as_bytes())?;
    Ok(data)
}

/// Finishes an interrupted publication; if a precondition no longer holds it is rolled back.
pub fn recover(journal: &Path) -> Result<Map<String, Value>, Fail> {
    let data = read_journal(journal)?;
    let text = |key: &str| data[key].as_str().unwrap_or_default().to_owned();
    let repos = data["repos"].as_array().cloned().unwrap_or_default();
    match text("status").as_str() {
        "complete" => Ok(repos
            .iter()
            .map(|r| {
                let name = r["name"].as_str().unwrap_or_default().to_owned();
                (name, data["branch"].clone())
            })
            .collect()),
        "committing" => Ok(complete(journal, &text("task"), &text("branch"), repos)?.0),
        other => Err(Fail::Runtime(format!(
            "Publication is {other}; resume the task to prepare it again"
        ))),
    }
}

/// Every commit an earlier publication of this task put, or was about to put, on its branch.
fn owned(journal: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let data: Value = fs::read(journal)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    data["repos"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let commits = ["commit", "previous"]
                .iter()
                .filter_map(|k| item[*k].as_str())
                .chain(
                    item["ours"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )
                .map(str::to_owned)
                .collect();
            (
                item["name"].as_str().unwrap_or_default().to_owned(),
                commits,
            )
        })
        .collect()
}

/// Checks one repository and stages the objects. An existing branch is only ever advanced, and
/// only from a commit this task published: the new one is added on top of it.
fn prepare(item: &mut Value, branch: &str, task: &str) -> Result<(), Fail> {
    let field = |item: &Value, key: &str| item[key].as_str().unwrap_or_default().to_owned();
    let (name, commit) = (field(item, "name"), field(item, "commit"));
    let path = PathBuf::from(field(item, "path"));
    if head(&path)? != field(item, "head") {
        return Err(Fail::Runtime(format!(
            "Repository {name} HEAD changed. Verified changes are kept in the task artifacts"
        )));
    }
    let found = current(&path, branch)?;
    let ours = |c: &str| {
        item["ours"]
            .as_array()
            .is_some_and(|o| o.iter().any(|x| x == c))
    };
    if found.as_deref().is_some_and(|c| c != commit && !ours(c)) {
        return Err(Fail::Runtime(format!(
            "Repository {name} already has {branch} at another commit; it was not changed. Verified changes are kept in the task artifacts"
        )));
    }
    git(
        &path,
        &[
            "fetch",
            "--no-write-fetch-head",
            "--no-tags",
            "--no-auto-maintenance",
            &field(item, "staging"),
            &commit,
        ],
    )?;
    let Some(found) = found.filter(|c| *c != commit) else {
        return Ok(());
    };
    let worktrees = git(&path, &["worktree", "list", "--porcelain"])?;
    let checked_out = format!("branch {branch}");
    if String::from_utf8_lossy(&worktrees)
        .lines()
        .any(|l| l == checked_out)
    {
        return Err(Fail::Runtime(format!(
            "Repository {name} has {branch} checked out in a worktree; switch it to another branch and resume"
        )));
    }
    let tree = |c: &str| git(&path, &["rev-parse", &format!("{c}^{{tree}}")]).map(line);
    let wanted = tree(&commit)?;
    if wanted == tree(&found)? {
        item["commit"] = found.into();
    } else {
        let message = format!("AutoRouter task {task}");
        let next = line(git(
            &path,
            &["commit-tree", &wanted, "-p", &found, "-m", &message],
        )?);
        item["previous"] = found.into();
        item["commit"] = next.into();
    }
    Ok(())
}

/// Undoes only what still stands as this publication left it.
fn undo(repos: &mut [Value], branch: &str) -> Result<(), Fail> {
    for item in repos {
        let field = |key: &str| item[key].as_str().unwrap_or_default().to_owned();
        let (path, commit, previous) = (
            PathBuf::from(field("path")),
            field("commit"),
            field("previous"),
        );
        let found = current(&path, branch)?;
        let state = if found.as_deref() == Some(&commit) {
            let mut args = vec!["update-ref"];
            if previous.is_empty() {
                args.extend(["-d", branch, &commit]);
            } else {
                args.extend([branch, &previous, &commit]);
            }
            if run_git(&path, &args, None, false)?.status.success() {
                "rolled-back"
            } else {
                "needs-attention"
            }
        } else if found.is_none() || found.as_deref() == Some(&previous) {
            "rolled-back"
        } else {
            "needs-attention"
        };
        item["state"] = state.into();
    }
    Ok(())
}
