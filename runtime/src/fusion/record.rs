//! The concise, evidence-bearing note a verified task leaves in the project vault.

use autorouter_core::validity::{self, ABSENT, MAX_DEPENDS};
use serde_json::{Map, Value};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// Files whose change can alter behaviour without any source file changing.
const MANIFESTS: [&str; 22] = [
    "Cargo.toml",
    "Cargo.lock",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "pyproject.toml",
    "requirements.txt",
    "uv.lock",
    "poetry.lock",
    "go.mod",
    "go.sum",
    "rust-toolchain.toml",
    "Dockerfile",
    "rust-toolchain",
    ".cargo/config.toml",
    ".tool-versions",
    ".nvmrc",
    ".python-version",
    "tsconfig.json",
    "Makefile",
    "CMakeLists.txt",
];

pub(super) struct Note {
    pub text: String,
    /// Set when an equivalent note already exists: its name, and `text` is what it should hold.
    pub existing: Option<String>,
    pub name: String,
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn clip(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(limit).collect()
}

/// `YYYY-MM-DDTHH:MM:SSZ`.
fn utc(seconds: u64) -> String {
    let (days, rest) = ((seconds / 86_400) as i64, seconds % 86_400);
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day = shifted - era * 146_097;
    let year_of_era = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day_of_year = day - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = (shifted_month + 2) % 12 + 1;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The paths the task changed, read, cited or ran, and the manifests above them.
fn depends(root: &Path, state: &Value, revision: &str) -> (Vec<String>, bool) {
    let nodes: Vec<&Value> = state["nodes"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .collect();
    let mut changed = BTreeSet::new();
    let mut used = BTreeSet::new();
    let strings = |value: &Value| {
        items(value)
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    changed.extend(strings(&state["integration"]["changed"]));
    for node in &nodes {
        changed.extend(strings(&node["handoff"]["changed"]));
        used.extend(strings(&node["files"]));
        used.extend(
            items(&node["handoff"]["evidence"])
                .filter_map(|e| e["path"].as_str().map(str::to_owned)),
        );
    }
    for key in ["files", "context", "explicit_context", "reads"] {
        used.extend(strings(&state[key]));
    }
    // A command that names a tracked file depends on it.
    used.extend(
        items(&state["verification"])
            .flat_map(|r| strings(&r["argv"]))
            .filter(|a| validity::committed(root, revision, a).is_some_and(|hash| hash != ABSENT)),
    );
    used.extend(changed.iter().cloned());

    let mut manifests = BTreeSet::new();
    for path in &used {
        for folder in Path::new(path).ancestors().skip(1) {
            manifests.extend(
                MANIFESTS
                    .iter()
                    .filter_map(|m| folder.join(m).to_str().map(str::to_owned)),
            );
        }
    }
    let (mut lines, mut partial) = (Vec::new(), false);
    // Changed files first, so truncation drops the weakest evidence.
    let ordered = changed
        .iter()
        .chain(used.difference(&changed))
        .map(|p| (p, false))
        .chain(manifests.difference(&used).map(|p| (p, true)));
    for (path, manifest) in ordered {
        if path.contains(['\n', '\r']) {
            partial = true;
            continue;
        }
        match validity::committed(root, revision, path) {
            // A path that was never there says nothing, unless the task removed it.
            Some(hash) if hash == ABSENT && (manifest || !changed.contains(path)) => (),
            Some(hash) if lines.len() < MAX_DEPENDS => lines.push(format!("{hash} {path}")),
            _ => partial = true,
        }
    }
    (lines, partial)
}

fn body(state: &Value) -> String {
    let nodes: Vec<&Value> = state["nodes"]
        .as_object()
        .into_iter()
        .flat_map(Map::values)
        .collect();
    let list = |key: &str| -> Vec<String> {
        let mut seen = BTreeSet::new();
        nodes
            .iter()
            .flat_map(|n| items(&n["handoff"][key]))
            .filter_map(Value::as_str)
            .map(|v| clip(v, 140))
            .filter(|v| !v.is_empty() && seen.insert(v.clone()))
            .take(4)
            .collect()
    };
    let mut body = format!(
        "# {}\n",
        clip(state["objective"].as_str().unwrap_or(""), 160)
    );
    let summary = ["repair", "implement", "work", "investigate"]
        .iter()
        .find_map(|n| state["nodes"][n]["handoff"]["summary"].as_str())
        .unwrap_or("");
    if !summary.is_empty() {
        body += &format!("{}\n", clip(summary, 240));
    }
    let mut section = |title: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            body += &format!("{title}:\n- {}\n", lines.join("\n- "));
        }
    };
    section("Findings reported by the model", list("findings"));
    section(
        "Did not work",
        items(&state["attempts"])
            .filter_map(|a| a["failure"].as_str())
            .map(|f| clip(f, 140))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(3)
            .collect(),
    );
    section(
        "Verified by",
        items(&state["verification"])
            .filter(|r| r["passed"] == true)
            .map(|r| {
                let argv: Vec<&str> = items(&r["argv"]).filter_map(Value::as_str).collect();
                clip(&argv.join(" "), 140)
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(3)
            .collect(),
    );
    body
}

/// A note's digest ignores when it was last verified, which is the one line that moves.
pub(super) fn digest(text: &str) -> String {
    let kept: String = text
        .split_inclusive('\n')
        .filter(|l| !l.starts_with("verified: "))
        .collect();
    validity::digest(kept.as_bytes())[..16].to_owned()
}

/// The vault's task notes with their parsed frontmatter.
fn notes(vault: &Path) -> impl Iterator<Item = (PathBuf, String)> {
    fs::read_dir(vault)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name().to_string_lossy().starts_with("Fusion-")
                && e.file_type().is_ok_and(|t| t.is_file())
        })
        .filter_map(|e| Some((e.path(), fs::read_to_string(e.path()).ok()?)))
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split("---\n")
        .nth(1)?
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(": "))
}

/// The file lines of a record, and the tool versions and build settings that go with them.
fn environment(depends: &[String]) -> String {
    let mut lines: String = depends.iter().map(|d| format!("depends: {d}\n")).collect();
    let tools = validity::tools_for(depends.iter().filter_map(|d| Some(d.split_once(' ')?.1)));
    for tool in &tools {
        match validity::tool_version(tool) {
            Some(hash) => lines += &format!("tool: {hash} {tool}\n"),
            None => lines += "partial: true\n",
        }
    }
    if !tools.is_empty() {
        lines += &format!("env: {}\n", validity::settings_fingerprint());
    }
    lines
}

/// What an operator or an agent saves by hand with `autorouter knowledge record`.
pub(super) struct Manual<'a> {
    pub class: &'a str,
    pub text: &'a str,
    pub depends: &'a [String],
    pub interfaces: &'a [String],
    /// The check that was run and passed. Without one the record is not verified.
    pub checked: Option<&'a str>,
}

/// The name and text of a hand-written record.
pub(super) fn manual(
    root: &Path,
    revision: &str,
    now: u64,
    record: &Manual,
) -> Result<(String, String), String> {
    let mut depends = Vec::new();
    for path in record.depends {
        let hash = validity::fingerprint(root, path)
            .filter(|h| h != ABSENT && !path.contains(['\n', '\r']))
            .ok_or_else(|| {
                format!("{path} is not a file that can be checked in this repository")
            })?;
        depends.push(format!("{hash} {path}"));
    }
    let status = if record.checked.is_some() && record.class != "hypothesis" {
        "verified"
    } else {
        "unverified"
    };
    let date = utc(now);
    let mut front = format!(
        "---\nautorouter_record: 1\nkind: manual\nclass: {}\nproject: {}\n\
         git_revision: {revision}\ncreated: {date}\nverified: {date}\nstatus: {status}\n",
        record.class,
        validity::project_id(root).unwrap_or_default(),
    );
    front += &environment(&depends);
    for name in record.interfaces {
        front += &format!("interface: {}\n", clip(name, 80));
    }
    let title: String = record.text.chars().take(600).collect();
    let mut body = format!("# {}\n", title.trim());
    if let Some(check) = record.checked {
        body += &format!("Checked by:\n- {}\n", clip(check, 140));
    }
    let key =
        validity::digest(format!("{}\n{}\n{body}", record.class, depends.join("\n")).as_bytes());
    Ok((
        format!("Note-{}.md", &key[..16]),
        format!("{front}---\n{body}"),
    ))
}

pub(super) fn compose(root: &Path, vault: &Path, state: &Value, revision: &str, now: u64) -> Note {
    let id = state["id"].as_str().unwrap_or("");
    let objective = state["objective"].as_str().unwrap_or("");
    let status = if state["status"] == "verified" {
        "verified"
    } else {
        "unverified"
    };
    let class = if objective
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| ["fix", "bug", "regression", "crash"].contains(&w.to_lowercase().as_str()))
    {
        "bugfix"
    } else {
        "finding"
    };
    let project = validity::project_id(root).unwrap_or_default();
    let (depends, partial) = depends(root, state, revision);
    let body = body(state);
    let subject =
        validity::digest(clip(objective, 2000).to_lowercase().as_bytes())[..16].to_owned();
    let fingerprints = environment(&depends);
    let evidence = format!("{class}\n{status}\n{partial}\n{fingerprints}\n{body}");
    let fingerprint = validity::digest(evidence.as_bytes())[..16].to_owned();
    let date = utc(now);

    let same_project = |text: &str| field(text, "project") == Some(project.as_str());
    if let Some((path, text)) = notes(vault)
        .find(|(_, t)| same_project(t) && field(t, "fingerprint") == Some(fingerprint.as_str()))
    {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        // A note the operator edited is theirs and is left as it is.
        let intact = name.ends_with(&format!("-{}.md", digest(&text)));
        let text = match field(&text, "verified") {
            Some(old) if intact => text.replacen(
                &format!("\nverified: {old}\n"),
                &format!("\nverified: {date}\n"),
                1,
            ),
            _ => text,
        };
        return Note {
            existing: Some(name.clone()),
            name,
            text,
        };
    }
    let mut front = format!(
        "---\nautorouter_record: 1\nkind: fusion-task\nclass: {class}\nproject: {project}\n\
         git_revision: {revision}\ncreated: {date}\nverified: {date}\nstatus: {status}\n\
         task: {id}\nsubject: {subject}\nfingerprint: {fingerprint}\n"
    );
    if partial {
        front += "partial: true\n";
    }
    front += &environment(&depends);
    if status == "verified" {
        for (path, _) in notes(vault)
            .filter(|(_, t)| same_project(t) && field(t, "subject") == Some(subject.as_str()))
        {
            if let Some(name) = path.file_name() {
                front += &format!("supersedes: {}\n", name.to_string_lossy());
            }
        }
    }
    let text = format!("{front}---\n{body}");
    let name = format!("Fusion-{id}-{}.md", digest(&text));
    Note {
        text,
        existing: None,
        name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_civil_utc() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_827_696), "2000-02-29T12:34:56Z");
        assert_eq!(utc(1_797_262_205), "2026-12-14T15:30:05Z");
    }
}
