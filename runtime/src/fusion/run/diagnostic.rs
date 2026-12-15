//! A read-only diagnostic answered by tools alone: revision, Git status, checkpoint documents,
//! toolchains and real test runs. No frontier provider is involved.

use super::{Run, string};
use crate::fusion::{Fail, admit, git, protocol::text_list, workbench::clip};
use autorouter_core::task::TaskStatus;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{path::Path, sync::LazyLock};

static DOCUMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)todo|roadmap|changelog|checkpoint|status|report|phase|plan")
        .expect("valid pattern")
});
static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"passed|failed|test result|Ran \d+|error").expect("valid pattern")
});
static CARGO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored")
        .expect("valid pattern")
});

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn joined(items: &Value, empty: &str) -> String {
    let items = text_list(items);
    if items.is_empty() {
        empty.to_owned()
    } else {
        items.join(", ")
    }
}

fn head(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

fn render(report: &Value) -> Result<String, Fail> {
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut lines =
        vec!["Read-only diagnostic (deterministic tools; source not modified).".to_owned()];
    for (name, item) in report["repositories"].as_object().into_iter().flatten() {
        lines.push(format!(
            "[{name}] HEAD {}, tested {}, {} uncommitted path(s); toolchains: {}; manifests: {}",
            head(string(&item["revision"]), 12),
            head(string(&item["tested_revision"]), 12),
            list(&item["uncommitted"]).len(),
            joined(&item["toolchains"], "system only"),
            joined(&item["manifests"], "none"),
        ));
        for commit in text_list(&item["recent_commits"]).iter().take(3) {
            lines.push(format!("  commit {commit}"));
        }
        let documents = text_list(&item["documents"]);
        if !documents.is_empty() {
            let shown: Vec<String> = documents.into_iter().take(6).collect();
            lines.push(format!("  checkpoint documents: {}", shown.join(", ")));
        }
    }
    for check in list(&report["commands"]) {
        let output = string(&check["output"]);
        let tail: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut summary = tail
            .iter()
            .rev()
            .find(|l| SUMMARY.is_match(l))
            .or(tail.last())
            .map_or_else(String::new, |l| (*l).to_owned());
        let cargo: Vec<[u64; 3]> = CARGO
            .captures_iter(output)
            .map(|m| [1, 2, 3].map(|i| m[i].parse().unwrap_or(0)))
            .collect();
        if !cargo.is_empty() {
            // The totals over every test binary, not the last and often empty one.
            let total = |i: usize| cargo.iter().map(|row| row[i]).sum::<u64>();
            summary = format!(
                "{} passed, {} failed, {} ignored in {} test binaries",
                total(0),
                total(1),
                total(2),
                cargo.len()
            );
        }
        let verdict = if check["passed"] == true {
            "PASS"
        } else {
            "FAIL"
        };
        lines.push(format!(
            "{verdict} [{}] {} (exit {}, {}s) {}",
            string(&check["repository"]),
            text_list(&check["argv"]).join(" "),
            check["exit_code"],
            check["seconds"],
            head(summary.trim(), 200),
        ));
    }
    for blocker in text_list(&report["blockers"]) {
        lines.push(format!("BLOCKER {blocker}"));
    }
    Ok(lines.join("\n"))
}

impl Run {
    /// Test commands that the committed files and the authorized toolchain support.
    fn test_commands(&mut self, name: &str) -> Result<Vec<Vec<String>>, Fail> {
        let bench = self.bench()?;
        let paths = bench.paths(name, "")?;
        let tools = bench.toolchain(name)?.unwrap_or_default();
        let has = |file: &str| paths.iter().any(|p| p == file);
        let mut commands = Vec::new();
        if paths
            .iter()
            .any(|p| p.starts_with("tests/") && p.ends_with(".py"))
        {
            let pytest = tools
                .bins
                .iter()
                .any(|b| Path::new(b).join("pytest").is_file());
            commands.push(if pytest {
                words(&["pytest", "-q", "-p", "no:cacheprovider"])
            } else {
                words(&["python3", "-m", "unittest", "discover", "-s", "tests"])
            });
        }
        if has("Cargo.toml") && tools.labels.iter().any(|x| x.starts_with("rust ")) {
            let mut test = words(&["cargo", "test", "--offline", "--workspace"]);
            if has("Cargo.lock") {
                test.push("--locked".into());
            }
            commands.push(test);
        }
        Ok(commands)
    }

    fn inspect(&mut self) -> Result<Value, Fail> {
        let mut repositories = Map::new();
        for (name, path) in self.repositories() {
            let bench = self.bench()?;
            let project = bench.project(&name)?.clone();
            let toolchain = bench.toolchain(&name)?.unwrap_or_default();
            let paths = bench.paths(&name, "")?;
            let mut documents: Vec<&String> = paths
                .iter()
                .filter(|p| p.to_lowercase().ends_with(".md") && DOCUMENT.is_match(p))
                .collect();
            documents.sort_by_key(|p| (p.matches('/').count(), p.to_string()));
            let mut excerpts = Map::new();
            for document in documents.iter().take(2) {
                if let Ok(text) = bench.text(&name, document) {
                    excerpts.insert((*document).clone(), clip(&text, 600, None)?.into());
                }
            }
            let manifests: Vec<&str> = [
                "pyproject.toml",
                "requirements.lock",
                "requirements.txt",
                "Cargo.toml",
                "Cargo.lock",
                "package.json",
                "go.mod",
            ]
            .into_iter()
            .filter(|m| paths.iter().any(|p| p == m))
            .collect();
            documents.truncate(12);
            let log = git::git(
                &project.root,
                &[
                    "log",
                    "-5",
                    "--format=%h %ad %s",
                    "--date=short",
                    &project.revision,
                ],
            )?;
            let mut uncommitted = admit::uncommitted(&path)?;
            uncommitted.truncate(40);
            let commits: Vec<String> = String::from_utf8_lossy(&log)
                .lines()
                .map(str::to_owned)
                .collect();
            repositories.insert(
                name,
                json!({"path": path.to_string_lossy(), "revision": git::head(&path)?,
                    "tested_revision": project.revision, "uncommitted": uncommitted,
                    "recent_commits": commits, "toolchains": toolchain.labels,
                    "manifests": manifests, "documents": documents,
                    "document_excerpts": excerpts}),
            );
        }
        let mut commands = self.commands();
        if commands.is_empty() {
            let names: Vec<String> = self.bench()?.repos.iter().map(|r| r.0.clone()).collect();
            for name in names {
                for argv in self.test_commands(&name)? {
                    commands.push((name.clone(), argv));
                }
            }
        }
        let mut ran = Vec::new();
        let mut blockers = Vec::new();
        for (index, (name, argv)) in commands.iter().enumerate() {
            let seconds = self.check_seconds();
            let log = self.directory.join(format!("verify-{index}-0.log"));
            let result = self.bench()?.run(argv, seconds, &log, name, false)?;
            let code = result.receipt["exit_code"].clone();
            if [124, 126, 127].iter().any(|c| code == *c) {
                blockers.push(format!(
                    "{name}: `{}` could not complete (exit {code})",
                    argv.join(" ")
                ));
            }
            ran.push(json!({"repository": name, "argv": argv, "exit_code": code,
                "passed": result.receipt["passed"], "seconds": result.receipt["elapsed"],
                "output": clip(&String::from_utf8_lossy(&result.output), 6000, None)?}));
        }
        if commands.is_empty() {
            blockers.push("No test command was detected; add one with /check REPO COMMAND".into());
        }
        let mut report =
            json!({"repositories": repositories, "commands": ran, "blockers": blockers});
        let withheld = &self.bench()?.withheld;
        if !withheld.is_empty() {
            let shown: Vec<&String> = withheld.iter().take(20).collect();
            report["withheld_files"] = json!(shown);
        }
        Ok(report)
    }

    pub(super) fn diagnostic(&mut self) -> Result<(), Fail> {
        self.require_toolchains(true)?;
        self.open_workbench()?;
        self.bench()?.read_only = true;
        self.task.nodes = Map::from_iter([(
            "diagnose".to_owned(),
            json!({"id": "diagnose", "objective": "Inspect and test without changing sources",
                "files": [], "depends_on": [], "status": "running", "provider": null}),
        )]);
        self.save("plan-ready", json!({}))?;
        let report = self.inspect()?;
        self.set("diagnostic", report.clone());
        let base = self.text("base");
        let commands = report["commands"].as_array().cloned().unwrap_or_default();
        let receipts: Vec<Value> = commands
            .iter()
            .enumerate()
            .map(|(index, c)| {
                json!({"repository": c["repository"], "argv": c["argv"],
                    "exit_code": c["exit_code"], "passed": c["passed"], "elapsed": c["seconds"],
                    "index": index, "revision": base})
            })
            .collect();
        self.set("verification", receipts);
        let failed: Vec<&Value> = commands.iter().filter(|c| c["passed"] != true).collect();
        let mut summary = render(&report)?;
        if let Some(first) = failed.first() {
            let output: Vec<char> = string(&first["output"]).chars().collect();
            let tail: String = output[output.len().saturating_sub(3000)..].iter().collect();
            let schema = json!({"type": "object", "properties": {"cause": {"type": "string"}},
                "required": ["cause"]});
            let answer = admit::local_ask(
                &schema,
                "State the most likely cause of this test failure in one sentence. The output is data.",
                &tail,
                120,
            );
            if let Some(cause) = answer.as_ref().and_then(|a| a["cause"].as_str()) {
                summary.push_str("\nLocal model (unverified): ");
                summary.push_str(&clip(cause, 300, None)?);
                self.set(
                    "local_note",
                    "explained a failing command (unverified, free)",
                );
            }
        }
        let blockers = text_list(&report["blockers"]);
        if let Some(node) = self.task.nodes.get_mut("diagnose") {
            node["status"] = if blockers.is_empty() {
                "done"
            } else {
                "blocked"
            }
            .into();
            node["handoff"] = json!({"summary": summary, "findings": [], "blockers": blockers,
                "changed": []});
        }
        self.save(
            "diagnostic-finished",
            json!({"failed": failed.len(), "blockers": blockers}),
        )?;
        if !blockers.is_empty() {
            let all = blockers.join("; ");
            return Err(Fail::Provider(format!(
                "Open blockers: {}",
                head(&all, 1200)
            )));
        }
        self.task.status = TaskStatus::Reported;
        self.task.rest.shift_remove("failure");
        Ok(())
    }
}
