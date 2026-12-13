//! The operator's saved workspace (repositories, toolchains, checks, dirty-tree policy) and the
//! publication journal. Registration is the authorization: nothing outside the primary repository is
//! read unless it is listed here or on the command line.

use super::{Fail, admit, atomic, git, toolchain};
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const DIRTY_MODES: [&str; 3] = ["ask", "committed", "snapshot"];

fn invalid(message: impl Into<String>) -> Fail {
    Fail::Invalid(message.into())
}

fn path_of(root: &Path) -> Result<PathBuf, Fail> {
    super::workspace_dir(root)
        .map(|d| d.join("fusion-workspace.json"))
        .map_err(|e| Fail::Runtime(e.to_string()))
}

fn load(root: &Path) -> Result<Value, Fail> {
    let mut data = json!({"repos": {}, "toolchains": {}, "verify": {}, "dirty": "ask"});
    match fs::read(path_of(root)?) {
        Ok(raw) => {
            let saved: Map<String, Value> =
                serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
            for (key, value) in saved {
                data[key] = value;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Fail::Runtime(error.to_string())),
    }
    Ok(data)
}

fn pretty(value: &Value) -> Result<Vec<u8>, Fail> {
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, formatter);
    serde::Serialize::serialize(value, &mut serializer)
        .map_err(|e| Fail::Runtime(e.to_string()))?;
    Ok(out)
}

/// One operator edit to the saved workspace.
pub fn update(
    root: &Path,
    state_root: &Path,
    action: &str,
    name: &str,
    values: &[String],
) -> Result<(), Fail> {
    let mut data = load(root)?;
    let known = name == "main" || data["repos"].get(name).is_some();
    match action {
        "add-repo" => {
            let given = values
                .first()
                .ok_or_else(|| invalid("Use add-repo NAME PATH"))?;
            let repos = admit::repo_specs(&[format!("{name}={given}")], root)?;
            data["repos"][name] = repos[name]["path"].clone();
        }
        "remove-repo" => {
            for section in ["repos", "toolchains", "verify"] {
                if let Some(map) = data[section].as_object_mut() {
                    map.shift_remove(name);
                }
            }
        }
        "toolchain" | "verify" => {
            if !known {
                return Err(invalid(format!("Register repository {name} first")));
            }
            let mut values = values.to_vec();
            if action == "toolchain" && values == ["suggested"] {
                let path = data["repos"][name]
                    .as_str()
                    .map_or_else(|| root.to_path_buf(), PathBuf::from);
                values = toolchain::discover(&path);
                if values.is_empty() {
                    return Err(invalid(format!("No toolchain is suggested for {name}")));
                }
            }
            if action == "toolchain" && !values.is_empty() {
                toolchain::resolve(&values, state_root)?;
            }
            let section = if action == "toolchain" {
                "toolchains"
            } else {
                "verify"
            };
            if values.is_empty() {
                // No value clears the entry.
                if let Some(map) = data[section].as_object_mut() {
                    map.shift_remove(name);
                }
            } else if action == "toolchain" {
                data[section][name] = values.into();
            } else {
                // Each verify call adds one command.
                let mut all = super::protocol::text_list(&data[section][name]);
                for value in values {
                    if !all.contains(&value) {
                        all.push(value);
                    }
                }
                data[section][name] = all.into();
            }
        }
        "dirty" => {
            let mode = values.first().map_or("", String::as_str);
            if !DIRTY_MODES.contains(&mode) {
                return Err(invalid("Use ask, committed or snapshot"));
            }
            data["dirty"] = mode.into();
        }
        _ => return Err(invalid("Unknown workspace action")),
    }
    let path = path_of(root)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| Fail::Runtime(e.to_string()))?;
    }
    atomic(&path, &pretty(&data)?)
}

/// The current state of every registered repository, for the operator.
pub fn describe(root: &Path, tasks: &[Value]) -> Result<Value, Fail> {
    let data = load(root)?;
    let mut all = vec![("main".to_owned(), root.display().to_string())];
    for (name, path) in data["repos"].as_object().into_iter().flatten() {
        all.push((name.clone(), path.as_str().unwrap_or_default().to_owned()));
    }
    let rows: Vec<Value> = all
        .into_iter()
        .map(|(name, path)| {
            let list = |section: &str| data[section].get(&name).cloned().unwrap_or(json!([]));
            let mut row = json!({"name": name, "path": path, "toolchains": list("toolchains"),
                                 "verify": list("verify")});
            let at = Path::new(&path);
            match git::head(at).and_then(|head| Ok((head, admit::uncommitted(at)?))) {
                Ok((head, dirty)) => {
                    row["revision"] = head.chars().take(12).collect::<String>().into();
                    row["uncommitted"] = dirty.len().into();
                    row["suggested_toolchains"] = toolchain::discover(at).into();
                }
                Err(error) => row["error"] = error.to_string().into(),
            }
            row["tasks"] = tasks
                .iter()
                .filter(|t| name == "main" || t["repos"].get(&name).is_some())
                .take(5)
                .map(|t| json!({"id": t["id"], "status": t["status"]}))
                .collect::<Vec<_>>()
                .into();
            row
        })
        .collect();
    Ok(json!({"dirty": data["dirty"], "repositories": rows}))
}
