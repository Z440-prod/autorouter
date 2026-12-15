//! Runs one deterministic agent task through the shared engine, without the AutoRouter executable
//! and without any model: the offline fixture provider answers. It creates a repository, lets the
//! agent repair a failing test through the mediated workbench and sandbox, and checks the
//! published branch.
//!
//!     cargo run --release            # needs git, python3 and Bubblewrap

use autorouter_core::task::{Store, TaskStatus};
use autorouter_runtime::fusion::admit::{Environment, Outcome, command};
use serde_json::json;
use std::{error::Error, fs, path::Path, process::Command};

fn git(repository: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new("git")
        .args(["-c", "user.name=forge", "-c", "user.email=forge@invalid"])
        .args(args)
        .current_dir(repository)
        .output()?;
    if !output.status.success() {
        return Err(format!("git {args:?} failed").into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The state database of the one workspace this program used.
fn database(home: &Path) -> Result<std::path::PathBuf, Box<dyn Error>> {
    let workspace = fs::read_dir(home.join("workspaces"))?
        .next()
        .ok_or("no workspace was recorded")??;
    Ok(workspace.path().join("fusion/tasks.sqlite"))
}

fn main() -> Result<(), Box<dyn Error>> {
    let base = std::env::temp_dir().join(format!("forge-consumer-{}", std::process::id()));
    // Under $HOME: the sandbox gives commands their own private /tmp.
    let base = std::env::var_os("HOME").map_or(base.clone(), |home| {
        Path::new(&home).join(base.file_name().unwrap_or_default())
    });
    let (repository, home) = (base.join("repository"), base.join("state"));
    fs::create_dir_all(&repository)?;
    fs::write(repository.join("value.py"), "VALUE = 1\n")?;
    fs::write(
        repository.join("test_value.py"),
        "import unittest, value\n\n\nclass Value(unittest.TestCase):\n    def test_value(self):\n        self.assertEqual(value.VALUE, 2)\n",
    )?;
    git(&repository, &["init", "-q"])?;
    git(&repository, &["add", "-A"])?;
    git(&repository, &["commit", "-qm", "base"])?;

    // What the scripted model does at each step.
    let fixture = base.join("fixture.json");
    fs::write(
        &fixture,
        json!({
            "investigate": {"calls": [{"tool": "read_file", "args": {"path": "value.py"}}],
                "reply": {"summary": "VALUE is wrong", "plan": ["set VALUE to 2"],
                          "needs_changes": true, "blockers": []}},
            "implement": {"calls": [{"tool": "write_file",
                                     "args": {"path": "value.py", "content": "VALUE = 2\n"}}],
                "reply": {"summary": "Set VALUE", "findings": [], "blockers": [],
                          "next_action": "Merge."}},
        })
        .to_string(),
    )?;

    // SAFETY: no other thread exists yet, so changing the environment cannot race a reader.
    unsafe { std::env::set_var("AUTOROUTER_HOME", &home) };
    std::env::set_current_dir(&repository)?;
    let fixture = fixture.display().to_string();
    let arguments: Vec<String> = [
        "Fix the failing test",
        "--provider",
        "mock",
        "--mock",
        &fixture,
        "--agent",
        "on",
        "--verify",
        "python3 -m unittest -q",
        "--quiet",
    ]
    .map(str::to_owned)
    .into();
    let outcome = command(&arguments, &Environment { codex: None });
    let code = match outcome {
        Outcome::Done(code) => code,
        Outcome::Fallback(reason) => return Err(format!("not handled natively: {reason}").into()),
    };

    let task = Store::open(&database(&home)?)?
        .recent(1)?
        .pop()
        .ok_or("no task was recorded")?;
    let branch = format!("autorouter/fusion/{}", task.id);
    let published = git(&repository, &["show", &format!("{branch}:value.py")])?;
    let untouched = fs::read_to_string(repository.join("value.py"))?;
    std::env::set_current_dir("/")?;
    fs::remove_dir_all(&base)?;
    if code != 0 || task.status != TaskStatus::Verified {
        return Err(format!("the task ended as {}", task.status.as_str()).into());
    }
    if published != "VALUE = 2" || untouched != "VALUE = 1\n" {
        return Err("the published change or the working tree is wrong".into());
    }
    eprintln!("forge-consumer: verified on {branch}; the working tree was not modified");
    Ok(())
}
