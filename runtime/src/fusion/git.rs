//! Isolated Git staging and sandboxed verification, ported from `fusion_git.py`.
//! No hook, filter, replace object, global configuration or network protocol is ever consulted.

use super::{Fail, sha256};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::{ffi::OsStringExt, fs::PermissionsExt, process::CommandExt, process::ExitStatusExt},
    path::{Component, Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::LazyLock,
    time::{Duration, Instant},
};

pub const MAX_FILE: usize = 48_000;
const MAX_PATCH: usize = 512_000;
const MAX_TREE: usize = 200_000_000;
/// Python's `os.defpath`: the only executable search path children get.
const DEFPATH: &str = "/bin:/usr/bin";

macro_rules! pattern {
    ($name:ident, $text:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($text).expect("valid pattern"));
    };
}
pattern!(
    SENSITIVE,
    r"(?i)(?:^|/)(?:\.(?:env(?:\.[^/]+)?|git[^/]*|ssh|aws|config|codex|claude|netrc|npmrc|pypirc|docker|kube|gnupg|hg|svn)|credentials?|secrets?|id_rsa|id_ed25519|auth\.json)(?:/|$)|\.(?:pem|p12|pfx|key)$"
);
pattern!(
    PROTECTED,
    r"(?i)(?:^|/)(?:tests?|specs?|__tests__|fixtures)(?:/|$)|(?:^|/)(?:conftest\.py|pytest\.ini|tox\.ini|justfile|(?:gnu)?makefile|package(?:-lock)?\.json|pyproject\.toml|cargo\.toml|go\.mod|test_[^/]+|[^/]+(?:[._](?:test|spec))(?:\.[^/]+)?)(?:/|$)"
);
pattern!(PATH_NAME, r"^[a-zA-Z0-9_@.+ -][a-zA-Z0-9_@.+ /-]{0,239}$");
pattern!(
    GIT_METADATA,
    r"(?:^|/)\.(?:gitignore|gitattributes|gitleaksignore|github)(?:/|$)"
);
// Only actual secret material withholds a whole file from a command copy.
pattern!(
    MATERIAL,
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

fn run_git(at: &Path, args: &[&str], input: Option<&[u8]>, check: bool) -> Result<Output, Fail> {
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

    /// Writes this revision beneath `destination` without credential files. Symlinks are
    /// recreated only when they stay inside the copy.
    pub fn materialize(&self, destination: &Path) -> Result<(), Fail> {
        let io = |e: std::io::Error| Fail::Runtime(e.to_string());
        fs::create_dir_all(destination).map_err(io)?;
        let kept: Vec<(&String, &(String, String, String))> = self
            .entries
            .iter()
            .filter(|(path, (_, kind, _))| {
                kind == "blob" && (!SENSITIVE.is_match(path) || GIT_METADATA.is_match(path))
            })
            .collect();
        let request: String = kept
            .iter()
            .map(|(_, (_, _, oid))| format!("{oid}\n"))
            .collect();
        let batch = run_git(
            &self.root,
            &["cat-file", "--batch"],
            Some(request.as_bytes()),
            true,
        )?
        .stdout;
        let mut rest = batch.as_slice();
        let (mut total, mut links) = (0, Vec::new());
        for (path, (mode, _, _)) in kept {
            let end = rest.iter().position(|&b| b == b'\n').ok_or_else(missing)?;
            let header = String::from_utf8_lossy(&rest[..end]);
            let size: usize = header
                .rsplit(' ')
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(missing)?;
            let data = rest.get(end + 1..end + 1 + size).ok_or_else(missing)?;
            rest = rest.get(end + size + 2..).ok_or_else(missing)?;
            if mode == "120000" {
                links.push((path, String::from_utf8_lossy(data).into_owned()));
                continue;
            }
            // Command output returns to the provider, so committed credentials stay out.
            if MATERIAL.is_match(&String::from_utf8_lossy(data)) {
                continue;
            }
            total += size;
            if total > MAX_TREE {
                return Err(Fail::Invalid(
                    "Repository is too large for an isolated command copy".into(),
                ));
            }
            let target = destination.join(path);
            fs::create_dir_all(target.parent().ok_or_else(missing)?).map_err(io)?;
            fs::write(&target, data).map_err(io)?;
            if mode == "100755" {
                fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).map_err(io)?;
            }
        }
        for (path, target) in links {
            let inside = Path::new(path)
                .parent()
                .unwrap_or(Path::new(""))
                .join(&target);
            let mut depth = 0i64;
            let escapes = target.starts_with('/')
                || inside.components().any(|c| {
                    match c {
                        Component::ParentDir => depth -= 1,
                        Component::Normal(_) => depth += 1,
                        _ => {}
                    }
                    depth < 0
                });
            if !escapes {
                let link = destination.join(path);
                fs::create_dir_all(link.parent().ok_or_else(missing)?).map_err(io)?;
                std::os::unix::fs::symlink(&target, link).map_err(io)?;
            }
        }
        Ok(())
    }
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

    /// Creates the task branch in the operator's repository, only while HEAD is unchanged.
    pub fn publish(&self, commit: &str, task: &str) -> Result<String, Fail> {
        let (root, base) = (&self.project.root, &self.project.revision);
        let branch = format!("refs/heads/autorouter/fusion/{task}");
        let current = run_git(root, &["rev-parse", "--verify", &branch], None, false)?;
        if current.status.success() {
            if line(current.stdout) != commit {
                return Err(Fail::Runtime(
                    "The task branch already points to a different commit".into(),
                ));
            }
            return Ok(branch);
        }
        if head(root)? != *base {
            return Err(Fail::Runtime(
                "Repository HEAD changed. Verified changes are retained in the task artifacts"
                    .into(),
            ));
        }
        git(
            root,
            &[
                "fetch",
                "--no-write-fetch-head",
                "--no-tags",
                "--no-auto-maintenance",
                text(&self.repo)?,
                commit,
            ],
        )?;
        let operations =
            format!("start\nverify HEAD {base}\ncreate {branch} {commit}\nprepare\ncommit\n");
        run_git(
            root,
            &["update-ref", "--stdin"],
            Some(operations.as_bytes()),
            true,
        )?;
        Ok(branch)
    }
}

/// The Bubblewrap command line for one operator-owned check: no network, no capabilities, a cleared
/// environment and bounded resources. Toolchain mounts stay with the Python orchestrator.
pub fn verification_argv(
    command: &[String],
    tree: &Path,
    timeout: f64,
    writable: bool,
) -> Result<Vec<String>, Fail> {
    let find = |name: &str| {
        DEFPATH
            .split(':')
            .map(|d| Path::new(d).join(name))
            .find(|p| {
                fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
    };
    let (Some(bwrap), true) = (find("bwrap"), Path::new("/usr/bin/prlimit").is_file()) else {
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
    let program = find(name).ok_or_else(|| {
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
    let cpu = format!("--cpu={}", (timeout as u64).max(1));
    add(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);
    let bind = if writable { "--bind" } else { "--ro-bind" };
    add(&[bind, text(tree)?, "/repo", "--chdir", "/repo"]);
    add(&["--setenv", "HOME", "/tmp", "--setenv", "PATH", DEFPATH]);
    add(&["--setenv", "LANG", "C.UTF-8"]);
    add(&["--setenv", "PYTHONDONTWRITEBYTECODE", "1"]);
    add(&["--", "/usr/bin/prlimit", &cpu]);
    add(&["--fsize=1048576", "--as=2147483648", "--nofile=256"]);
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
    writable: bool,
) -> Result<Value, Fail> {
    let io = |e: std::io::Error| Fail::Runtime(e.to_string());
    let args = verification_argv(command, tree, timeout, writable)?;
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
