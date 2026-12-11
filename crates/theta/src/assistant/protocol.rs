//! The text-only ACP v1 client. Theta never registers database, filesystem or terminal capabilities.
//! A trusted external agent is still an OS process and is not sandboxed by ACP.

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout};

const MAX_FRAME: usize = 1024 * 1024;
pub(super) const MAX_PROMPT: usize = 32 * 1024;
pub(super) const MAX_REPLY: usize = 64 * 1024;
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(20);
const PROMPT_LIMIT: Duration = Duration::from_secs(300);
const WRITE_LIMIT: Duration = Duration::from_secs(5);

pub(super) struct AgentConfig {
    executable: PathBuf,
    args: Vec<String>,
}

impl AgentConfig {
    pub(super) fn new(executable: &str, args: &str) -> Result<Self> {
        let executable = PathBuf::from(executable.trim());
        ensure!(executable.is_absolute(), "Use the absolute path to a trusted ACP executable.");
        #[cfg(windows)]
        ensure!(
            executable.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
            "Choose a native .exe on Windows; .cmd and .bat shims are not supported."
        );
        ensure!(args.len() <= 8192, "The argument list is too large.");
        let args = serde_json::from_str(if args.trim().is_empty() { "[]" } else { args })
            .context("Arguments must be a JSON array of strings, for example [\"--acp\"]")?;
        Ok(Self { executable, args })
    }
}

pub(super) enum Request {
    Prompt(String),
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Ready,
    Chunk(String),
    Finished(String),
    PromptFailed(String),
    Disconnected(String),
}

fn allowed_env(name: &OsString) -> bool {
    // Keep only standard runtime paths and user locations, not arbitrary environment secrets
    // (e.g. DATABASE_URL, SSH_AUTH_SOCK). An installed agent can still use its own local auth files.
    let name = name.to_string_lossy().to_ascii_uppercase();
    matches!(
        name.as_str(),
        "PATH"
            | "HOME"
            | "USERPROFILE"
            | "SYSTEMROOT"
            | "WINDIR"
            | "TEMP"
            | "TMP"
            | "TMPDIR"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "XDG_CACHE_HOME"
            | "LANG"
            | "LC_ALL"
    )
}

pub(super) async fn run(config: AgentConfig, requests: mpsc::Receiver<Request>, events: mpsc::Sender<Event>) {
    let result = launch(config, requests, &events).await;
    if let Err(e) = result {
        // Render plain text only. Never persist or log prompts, replies, agent stderr or RPC bodies.
        let _ = events.send(Event::Disconnected(e.to_string())).await;
    }
}

async fn launch(
    config: AgentConfig,
    requests: mpsc::Receiver<Request>,
    events: &mpsc::Sender<Event>,
) -> Result<()> {
    let cwd = tempfile::tempdir().context("Could not create an empty ACP session directory.")?;
    let mut process = Command::new(config.executable);
    process
        .args(config.args)
        .current_dir(cwd.path())
        .env_clear()
        .envs(std::env::vars_os().filter(|(key, _)| allowed_env(key)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child =
        process.spawn().context("Could not launch the ACP agent. Check the executable and arguments.")?;
    let stdin = child.stdin.take().context("No ACP stdin")?;
    let stdout = child.stdout.take().context("No ACP stdout")?;
    let path = cwd.path().to_str().context("ACP session directory is not valid UTF-8.")?;
    let result = client(BufReader::new(stdout), stdin, path, requests, events).await;
    let _ = child.kill().await;
    result
}

struct Frames<R> {
    reader: R,
    pending: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> Frames<R> {
    async fn next(&mut self) -> Result<Value> {
        loop {
            let available = self.reader.fill_buf().await.context("Could not read from the ACP agent.")?;
            ensure!(!available.is_empty(), "The ACP agent closed its connection.");
            let newline = available.iter().position(|c| *c == b'\n');
            let used = newline.map_or(available.len(), |end| end + 1);
            ensure!(self.pending.len() + used <= MAX_FRAME, "The ACP agent sent an oversized frame.");
            // Pending bytes survive a select! interruption, e.g. if Cancel arrives mid-frame.
            self.pending.extend_from_slice(&available[..used]);
            self.reader.consume(used);
            if newline.is_some() {
                let decoded = serde_json::from_slice::<Value>(&self.pending);
                self.pending.clear();
                let frame = decoded.context("The ACP agent sent invalid JSON.")?;
                ensure!(frame["jsonrpc"] == "2.0", "The ACP agent sent a non-JSON-RPC frame.");
                return Ok(frame);
            }
        }
    }
}

async fn send(out: &mut (impl AsyncWrite + Unpin), value: Value) -> Result<()> {
    let mut encoded = serde_json::to_vec(&value)?;
    encoded.push(b'\n');
    timeout(WRITE_LIMIT, async {
        out.write_all(&encoded).await?;
        out.flush().await
    })
    .await
    .context("Timed out writing to the ACP agent.")?
    .context("Could not write to the ACP agent.")
}

fn rpc_request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn refuse(frame: &Value) -> Option<Value> {
    let method = frame.get("method")?.as_str()?;
    let id = frame.get("id")?.clone();
    if method == "session/request_permission" {
        return Some(json!({
            "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "cancelled" } }
        }));
    }
    Some(json!({
        "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not supported by Theta" }
    }))
}

async fn handshake(
    frames: &mut Frames<impl AsyncBufRead + Unpin>,
    out: &mut (impl AsyncWrite + Unpin),
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
    send(out, rpc_request(id, method, params)).await?;
    timeout(HANDSHAKE_LIMIT, async {
        loop {
            let frame = frames.next().await?;
            if let Some(rejection) = refuse(&frame) {
                send(out, rejection).await?;
            } else if frame["id"].as_u64() == Some(id) && frame.get("method").is_none() {
                if frame.get("error").is_some() {
                    // Messages/redacted details from providers can contain paths or credentials.
                    bail!("{method} failed. Sign in using the agent's own tooling if needed.");
                }
                return frame.get("result").cloned().context("Missing ACP handshake result.");
            }
        }
    })
    .await
    .context("The ACP agent did not finish its handshake.")?
}

async fn client(
    reader: impl AsyncBufRead + Unpin,
    mut out: impl AsyncWrite + Unpin,
    cwd: &str,
    mut requests: mpsc::Receiver<Request>,
    events: &mpsc::Sender<Event>,
) -> Result<()> {
    let mut frames = Frames { reader, pending: Vec::new() };
    let initialized = handshake(
        &mut frames,
        &mut out,
        1,
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": { "name": "theta", "version": env!("CARGO_PKG_VERSION") }
        }),
    )
    .await?;
    ensure!(initialized["protocolVersion"] == 1, "The agent does not support ACP v1.");
    let session =
        handshake(&mut frames, &mut out, 2, "session/new", json!({ "cwd": cwd, "mcpServers": [] })).await?;
    let session = session["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .context("The agent returned an invalid ACP session ID.")?;
    if events.send(Event::Ready).await.is_err() {
        return Ok(());
    }

    let mut id = 2_u64;
    let mut turn: Option<Instant> = None;
    let mut reply_len = 0;
    let mut cancelled = false;
    loop {
        tokio::select! {
            biased;
            cmd = requests.recv() => match cmd {
                None => return Ok(()),
                Some(Request::Prompt(text)) if turn.is_none() => {
                    ensure!(!text.trim().is_empty() && text.len() <= MAX_PROMPT, "Invalid ACP prompt size.");
                    id += 1;
                    send(&mut out, rpc_request(id, "session/prompt", json!({
                        "sessionId": session,
                        "prompt": [{ "type": "text", "text": text }]
                    }))).await?;
                    turn = Some(Instant::now() + PROMPT_LIMIT);
                    reply_len = 0;
                    cancelled = false;
                }
                Some(Request::Cancel) if turn.is_some() && !cancelled => {
                    send(&mut out, json!({
                        "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": session }
                    })).await?;
                    turn = Some(Instant::now() + WRITE_LIMIT);
                    cancelled = true;
                }
                Some(_) => {}
            },
            _ = sleep_until(turn.unwrap_or_else(Instant::now)), if turn.is_some() => {
                if cancelled { bail!("The agent did not confirm cancellation; disconnected."); }
                bail!("The ACP turn timed out; disconnected.");
            },
            frame = frames.next() => {
                let frame = frame?;
                if let Some(rejection) = refuse(&frame) {
                    send(&mut out, rejection).await?;
                } else if turn.is_some() && frame["id"].as_u64() == Some(id) && frame.get("method").is_none() {
                    turn = None;
                    let event = if let Some(reason) = frame["result"]["stopReason"].as_str() {
                        Event::Finished(match reason {
                            "end_turn" => "Ready",
                            "cancelled" => "Cancelled",
                            "max_tokens" => "The agent reached its token limit",
                            "max_turn_requests" => "The agent reached its turn limit",
                            "refusal" => "The agent declined the request",
                            _ => "The agent stopped",
                        }.into())
                    } else {
                        Event::PromptFailed("The ACP agent could not complete this prompt.".into())
                    };
                    if events.send(event).await.is_err() { return Ok(()); }
                } else if turn.is_some()
                    && frame["method"] == "session/update"
                    && frame["params"]["sessionId"] == session
                {
                    let update = &frame["params"]["update"];
                    if update["sessionUpdate"] == "agent_message_chunk" && update["content"]["type"] == "text"
                        && let Some(text) = update["content"]["text"].as_str()
                        && !text.is_empty()
                    {
                        reply_len += text.len();
                        ensure!(reply_len <= MAX_REPLY, "The ACP reply reached Theta's display limit; disconnected.");
                        if events.send(Event::Chunk(text.into())).await.is_err() { return Ok(()); }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_and_client_capabilities_do_not_grant_os_or_database_tools() {
        assert!(AgentConfig::new("a relative agent", "[]").is_err());
        assert!(!allowed_env(&"DATABASE_URL".into()));
        assert!(!allowed_env(&"SSH_AUTH_SOCK".into()));
        assert!(!allowed_env(&"OPENAI_API_KEY".into()));
        assert!(allowed_env(&"Path".into()));
        assert_eq!(
            refuse(&rpc_request(99, "session/request_permission", json!({}))).unwrap()["result"],
            json!({"outcome":{"outcome":"cancelled"}})
        );
        for method in ["fs/read_text_file", "fs/write_text_file", "terminal/create", "db/query"] {
            assert_eq!(refuse(&rpc_request(100, method, json!({}))).unwrap()["error"]["code"], -32601);
        }
    }

    #[tokio::test]
    async fn text_agent_handshake_streams_only_current_session_and_can_cancel() {
        let (local, fake) = tokio::io::duplex(8192);
        let (input, output) = tokio::io::split(local);
        let (fake_input, mut fake_output) = tokio::io::split(fake);
        let mut agent = Frames { reader: BufReader::new(fake_input), pending: Vec::new() };
        let (tx, rx) = mpsc::channel(4);
        let (out, mut events) = mpsc::channel(10);
        let client =
            tokio::spawn(async move { client(BufReader::new(input), output, "/empty", rx, &out).await });
        let scenario = async {
            let init = agent.next().await.unwrap();
            assert_eq!(init["method"], "initialize");
            assert_eq!(init["params"]["clientCapabilities"], json!({}));
            send(&mut fake_output, json!({"jsonrpc":"2.0","id":init["id"],"result":{"protocolVersion":1}}))
                .await
                .unwrap();
            let new = agent.next().await.unwrap();
            assert_eq!(new["method"], "session/new");
            assert_eq!(new["params"], json!({"cwd":"/empty","mcpServers":[]}));
            send(&mut fake_output, json!({"jsonrpc":"2.0","id":new["id"],"result":{"sessionId":"session"}}))
                .await
                .unwrap();
            assert_eq!(events.recv().await, Some(Event::Ready));

            tx.send(Request::Prompt("Explain SELECT 1".into())).await.unwrap();
            let prompt = agent.next().await.unwrap();
            assert_eq!(prompt["method"], "session/prompt");
            assert_eq!(
                prompt["params"],
                json!({"sessionId":"session","prompt":[{"type":"text","text":"Explain SELECT 1"}]})
            );
            let update = |session: &str, kind: &str, text: &str| {
                json!({
                    "jsonrpc":"2.0", "method":"session/update",
                    "params": { "sessionId":session,
                        "update":{"sessionUpdate":kind,"content":{"type":"text","text":text}}}
                })
            };
            send(&mut fake_output, update("wrong", "agent_message_chunk", "do not show")).await.unwrap();
            send(&mut fake_output, update("session", "agent_thought_chunk", "do not show")).await.unwrap();
            send(&mut fake_output, update("session", "agent_message_chunk", "It returns")).await.unwrap();
            send(&mut fake_output, update("session", "agent_message_chunk", " one.")).await.unwrap();
            assert_eq!(events.recv().await, Some(Event::Chunk("It returns".into())));
            assert_eq!(events.recv().await, Some(Event::Chunk(" one.".into())));

            send(&mut fake_output, rpc_request(77, "session/request_permission", json!({}))).await.unwrap();
            assert_eq!(agent.next().await.unwrap()["result"], json!({"outcome":{"outcome":"cancelled"}}));
            tx.send(Request::Cancel).await.unwrap();
            let cancel = agent.next().await.unwrap();
            assert_eq!(cancel["method"], "session/cancel");
            assert!(cancel.get("id").is_none());
            send(
                &mut fake_output,
                json!({
                    "jsonrpc":"2.0","id":prompt["id"],"result":{"stopReason":"cancelled"}
                }),
            )
            .await
            .unwrap();
            assert_eq!(events.recv().await, Some(Event::Finished("Cancelled".into())));
            drop(tx);
            client.await.unwrap().unwrap();
        };
        timeout(Duration::from_secs(3), scenario).await.expect("fake ACP agent did not complete");
    }

    #[tokio::test]
    async fn oversized_or_non_rpc_input_is_rejected() {
        for (data, expected) in
            [(vec![b'x'; MAX_FRAME + 1], "oversized frame"), (b"{}\n".to_vec(), "non-JSON-RPC frame")]
        {
            let mut frames = Frames { reader: BufReader::new(data.as_slice()), pending: Vec::new() };
            assert!(frames.next().await.unwrap_err().to_string().contains(expected));
        }
    }
}
