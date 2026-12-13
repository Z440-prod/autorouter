use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{WebSocketStream, client_async_with_config};
use tokio_util::codec::{FramedRead, LinesCodec};

pub(crate) const FRAME: usize = 2 * 1024 * 1024;
/// The relay carries whole saved sessions, which outgrow the metadata frame limit.
pub(crate) const RELAY_FRAME: usize = 64 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(12);

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct Rpc {
    transport: Transport,
    next: u64,
    limit: usize,
}

enum Transport {
    Child {
        child: Box<Child>,
        input: ChildStdin,
        output: FramedRead<ChildStdout, LinesCodec>,
    },
    Socket(Box<WebSocketStream<UnixStream>>),
}

impl Rpc {
    pub async fn spawn(command: Command) -> Result<Self> {
        Self::spawn_raw(command, FRAME).await?.initialize().await
    }

    async fn spawn_raw(mut command: Command, limit: usize) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().ok_or("App Server stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("App Server stdout unavailable")?;
        let output = FramedRead::new(stdout, LinesCodec::new_with_max_length(limit));
        Ok(Self {
            next: 1,
            limit,
            transport: Transport::Child {
                child: Box::new(child),
                input,
                output,
            },
        })
    }

    pub async fn connect(path: &Path) -> Result<Self> {
        Self::connect_raw(path, FRAME).await?.initialize().await
    }

    pub(crate) async fn connect_raw(path: &Path, limit: usize) -> Result<Self> {
        let uid = rustix::process::geteuid().as_raw();
        // Codex exposes an alias to its private socket on Linux.
        let parent = path.parent().ok_or("Missing App Server socket directory")?;
        let directory = std::fs::symlink_metadata(parent)?;
        let socket = std::fs::metadata(path)?;
        if !directory.is_dir()
            || directory.uid() != uid
            || directory.mode() & 0o077 != 0
            || !socket.file_type().is_socket()
            || socket.uid() != uid
            || socket.mode() & 0o077 != 0
        {
            return Err("App Server socket or directory is not private".into());
        }
        let stream = timeout(DEADLINE, UnixStream::connect(path)).await??;
        if stream.peer_cred()?.uid() != uid {
            return Err("App Server belongs to a different user".into());
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(limit))
            .max_frame_size(Some(limit));
        let (socket, _) = timeout(
            DEADLINE,
            client_async_with_config("ws://localhost/rpc", stream, Some(config)),
        )
        .await??;
        Ok(Self {
            next: 1,
            limit,
            transport: Transport::Socket(Box::new(socket)),
        })
    }

    pub async fn close(self) {
        if let Transport::Child {
            mut child, input, ..
        } = self.transport
        {
            drop(input);
            if timeout(Duration::from_millis(300), child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
            }
        }
    }

    async fn initialize(mut self) -> Result<Self> {
        self.call(
            "initialize",
            json!({"clientInfo": {"name": "autorouter", "version": env!("CARGO_PKG_VERSION")},
                   "capabilities": {"experimentalApi": true}}),
        )
        .await?;
        timeout(DEADLINE, self.send(json!({"method": "initialized"}))).await??;
        Ok(self)
    }

    pub(crate) async fn send(&mut self, value: Value) -> Result<()> {
        let mut payload = serde_json::to_string(&value)?;
        if payload.len() > self.limit {
            return Err("App Server request exceeds the frame limit".into());
        }
        match &mut self.transport {
            Transport::Child { input, .. } => {
                payload.push('\n');
                input.write_all(payload.as_bytes()).await?;
                input.flush().await?;
            }
            Transport::Socket(socket) => socket.send(Message::Text(payload.into())).await?,
        }
        Ok(())
    }

    pub async fn receive(&mut self) -> Result<Value> {
        let message = match &mut self.transport {
            Transport::Child { output, .. } => {
                let line = output.next().await.ok_or_else(disconnected)??;
                serde_json::from_str(&line)
            }
            Transport::Socket(socket) => loop {
                match socket.next().await.ok_or_else(disconnected)?? {
                    Message::Text(payload) => break serde_json::from_str(&payload),
                    Message::Close(_) => return Err(disconnected().into()),
                    Message::Ping(_) => socket.flush().await?,
                    Message::Pong(_) => {}
                    _ => return Err("Unexpected binary App Server frame".into()),
                }
            },
        };
        message.map_err(|_| "Malformed App Server frame".into())
    }

    pub async fn reject_client_request(&mut self, value: &Value) -> Result<()> {
        if let Some(id) = value.get("id").filter(|_| value["method"].is_string()) {
            self.send(json!({"id": id, "error": {"code": -32601,
                "message": "Interactive client required"}}))
                .await?;
        }
        Ok(())
    }

    pub async fn call(&mut self, method: &'static str, params: Value) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        timeout(DEADLINE, async {
            self.send(json!({"id": id, "method": method, "params": params}))
                .await?;
            loop {
                let value = self.receive().await?;
                self.reject_client_request(&value).await?;
                if value.get("method").is_none() && value["id"].as_u64() == Some(id) {
                    if let Some(error) = value.get("error") {
                        let code = error["code"].as_i64().unwrap_or_default();
                        return Err(format!("App Server rejected {method} ({code})").into());
                    }
                    return value
                        .get("result")
                        .cloned()
                        .ok_or_else(|| format!("App Server omitted the {method} result").into());
                }
            }
        })
        .await
        .map_err(|_| format!("App Server timed out on {method}"))?
    }
}

fn disconnected() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "App Server disconnected")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::Catalog;
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;
    use tokio_tungstenite::accept_async;

    async fn fixture(stream: UnixStream, account: &'static str, repeats: bool) {
        let mut ws = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(data))) = ws.next().await {
            let v: Value = serde_json::from_str(&data).unwrap();
            let result = match v["method"].as_str().unwrap() {
                "initialize" => json!({}),
                "initialized" => continue,
                "account/read" => json!({"account":{"type":account,"email":"fixture@invalid"}}),
                "model/list" => {
                    let later = v["params"]["cursor"].is_string();
                    let model = if later {
                        "gpt-6.3-astra"
                    } else {
                        "gpt-6.2-sol"
                    };
                    json!({"data":[{"model":model, "displayName":model}],
                        "nextCursor":if later && !repeats {Value::Null} else { json!("next") }})
                }
                "fixture/disconnect" => return,
                "fixture/oversize" => {
                    ws.send(Message::Text("x".repeat(FRAME + 1).into()))
                        .await
                        .unwrap();
                    return;
                }
                "fixture/approval" => {
                    ws.send(Message::Text(
                        json!({"id":"req",
                       "method":"item/commandExecution/requestApproval","params":{}})
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
                    let response = ws.next().await.unwrap().unwrap();
                    let Message::Text(response) = response else {
                        panic!("Expected text response")
                    };
                    let rejection: Value = serde_json::from_str(&response).unwrap();
                    assert_eq!(rejection["id"], "req");
                    assert_eq!(rejection["error"]["code"], -32601);
                    json!({"rejected":true})
                }
                method => panic!("Unexpected {method}"),
            };
            let response = json!({"id":v["id"],"result":result});
            if ws
                .send(Message::Text(response.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
    }

    async fn endpoint(
        account: &'static str,
        repeats: bool,
    ) -> (tempfile::TempDir, std::path::PathBuf) {
        let parent = tempfile::TempDir::with_prefix("velocity-rpc-").unwrap();
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = parent.path().join("app.sock");
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(fixture(stream, account, repeats));
            }
        });
        (parent, path)
    }

    #[tokio::test]
    async fn paginated_discovery_and_concurrent_reconnection() {
        let (_dir, path) = endpoint("chatgpt", false).await;
        let (first, second) = tokio::join!(Rpc::connect(&path), Rpc::connect(&path));
        let mut first = first.unwrap();
        let mut second = second.unwrap();
        let config = json!({});
        let (a, b) = tokio::join!(
            Catalog::discover(&mut first, &config),
            Catalog::discover(&mut second, &config)
        );
        assert_eq!(a.unwrap().models[1].model, "gpt-6.3-astra");
        assert_eq!(b.unwrap().models.len(), 2);
        assert!(first.call("fixture/disconnect", json!({})).await.is_err());
        let mut next = Rpc::connect(&path).await.unwrap();
        assert!(next.call("fixture/approval", json!({})).await.unwrap()["rejected"] == true);
    }

    #[tokio::test]
    async fn unsafe_transport_and_wrong_auth_fail_closed() {
        let (_dir, path) = endpoint("apiKey", false).await;
        let mut rpc = Rpc::connect(&path).await.unwrap();
        assert!(Catalog::discover(&mut rpc, &json!({})).await.is_err());
        assert!(rpc.call("fixture/oversize", json!({})).await.is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(Rpc::connect(&path).await.is_err());
    }

    #[tokio::test]
    async fn repeated_catalog_cursor_is_rejected() {
        let (_dir, path) = endpoint("chatgpt", true).await;
        let mut rpc = Rpc::connect(&path).await.unwrap();
        assert!(Catalog::discover(&mut rpc, &json!({})).await.is_err());
    }
}
