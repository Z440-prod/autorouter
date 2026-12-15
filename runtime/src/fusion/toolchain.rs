//! Explicit, read-only development toolchains for the sandbox, ported from `fusion_toolchain.py`.
//! Nothing is mounted unless the operator names it; home directories and credential locations are
//! refused.

use super::Fail;
use serde_json::{Map, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const FORBIDDEN: [&str; 21] = [
    ".ssh",
    ".aws",
    ".gnupg",
    ".codex",
    ".claude",
    ".config",
    ".docker",
    ".kube",
    ".netrc",
    ".password-store",
    "keyrings",
    ".mozilla",
    ".git",
    ".env",
    ".npmrc",
    ".pypirc",
    "credentials",
    "credentials.toml",
    "id_rsa",
    "id_ed25519",
    "auth.json",
];

/// Resolved sandbox additions. `mounts` are (host, sandbox) read-only pairs.
#[derive(Clone, Default)]
pub struct Toolchain {
    pub mounts: Vec<(String, String)>,
    pub bins: Vec<String>,
    pub libs: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Editable-install paths on the host, to be remapped onto the candidate.
    pub sources: Vec<String>,
    pub labels: Vec<String>,
}

impl Toolchain {
    pub fn set(&mut self, key: &str, value: String) {
        match self.env.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1 = value,
            None => self.env.push((key.to_owned(), value)),
        }
    }

    fn merge(&mut self, other: Toolchain) {
        fn extend<T: PartialEq>(mine: &mut Vec<T>, theirs: Vec<T>) {
            for item in theirs {
                if !mine.contains(&item) {
                    mine.push(item);
                }
            }
        }
        extend(&mut self.mounts, other.mounts);
        extend(&mut self.bins, other.bins);
        extend(&mut self.libs, other.libs);
        extend(&mut self.sources, other.sources);
        extend(&mut self.labels, other.labels);
        for (key, value) in other.env {
            self.set(&key, value);
        }
    }
}

fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_default())
}

fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if path == "~" => home(),
        None => PathBuf::from(path),
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A directory that is safe to expose read-only, or why not.
fn checked(path: &str) -> Result<PathBuf, Fail> {
    let mut given = expand(path);
    if !given.is_absolute() {
        given = env::current_dir()
            .map_err(|e| Fail::Runtime(e.to_string()))?
            .join(given);
    }
    let real = fs::canonicalize(&given).unwrap_or_else(|_| given.clone());
    let home = fs::canonicalize(home()).unwrap_or_else(|_| home());
    let refuse = |why: String| Err(Fail::Invalid(why));
    if !real.is_dir() {
        return refuse(format!("Toolchain {path} is not a directory"));
    }
    let shown = real.display();
    if real == Path::new("/") || home.starts_with(&real) {
        return refuse(format!(
            "Refusing to mount {shown}: it exposes a whole home or filesystem"
        ));
    }
    if real.components().count() < 3 && !["/usr", "/opt"].contains(&text(&real).as_str()) {
        return refuse(format!("Refusing to mount the top-level directory {shown}"));
    }
    let secret = |p: &Path| {
        p.components()
            .any(|c| FORBIDDEN.contains(&c.as_os_str().to_string_lossy().as_ref()))
    };
    if secret(&real) || secret(&given) {
        return refuse(format!(
            "Refusing to mount {shown}: it is a credential or configuration location"
        ));
    }
    let entries = fs::read_dir(&real).map_err(|e| Fail::Runtime(e.to_string()))?;
    let mut found: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| FORBIDDEN.contains(&n.as_str()))
        .collect();
    found.sort();
    match found.first() {
        Some(first) => refuse(format!("Refusing to mount {shown}: it contains {first}")),
        None => Ok(real),
    }
}

fn venv(path: &str) -> Result<Toolchain, Fail> {
    let real = checked(path)?;
    let config =
        fs::read_to_string(real.join("pyvenv.cfg")).map_err(|e| Fail::Runtime(e.to_string()))?;
    let version = config
        .lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "version")
        .map_or("?", |(_, v)| v.trim())
        .to_owned();
    let mount = text(&real);
    let mut result = Toolchain {
        mounts: vec![(mount.clone(), mount.clone())],
        bins: vec![text(&real.join("bin"))],
        env: vec![("VIRTUAL_ENV".into(), mount.clone())],
        labels: vec![format!("python venv {} ({version})", name(&real))],
        ..Toolchain::default()
    };
    // An interpreter outside the system directories (pyenv, uv) needs its prefix as well.
    if let Ok(interpreter) = fs::canonicalize(real.join("bin/python3"))
        && !text(&interpreter).starts_with("/usr/")
        && let Some(prefix) = interpreter.parent().and_then(Path::parent)
    {
        let prefix = text(&checked(&text(prefix))?);
        result.mounts.push((prefix.clone(), prefix));
    }
    let libraries = fs::read_dir(real.join("lib"))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok());
    for library in libraries.filter(|e| e.file_name().to_string_lossy().starts_with("python")) {
        let packages = fs::read_dir(library.path().join("site-packages"));
        for entry in packages.into_iter().flatten().filter_map(|e| e.ok()) {
            if entry.path().extension().is_none_or(|x| x != "pth") {
                continue;
            }
            let data = fs::read(entry.path()).map_err(|e| Fail::Runtime(e.to_string()))?;
            for line in String::from_utf8_lossy(&data).lines() {
                let line = line.trim();
                if line.starts_with('/') && !line.starts_with(&mount) {
                    result.sources.push(line.to_owned());
                }
            }
        }
    }
    result
        .env
        .push(("PYO3_PYTHON".into(), text(&real.join("bin/python3"))));
    Ok(result)
}

fn cargo_home() -> PathBuf {
    env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home().join(".cargo"), PathBuf::from)
}

fn which(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn rust(version: Option<&str>) -> Result<Toolchain, Fail> {
    let rustup = which("rustup").unwrap_or_else(|| cargo_home().join("bin/rustup"));
    let managed = rustup.is_file();
    let mut command = if managed {
        let mut command = Command::new(&rustup);
        command.arg("which");
        if let Some(version) = version {
            command.args(["--toolchain", version]);
        }
        command.arg("rustc");
        command
    } else {
        let mut command = Command::new("rustc");
        command.args(["--print", "sysroot"]);
        command
    };
    let missing = || {
        Fail::Invalid(format!(
            "Rust toolchain {} is not installed",
            version.unwrap_or("default")
        ))
    };
    let output = command.output().map_err(|_| missing())?;
    if !output.status.success() {
        return Err(missing());
    }
    let out = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let sysroot = if managed {
        out.parent()
            .and_then(Path::parent)
            .ok_or_else(missing)?
            .to_owned()
    } else {
        out
    };
    let sysroot = checked(&text(&sysroot))?;
    let root = text(&sysroot);
    let release = name(&sysroot).split('-').next().unwrap_or("").to_owned();
    let mut result = Toolchain {
        mounts: vec![(root.clone(), root.clone())],
        bins: vec![format!("{root}/bin")],
        env: [
            ("CARGO_HOME", "/build/cargo-home".to_owned()),
            ("CARGO_TARGET_DIR", "/build/target".to_owned()),
            ("CARGO_NET_OFFLINE", "true".to_owned()),
            ("RUSTC", format!("{root}/bin/rustc")),
            ("RUSTDOC", format!("{root}/bin/rustdoc")),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .to_vec(),
        labels: vec![format!("rust {release}")],
        ..Toolchain::default()
    };
    // Offline dependency cache: only crate directories, never Cargo's configuration or credentials.
    for relative in [
        "registry/index",
        "registry/cache",
        "registry/src",
        "git/db",
        "git/checkouts",
    ] {
        let source = cargo_home().join(relative);
        if source.is_dir() {
            let real = fs::canonicalize(&source).unwrap_or(source);
            result
                .mounts
                .push((text(&real), format!("/build/cargo-home/{relative}")));
        }
    }
    Ok(result)
}

fn directory(path: &str) -> Result<Toolchain, Fail> {
    let real = checked(path)?;
    let mount = text(&real);
    let bin = real.join("bin");
    Ok(Toolchain {
        mounts: vec![(mount.clone(), mount.clone())],
        bins: vec![if bin.is_dir() { text(&bin) } else { mount }],
        libs: ["lib", "lib64"]
            .iter()
            .map(|l| real.join(l))
            .filter(|l| l.is_dir())
            .map(|l| text(&l))
            .collect(),
        labels: vec![format!("directory {}", name(&real))],
        ..Toolchain::default()
    })
}

fn rust_spec(spec: &str) -> Option<Option<&str>> {
    let rest = spec.strip_prefix("rust")?;
    match rest.strip_prefix(':') {
        Some(version)
            if !version.is_empty()
                && version
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) =>
        {
            Some(Some(version))
        }
        None if rest.is_empty() => Some(None),
        _ => None,
    }
}

fn one(spec: &str) -> Result<Toolchain, Fail> {
    if spec == "none" {
        return Ok(Toolchain::default()); // the operator's explicit choice of system tools
    }
    if let Some(version) = rust_spec(spec) {
        return rust(version);
    }
    if expand(spec).join("pyvenv.cfg").is_file() {
        return venv(spec);
    }
    directory(spec)
}

/// Saved profiles live beside the workspaces directory.
fn profiles(state_root: &Path) -> Value {
    fs::read(state_root.join("toolchains.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

/// Lists, saves or (with no specifications) removes a named profile.
pub fn profile(name: Option<&str>, specs: &[String], state_root: &Path) -> Result<Value, Fail> {
    let mut data = match profiles(state_root) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let Some(name) = name else {
        return Ok(data.into());
    };
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
    if name == "rust"
        || name.len() > 32
        || !name.starts_with(|c: char| c.is_ascii_lowercase())
        || !name.chars().all(word)
    {
        return Err(Fail::Invalid(
            "Profile names are short lowercase words (not 'rust')".into(),
        ));
    }
    if specs.is_empty() {
        data.shift_remove(name);
    } else {
        let stored: Vec<String> = specs
            .iter()
            .map(|spec| {
                let keep = spec == "none" || spec == "rust" || spec.starts_with("rust:");
                if keep {
                    return spec.clone();
                }
                let path = expand(spec);
                text(&std::path::absolute(&path).unwrap_or(path))
            })
            .collect();
        // Validated now; mounts are validated again every time they are used.
        resolve(&stored, state_root)?;
        data.insert(name.to_owned(), stored.into());
    }
    fs::create_dir_all(state_root).map_err(|e| Fail::Runtime(e.to_string()))?;
    let content = serde_json::to_string_pretty(&data).map_err(|e| Fail::Runtime(e.to_string()))?;
    super::atomic(&state_root.join("toolchains.json"), content.as_bytes())?;
    Ok(data.into())
}

/// Merges several specifications; saved profile names expand to their members.
pub fn resolve(specs: &[String], state_root: &Path) -> Result<Toolchain, Fail> {
    let saved = profiles(state_root);
    let mut result = Toolchain::default();
    for spec in specs {
        let members = match saved[spec.as_str()].as_array() {
            Some(members) => members
                .iter()
                .filter_map(|m| m.as_str().map(str::to_owned))
                .collect(),
            None => vec![spec.clone()],
        };
        for item in members {
            result.merge(one(&item)?);
        }
    }
    Ok(result)
}

/// Suggestions only; the operator must still name them.
pub fn discover(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for name in [".venv", "venv"] {
        if root.join(name).join("pyvenv.cfg").is_file() {
            found.push(text(&root.join(name)));
        }
    }
    if root.join("Cargo.toml").is_file() {
        let listed = |folder: PathBuf, wanted: &dyn Fn(&str) -> bool| {
            let mut files: Vec<PathBuf> = fs::read_dir(folder)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .filter(|e| wanted(&e.file_name().to_string_lossy()))
                .map(|e| e.path())
                .collect();
            files.sort();
            files
        };
        let mut files = listed(root.to_owned(), &|n| n.starts_with("rust-toolchain"));
        files.extend(listed(root.join(".github/workflows"), &|n| {
            n.ends_with(".yml")
        }));
        let content: String = files
            .iter()
            .filter_map(|f| fs::read(f).ok())
            .map(|raw| String::from_utf8_lossy(&raw).into_owned())
            .collect();
        let pattern = regex::Regex::new(
            r#"cargo \+([0-9][0-9.]+)|toolchain install ([0-9][0-9.]+)|channel *= *"([^"]+)""#,
        )
        .expect("valid pattern");
        let version = pattern.captures(&content).and_then(|c| {
            (1..=3)
                .find_map(|i| c.get(i))
                .map(|m| m.as_str().to_owned())
        });
        found.push(version.map_or_else(|| "rust".into(), |v| format!("rust:{v}")));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homes_credential_locations_and_shallow_directories_are_refused() {
        let home = home();
        for path in ["/", "/etc", &text(&home), &text(&home.join(".ssh"))] {
            assert!(checked(path).is_err(), "{path}");
        }
        let directory = tempfile::tempdir().unwrap();
        let tools = directory.path().join("tools");
        fs::create_dir_all(tools.join("bin")).unwrap();
        assert!(checked(&text(&tools)).is_ok());
        fs::write(tools.join(".env"), "").unwrap();
        assert!(checked(&text(&tools)).is_err());
        assert_eq!(rust_spec("rust:1.89"), Some(Some("1.89")));
        assert_eq!(rust_spec("rusty"), None);
    }
}
