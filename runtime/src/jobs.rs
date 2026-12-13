//! Durable, explicitly authorized background jobs. A systemd timer runs one worker pass at a time.
use crate::registry;
use crate::rpc::Result;
use autorouter_core::State;
use autorouter_runtime::scheduler::{Job, Queue, Status, now};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

const RESUME_PROMPT: &str = "Continue the earlier task from where it stopped. \
    Check the current state before repeating any change.";

fn add(queue: &Queue, args: &[String]) -> Result<()> {
    let usage = "Usage: autorouter job add [--auto-resume] [--dir DIR] [--attempts N] [--timeout SECONDS] -- TASK";
    let mut auto_resume = false;
    let mut directory = std::env::current_dir()?;
    let (mut max_attempts, mut timeout_seconds) = (3u8, 1800u64);
    let mut rest = args.iter();
    loop {
        match rest.next().map(String::as_str) {
            Some("--auto-resume") => auto_resume = true,
            Some("--dir") => directory = PathBuf::from(rest.next().ok_or(usage)?),
            Some("--attempts") => max_attempts = rest.next().ok_or(usage)?.parse()?,
            Some("--timeout") => timeout_seconds = rest.next().ok_or(usage)?.parse()?,
            Some("--") => break,
            _ => return Err(usage.into()),
        }
    }
    let prompt = rest.cloned().collect::<Vec<_>>().join(" ");
    let directory = directory.canonicalize()?;
    if !directory.is_dir()
        || directory == Path::new("/")
        || Some(&directory) == crate::home().ok().as_ref()
    {
        return Err("Choose a project directory, not the filesystem root or your home".into());
    }
    let job = queue.add(
        prompt,
        directory,
        auto_resume,
        max_attempts,
        timeout_seconds,
    )?;
    println!("{}", job.id);
    Ok(())
}

pub(crate) async fn command(args: &[String], state: &State) -> Result<()> {
    let queue = Queue::open(state)?;
    let Some((action, rest)) = args.split_first() else {
        return list(&queue);
    };
    match (action.as_str(), rest) {
        ("add", rest) => add(&queue, rest),
        ("list", []) => list(&queue),
        ("show", [id]) => crate::print_json(&json!(queue.get(id)?)),
        ("work", []) => work(&queue, state).await,
        ("cancel" | "pause" | "resume", [id]) => queue.change(action, id),
        ("clear", []) => {
            let _lock = queue.lock()?;
            for job in queue.all()? {
                if matches!(
                    job.status,
                    Status::Completed | Status::Failed | Status::Cancelled
                ) {
                    fs::remove_file(queue.directory().join(format!("{}.json", job.id)))?;
                    let _ = fs::remove_file(queue.cancel_marker(&job.id));
                }
            }
            Ok(())
        }
        _ => Err("Usage: autorouter job [add|list|show|pause|resume|cancel|clear|work]".into()),
    }
}

fn list(queue: &Queue) -> Result<()> {
    let jobs: Vec<_> = queue
        .all()?
        .iter()
        .map(|job| {
            json!({"id": job.id, "status": job.status, "attempts": job.attempts,
                   "directory": job.directory, "resumeAfter": job.resume_after,
                   "note": job.note})
        })
        .collect();
    crate::print_json(&json!({"jobs": jobs}))
}

/// None when included usage is available; otherwise whether and when it returns.
async fn blocked(state: &State) -> Result<Option<Option<u64>>> {
    let mut rpc = crate::connect(state, false).await?;
    let limits = rpc.call("account/rateLimits/read", json!({})).await?;
    rpc.close().await;
    if registry::included_only(&limits) {
        return Ok(None);
    }
    Ok(Some(
        registry::exhausted_for(&limits)
            .filter(|_| registry::spend_free(&limits))
            .map(|wait| now() + wait),
    ))
}

/// One pass: settle stale states, then run at most one queued job.
async fn work(queue: &Queue, state: &State) -> Result<()> {
    let Some(_worker) = queue.worker_lock()? else {
        return Ok(());
    };
    let mut next = None;
    {
        let _lock = queue.lock()?;
        for mut job in queue.all()? {
            if job.status == Status::Running {
                // Its worker died, so what it changed is unknown. Never replay that unasked.
                queue.set(
                    &mut job,
                    Status::Paused,
                    "interrupted while running; inspect the directory, then autorouter job resume",
                )?;
            } else if job.status == Status::ProviderExhausted
                && job.resume_after.is_some_and(|reset| now() >= reset)
            {
                if job.auto_resume && job.attempts < job.max_attempts {
                    queue.set(&mut job, Status::Queued, "allowance window reset")?;
                } else {
                    queue.set(
                        &mut job,
                        Status::Paused,
                        "allowance returned; resume to continue",
                    )?;
                }
            }
            if next.is_none() && job.status == Status::Queued {
                next = Some(job);
            }
        }
    }
    let Some(job) = next else {
        return Ok(());
    };
    if let Some(reset) = blocked(state).await? {
        return hold(queue, reset);
    }
    let mut job = {
        let _lock = queue.lock()?;
        let mut job = queue.get(&job.id)?;
        if job.status != Status::Queued {
            return Ok(());
        }
        job.attempts += 1;
        let _ = fs::remove_file(queue.cancel_marker(&job.id));
        queue.set(&mut job, Status::Running, "running")?;
        job
    };
    let outcome = execute(queue, &mut job).await;
    let exhausted = match &outcome {
        Ok(Outcome::Failed(_)) | Err(_) => blocked(state).await.ok().flatten().flatten(),
        _ => None,
    };
    let _lock = queue.lock()?;
    match (outcome, exhausted) {
        (Ok(Outcome::Completed), _) => queue.set(&mut job, Status::Completed, "finished"),
        (Ok(Outcome::Cancelled), _) => {
            queue.set(&mut job, Status::Cancelled, "cancelled while running")
        }
        (_, Some(reset)) => {
            job.resume_after = Some(reset);
            queue.set(
                &mut job,
                Status::ProviderExhausted,
                "included usage ran out mid-job",
            )
        }
        (Ok(Outcome::Failed(why)), None) => queue.set(&mut job, Status::Failed, why),
        (Err(error), None) => queue.set(&mut job, Status::Failed, error.to_string()),
    }
}

/// Stop requesting inference: park every queued job until the reset.
fn hold(queue: &Queue, reset: Option<u64>) -> Result<()> {
    let _lock = queue.lock()?;
    for mut job in queue.all()? {
        if job.status != Status::Queued {
            continue;
        }
        match reset {
            Some(reset) => {
                job.resume_after = Some(reset);
                queue.set(
                    &mut job,
                    Status::ProviderExhausted,
                    "included usage is exhausted",
                )?;
            }
            None => queue.set(
                &mut job,
                Status::Paused,
                "usage is unverified or could be billed; check autorouter usage",
            )?,
        }
    }
    Ok(())
}

enum Outcome {
    Completed,
    Cancelled,
    Failed(String),
}

async fn execute(queue: &Queue, job: &mut Job) -> Result<Outcome> {
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command.arg("exec").arg("--json");
    let prompt = match &job.thread {
        Some(thread) => {
            command.args(["--resume-thread", thread]);
            RESUME_PROMPT
        }
        None => &job.prompt,
    };
    let mut child = command
        .args(["--", prompt])
        .current_dir(&job.directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = child
        .id()
        .and_then(|id| rustix::process::Pid::from_raw(id as i32))
        .ok_or("Job process did not start")?;
    let mut lines = BufReader::new(child.stdout.take().ok_or("Missing job output")?).lines();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(job.timeout_seconds);
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut finished = false;
    let stopped = loop {
        tokio::select! {
            line = lines.next_line() => match line? {
                Some(line) => {
                    let event: Value = serde_json::from_str(&line).unwrap_or_default();
                    if let Some(thread) = event["thread_id"].as_str().filter(|t| crate::session_id(t)) {
                        // Saved at once, so a later attempt continues this conversation.
                        job.thread = Some(thread.to_owned());
                        queue.put(job)?;
                    }
                    if event["type"] == "turn.completed" {
                        job.usage = event["usage"].clone();
                        finished = true;
                    }
                }
                None => break None,
            },
            _ = tick.tick() => {
                if queue.cancel_marker(&job.id).exists() {
                    break Some(Outcome::Cancelled);
                }
                if tokio::time::Instant::now() >= deadline {
                    break Some(Outcome::Failed("time budget exhausted".into()));
                }
            }
        }
    };
    if let Some(outcome) = stopped {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        child.wait().await?;
        return Ok(outcome);
    }
    let status = child.wait().await?;
    Ok(if status.success() && finished {
        Outcome::Completed
    } else {
        Outcome::Failed(format!("the task process ended with {status}"))
    })
}
