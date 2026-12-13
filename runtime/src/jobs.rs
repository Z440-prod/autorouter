//! Durable, explicitly authorized background jobs. A systemd timer runs one worker pass at a time.
use crate::registry;
use crate::rpc::Result;
use autorouter_core::State;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};

const PROMPT_LIMIT: usize = 32 * 1024;
const QUEUE_LIMIT: usize = 256;
const RESUME_PROMPT: &str = "Continue the earlier task from where it stopped. \
    Check the current state before repeating any change.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Queued,
    Running,
    Paused,
    ProviderExhausted,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Job {
    id: String,
    prompt: String,
    directory: PathBuf,
    auto_resume: bool,
    max_attempts: u8,
    timeout_seconds: u64,
    status: Status,
    created: u64,
    updated: u64,
    attempts: u8,
    thread: Option<String>,
    resume_after: Option<u64>,
    note: String,
    usage: Value,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

struct Queue(State);

impl Queue {
    fn open(state: &State) -> Result<Self> {
        Ok(Self(State::open(state.path().join("jobs"))?))
    }

    fn all(&self) -> Result<Vec<Job>> {
        let mut jobs = Vec::new();
        for entry in fs::read_dir(self.0.path())? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.ends_with(".json")
                && let Some(job) = self.0.load::<Job>(&name)?
            {
                jobs.push(job);
            }
        }
        jobs.sort_by(|a, b| (a.created, &a.id).cmp(&(b.created, &b.id)));
        Ok(jobs)
    }

    fn get(&self, id: &str) -> Result<Job> {
        if !crate::session_id(id) {
            return Err("Invalid job identifier".into());
        }
        self.0
            .load(&format!("{id}.json"))?
            .ok_or("No such job".into())
    }

    fn put(&self, job: &mut Job) -> Result<()> {
        job.updated = now();
        self.0.save(&format!("{}.json", job.id), job)
    }

    fn set(&self, job: &mut Job, status: Status, note: impl Into<String>) -> Result<()> {
        job.status = status;
        job.note = note.into();
        self.put(job)
    }

    fn cancel_marker(&self, id: &str) -> PathBuf {
        self.0.path().join(format!("{id}.cancel"))
    }

    /// Held by the one worker pass that may run a job.
    fn worker_lock(&self) -> Result<Option<File>> {
        let lock = File::options()
            .create(true)
            .append(true)
            .open(self.0.path().join("worker.lock"))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(lock)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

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
    if prompt.trim().is_empty() || prompt.len() > PROMPT_LIMIT {
        return Err("A task of at most 32 KiB is required after --".into());
    }
    if !(1..=10).contains(&max_attempts) || !(10..=14_400).contains(&timeout_seconds) {
        return Err("Attempts must be 1-10 and the timeout 10-14400 seconds".into());
    }
    let directory = directory.canonicalize()?;
    if !directory.is_dir()
        || directory == Path::new("/")
        || Some(&directory) == crate::home().ok().as_ref()
    {
        return Err("Choose a project directory, not the filesystem root or your home".into());
    }
    if queue.all()?.len() >= QUEUE_LIMIT {
        return Err("The queue is full; remove finished jobs with autorouter job clear".into());
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let mut job = Job {
        id: format!("job-{:x}-{:x}", nanos, std::process::id()),
        prompt,
        directory,
        auto_resume,
        max_attempts,
        timeout_seconds,
        status: Status::Queued,
        created: now(),
        updated: now(),
        attempts: 0,
        thread: None,
        resume_after: None,
        note: "waiting for the worker".into(),
        usage: Value::Null,
    };
    queue.put(&mut job)?;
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
        ("cancel" | "pause" | "resume", [id]) => change(&queue, action, id),
        ("clear", []) => {
            let _lock = queue.0.lock_preferences()?;
            for job in queue.all()? {
                if matches!(
                    job.status,
                    Status::Completed | Status::Failed | Status::Cancelled
                ) {
                    fs::remove_file(queue.0.path().join(format!("{}.json", job.id)))?;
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

fn change(queue: &Queue, action: &str, id: &str) -> Result<()> {
    let _lock = queue.0.lock_preferences()?;
    let mut job = queue.get(id)?;
    match (action, job.status) {
        // The worker owns a running job; it sees the marker and stops the process tree.
        ("cancel", Status::Running) => Ok(File::create(queue.cancel_marker(id)).map(drop)?),
        ("cancel", Status::Queued | Status::Paused | Status::ProviderExhausted) => {
            queue.set(&mut job, Status::Cancelled, "cancelled by the user")
        }
        ("pause", Status::Queued | Status::ProviderExhausted) => {
            queue.set(&mut job, Status::Paused, "paused by the user")
        }
        ("resume", Status::Paused | Status::Failed) => {
            if job.attempts >= job.max_attempts {
                return Err("The job has used its attempt budget".into());
            }
            queue.set(&mut job, Status::Queued, "resumed by the user")
        }
        _ => Err(format!("Cannot {action} a job that is {:?}", job.status).into()),
    }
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
        let _lock = queue.0.lock_preferences()?;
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
        let _lock = queue.0.lock_preferences()?;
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
    let _lock = queue.0.lock_preferences()?;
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
    let _lock = queue.0.lock_preferences()?;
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
