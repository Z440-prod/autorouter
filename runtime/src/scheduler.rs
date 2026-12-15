//! The scheduling core: persistent jobs and the operator's controls. Running a job belongs to the
//! caller; `autorouter job work` is one such caller.

use crate::rpc::Result;
use autorouter_core::State;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROMPT_LIMIT: usize = 32 * 1024;
const QUEUE_LIMIT: usize = 256;

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    Paused,
    ProviderExhausted,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub prompt: String,
    pub directory: PathBuf,
    pub auto_resume: bool,
    pub max_attempts: u8,
    pub timeout_seconds: u64,
    pub status: Status,
    pub created: u64,
    pub updated: u64,
    pub attempts: u8,
    pub thread: Option<String>,
    pub resume_after: Option<u64>,
    pub note: String,
    pub usage: Value,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A persistent job queue: one JSON record per job under a private state directory.
pub struct Queue(State);

impl Queue {
    pub fn open(state: &State) -> Result<Self> {
        Ok(Self(State::open(state.path().join("jobs"))?))
    }

    pub fn all(&self) -> Result<Vec<Job>> {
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

    pub fn get(&self, id: &str) -> Result<Job> {
        if !valid_id(id) {
            return Err("Invalid job identifier".into());
        }
        self.0
            .load(&format!("{id}.json"))?
            .ok_or("No such job".into())
    }

    pub fn put(&self, job: &mut Job) -> Result<()> {
        job.updated = now();
        self.0.save(&format!("{}.json", job.id), job)
    }

    pub fn set(&self, job: &mut Job, status: Status, note: impl Into<String>) -> Result<()> {
        job.status = status;
        job.note = note.into();
        self.put(job)
    }

    pub fn cancel_marker(&self, id: &str) -> PathBuf {
        self.0.path().join(format!("{id}.cancel"))
    }

    /// Held by the one worker pass that may run a job.
    pub fn worker_lock(&self) -> Result<Option<File>> {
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

    pub fn directory(&self) -> &Path {
        self.0.path()
    }

    /// Serializes operator changes and cleanup with each other.
    pub fn lock(&self) -> Result<File> {
        self.0.lock_preferences()
    }

    /// Adds a queued job. The caller decides which directories are acceptable.
    pub fn add(
        &self,
        prompt: String,
        directory: PathBuf,
        auto_resume: bool,
        max_attempts: u8,
        timeout_seconds: u64,
    ) -> Result<Job> {
        if prompt.trim().is_empty() || prompt.len() > PROMPT_LIMIT {
            return Err("A task of at most 32 KiB is required after --".into());
        }
        if !(1..=10).contains(&max_attempts) || !(10..=14_400).contains(&timeout_seconds) {
            return Err("Attempts must be 1-10 and the timeout 10-14400 seconds".into());
        }
        if self.all()?.len() >= QUEUE_LIMIT {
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
        self.put(&mut job)?;
        Ok(job)
    }

    /// An operator's `cancel`, `pause` or `resume`.
    pub fn change(&self, action: &str, id: &str) -> Result<()> {
        let _lock = self.lock()?;
        let mut job = self.get(id)?;
        match (action, job.status) {
            // The worker owns a running job; it sees the marker and stops the process tree.
            ("cancel", Status::Running) => Ok(File::create(self.cancel_marker(id)).map(drop)?),
            ("cancel", Status::Queued | Status::Paused | Status::ProviderExhausted) => {
                self.set(&mut job, Status::Cancelled, "cancelled by the user")
            }
            ("pause", Status::Queued | Status::ProviderExhausted) => {
                self.set(&mut job, Status::Paused, "paused by the user")
            }
            ("resume", Status::Paused | Status::Failed) => {
                if job.attempts >= job.max_attempts {
                    return Err("The job has used its attempt budget".into());
                }
                self.set(&mut job, Status::Queued, "resumed by the user")
            }
            _ => Err(format!("Cannot {action} a job that is {:?}", job.status).into()),
        }
    }
}
