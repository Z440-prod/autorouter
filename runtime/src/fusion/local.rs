//! Optional lifecycle of a loopback llama.cpp worker. It downloads nothing and never starts a second
//! server on the same port. The server is detached; a detached watchdog stops it when idle.

use super::{Fail, atomic};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const BACKENDS: [&str; 3] = ["auto", "cpu", "vulkan"];
const SETTINGS: [&str; 6] = [
    "port",
    "threads",
    "context",
    "gpu_layers",
    "idle_seconds",
    "backend",
];

fn invalid(message: impl Into<String>) -> Fail {
    Fail::Invalid(message.into())
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home() -> PathBuf {
    env_path("HOME").unwrap_or_default()
}

fn base() -> PathBuf {
    env_path("AUTOROUTER_MODELS")
        .or_else(|| env_path("ANC_LOCAL"))
        .unwrap_or_else(|| home().join(".local/share/autorouter/local"))
}

fn directory() -> Result<PathBuf, Fail> {
    let state =
        env_path("AUTOROUTER_HOME").unwrap_or_else(|| home().join(".local/state/autorouter"));
    let path = state.join("local-service");
    fs::create_dir_all(&path).map_err(|e| Fail::Runtime(e.to_string()))?;
    Ok(path)
}

fn defaults() -> Map<String, Value> {
    let Value::Object(map) = json!({"port": 8765, "threads": null, "context": 8192,
        "gpu_layers": null, "idle_seconds": 600, "backend": "auto"})
    else {
        unreachable!("an object literal")
    };
    map
}

pub fn settings() -> Result<Map<String, Value>, Fail> {
    let mut result = defaults();
    let saved: Value = fs::read(directory()?.join("settings.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    for (key, value) in saved.as_object().into_iter().flatten() {
        if result.contains_key(key) {
            result.insert(key.clone(), value.clone());
        }
    }
    Ok(result)
}

pub fn configure(request: &Value) -> Result<Value, Fail> {
    let mut current = settings()?;
    for key in SETTINGS {
        if !request[key].is_null() {
            current.insert(key.into(), request[key].clone());
        }
    }
    let within = |key: &str, low: u64, high: u64| {
        current[key]
            .as_u64()
            .is_some_and(|v| (low..=high).contains(&v))
    };
    let optional = |key: &str, low, high| current[key].is_null() || within(key, low, high);
    if !(within("context", 1, 131_072)
        && within("port", 1, 65_535)
        && optional("gpu_layers", 0, 999)
        && current["backend"]
            .as_str()
            .is_some_and(|b| BACKENDS.contains(&b))
        && within("idle_seconds", 10, 86_400)
        && optional("threads", 1, 256))
    {
        return Err(invalid("Setting out of range"));
    }
    let value = Value::Object(current);
    atomic(
        &directory()?.join("settings.json"),
        value.to_string().as_bytes(),
    )?;
    Ok(value)
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|d| d.join(name))
            .find(|p| executable(p))
    })
}

/// Entries of `directory` that start with `prefix`, sorted.
fn entries(directory: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

fn find_server() -> Option<PathBuf> {
    let explicit = env_path("LLAMA_SERVER");
    let mut bundled: Vec<PathBuf> = entries(&base().join("llama"), "")
        .into_iter()
        .map(|d| d.join("llama-server"))
        .collect();
    bundled.reverse();
    explicit
        .into_iter()
        .chain(on_path("llama-server"))
        .chain(bundled)
        .find(|c| executable(c))
}

fn vulkan_server() -> Option<PathBuf> {
    let root =
        env_path("AUTOROUTER_VULKAN_DIR").unwrap_or_else(|| home().join(".local/share/autorouter"));
    let mut found: Vec<PathBuf> = entries(&root, "llama-vulkan-")
        .iter()
        .flat_map(|d| entries(d, "llama-"))
        .map(|d| d.join("llama-server"))
        .collect();
    found.sort();
    found.into_iter().rev().find(|p| executable(p))
}

/// Combined output of a short probe of a llama.cpp program.
fn probe(program: &Path, args: &[&str], seconds: u64) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LD_LIBRARY_PATH", program.parent()?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().ok()?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Some(text)
}

/// (server, backend, gpu layers). `LLAMA_SERVER` and `backend=cpu` keep the CPU build.
fn choose(cfg: &Map<String, Value>) -> (Option<PathBuf>, &'static str, u64) {
    let backend = cfg["backend"].as_str().unwrap_or("auto");
    if backend != "cpu"
        && env_path("LLAMA_SERVER").is_none()
        && let Some(server) = vulkan_server()
        && (backend == "vulkan"
            || probe(&server, &["--list-devices"], 20)
                .is_some_and(|out| out.contains("Vulkan") && out.contains("Available devices")))
    {
        return (
            Some(server),
            "vulkan",
            cfg["gpu_layers"].as_u64().unwrap_or(99),
        );
    }
    (find_server(), "cpu", 0)
}

fn models() -> Vec<PathBuf> {
    entries(&base(), "")
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "gguf"))
        .collect()
}

fn preferred_model() -> Option<PathBuf> {
    let found = models();
    found
        .iter()
        .find(|m| m.to_string_lossy().contains("2B-Q8"))
        .or(found.first())
        .cloned()
}

pub fn can_start() -> bool {
    find_server().is_some() && preferred_model().is_some()
}

pub fn capabilities() -> Result<Value, Fail> {
    let server = choose(&settings()?).0;
    let gpu = on_path("nvidia-smi").and_then(|smi| {
        probe(
            &smi,
            &[
                "--query-gpu=name,memory.total,memory.used",
                "--format=csv,noheader",
            ],
            5,
        )?
        .lines()
        .next()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
    });
    let devices: Vec<String> = server
        .as_ref()
        .and_then(|s| probe(s, &["--list-devices"], 15))
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            l.contains(':') && !l.contains("Available") && !l.to_lowercase().contains("none")
        })
        .map(|l| l.trim().to_owned())
        .collect();
    let note = if !devices.is_empty() {
        None
    } else if gpu.is_some() {
        Some("This llama.cpp build exposes no GPU backend; the GPU is not used.")
    } else {
        Some("No GPU detected.")
    };
    Ok(
        json!({"server": server, "model": preferred_model(), "models": models(),
        "cpu_threads": std::thread::available_parallelism().map_or(1, usize::from),
        "gpu_hardware": gpu, "gpu_backends": devices, "gpu_usable": !devices.is_empty(),
        "note": note}),
    )
}

fn healthy(port: u64) -> bool {
    let Ok(port) = u16::try_from(port) else {
        return false;
    };
    let timeout = Duration::from_millis(1500);
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let request =
        format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    let mut status = [0; 12]; // "HTTP/1.1 200"
    stream.write_all(request.as_bytes()).is_ok()
        && stream.read_exact(&mut status).is_ok()
        && status.ends_with(b" 200")
}

fn record() -> Option<Value> {
    let raw = fs::read(directory().ok()?.join("server.json")).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Only a process that is still a llama-server is ever treated, or signalled, as ours.
fn alive(pid: u64) -> bool {
    fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|raw| {
        let program = raw.split(|&b| b == 0).next().unwrap_or_default();
        program.windows(12).any(|w| w == b"llama-server")
    })
}

fn running() -> Option<(u64, Value)> {
    let record = record()?;
    let pid = record["pid"].as_u64().filter(|&p| p > 1 && alive(p))?;
    Some((pid, record))
}

fn stats(pid: u64) -> Option<(f64, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let ticks = fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let rss = status
        .lines()
        .find_map(|l| l.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?;
    let second = rustix::param::clock_ticks_per_second() as f64;
    Some((ticks as f64 / second, rss * 1024))
}

pub fn status() -> Result<Value, Fail> {
    let cfg = settings()?;
    let port = cfg["port"].as_u64().unwrap_or(8765);
    let up = healthy(port);
    let owned = running();
    let state = if up {
        "ready"
    } else if owned.is_some() {
        "starting"
    } else {
        "offline"
    };
    let field = |key: &str| owned.as_ref().map_or(Value::Null, |(_, r)| r[key].clone());
    let backend = owned.as_ref().map_or(Value::Null, |(_, r)| {
        r.get("backend").cloned().unwrap_or_else(|| "cpu".into())
    });
    let resources = owned.as_ref().and_then(|(pid, _)| stats(*pid));
    Ok(
        json!({"state": state, "managed": owned.is_some(), "pid": owned.as_ref().map(|o| o.0),
        "port": port, "endpoint": up.then(|| format!("http://127.0.0.1:{port}/v1")),
        "model": field("model"), "backend": backend, "gpu_layers": field("gpu_layers"),
        "settings": cfg,
        "resources": resources.map(|(cpu, rss)| json!({"cpu_seconds": cpu, "rss_bytes": rss})),
        "started": field("started")}),
    )
}

fn noted(note: impl Into<Value>) -> Result<Value, Fail> {
    let mut status = status()?;
    status["note"] = note.into();
    Ok(status)
}

pub fn start(force_cpu: bool) -> Result<Value, Fail> {
    let mut cfg = settings()?;
    if force_cpu {
        cfg.insert("backend".into(), "cpu".into());
    }
    let port = cfg["port"].as_u64().unwrap_or(8765);
    if healthy(port) {
        return noted("A server already answers on this port; not starting another");
    }
    if running().is_some() {
        return noted("Managed server is still loading");
    }
    let (server, backend, layers) = choose(&cfg);
    let server = server
        .ok_or_else(|| invalid("llama-server not found (set LLAMA_SERVER or install llama.cpp)"))?;
    let model = preferred_model()
        .ok_or_else(|| invalid("No GGUF model found; nothing is downloaded automatically"))?;
    let cores = std::thread::available_parallelism().map_or(2, usize::from) as u64;
    let threads = cfg["threads"].as_u64().unwrap_or((cores / 2).max(1));
    let log = directory()?.join("server.log");
    let io = |e: std::io::Error| Fail::Runtime(e.to_string());
    let out = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&log)
        .map_err(io)?;
    let alias = model.file_stem().unwrap_or_default().to_owned();
    let mut child = Command::new(&server)
        .arg("-m")
        .arg(&model)
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["-c", &cfg["context"].to_string()])
        .args(["-t", &threads.to_string(), "-ngl", &layers.to_string()])
        .arg("--alias")
        .arg(alias)
        .arg("--jinja")
        .env("LD_LIBRARY_PATH", server.parent().unwrap_or(Path::new(".")))
        .stdin(Stdio::null())
        .stdout(out.try_clone().map_err(io)?)
        .stderr(out)
        .process_group(0)
        .spawn()
        .map_err(io)?;
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let record = json!({"pid": child.id(), "model": model, "started": started, "threads": threads,
        "backend": backend, "gpu_layers": layers});
    atomic(
        &directory()?.join("server.json"),
        record.to_string().as_bytes(),
    )?;
    Command::new(std::env::current_exe().map_err(io)?)
        .args(["local-watch", &child.id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(io)?;
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        if child.try_wait().map_err(io)?.is_some() {
            if backend == "vulkan" && !force_cpu {
                let mut result = start(true)?;
                result["fallback"] = "vulkan failed; running on CPU".into();
                return Ok(result);
            }
            let tail = fs::read_to_string(&log).unwrap_or_default();
            let last = tail.trim().lines().last().unwrap_or_default();
            let detail = if last.is_empty() {
                String::new()
            } else {
                format!(": {}", last.chars().take(400).collect::<String>())
            };
            return Err(invalid(format!("llama-server exited during start{detail}")));
        }
        if healthy(port) {
            return status();
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    noted("Still loading after 90s; check again with /local")
}

fn terminate(pid: u64) {
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
}

pub fn stop() -> Result<Value, Fail> {
    let Some((pid, _)) = running() else {
        return noted("No managed server is running (an externally started server is left alone)");
    };
    terminate(pid);
    for _ in 0..40 {
        if !alive(pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    status()
}

/// The idle watchdog: stops the server after `idle_seconds` without processor activity.
pub fn watch(pid: u64) -> Result<(), Fail> {
    let poll = Duration::from_secs(5);
    let (mut last, mut busy) = (None::<f64>, Instant::now());
    while alive(pid) {
        if let Some((cpu, _)) = stats(pid) {
            if last.is_none_or(|previous| cpu - previous > poll.as_secs_f64() * 0.05) {
                busy = Instant::now();
            }
            last = Some(cpu);
        }
        let idle = settings()?["idle_seconds"].as_u64().unwrap_or(600);
        if busy.elapsed() > Duration::from_secs(idle) {
            terminate(pid);
            return Ok(());
        }
        std::thread::sleep(poll);
    }
    Ok(())
}
