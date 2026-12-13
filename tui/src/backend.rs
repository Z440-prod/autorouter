//! Child-process client for the Fusion backend (newline-delimited JSON over stdio, no sockets).
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread;
use tokio::sync::mpsc::{channel, Receiver};

pub enum Msg {
    Reply {
        id: u64,
        ok: bool,
        data: Value,
        error: Option<String>,
    },
    Event(Value),
    Closed(String),
}

pub struct Backend {
    child: Child,
    stdin: ChildStdin,
    next: u64,
    pub rx: Receiver<Msg>,
}

impl Backend {
    pub fn spawn() -> Result<Self, String> {
        let argv: Vec<String> = match std::env::var("AUTOROUTER_BACKEND") {
            Ok(v) if !v.trim().is_empty() => v.split_whitespace().map(String::from).collect(),
            _ => vec![
                "python3".into(),
                "-m".into(),
                "autorouter.fusion_service".into(),
            ],
        };
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start backend `{}`: {e}", argv.join(" ")))?;
        let stdin = child.stdin.take().ok_or("backend stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("backend stdout unavailable")?;
        let (tx, rx) = channel(128);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            const MAX_FRAME: u64 = 8 * 1024 * 1024;
            loop {
                line.clear();
                match reader
                    .by_ref()
                    .take(MAX_FRAME + 1)
                    .read_until(b'\n', &mut line)
                {
                    Ok(n) if n != 0 && n as u64 <= MAX_FRAME => (),
                    _ => break,
                }
                let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                let msg = if v.get("event").is_some() {
                    Msg::Event(v)
                } else {
                    Msg::Reply {
                        id: v["id"].as_u64().unwrap_or(0),
                        ok: v["ok"].as_bool().unwrap_or(false),
                        data: v["data"].clone(),
                        error: v["error"].as_str().map(String::from),
                    }
                };
                if tx.blocking_send(msg).is_err() {
                    return;
                }
            }
            let _ = tx.blocking_send(Msg::Closed("backend exited".into()));
        });
        Ok(Backend {
            child,
            stdin,
            next: 1,
            rx,
        })
    }

    pub fn request(&mut self, op: &str, fields: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        let mut obj = match fields {
            Value::Object(m) => m,
            _ => Default::default(),
        };
        obj.insert("id".into(), json!(id));
        obj.insert("op".into(), json!(op));
        let line = Value::Object(obj).to_string() + "\n";
        let _ = self
            .stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush());
        id
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
