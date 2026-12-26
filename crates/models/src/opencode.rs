//! OpenCode session adapter used by the voice POC spike.
//!
//! Runs `opencode run --format json` in a per-topic workspace directory whose
//! `AGENTS.md` is the companion persona. The OpenRouter key stays inside
//! OpenCode's own credential store; this module only uses the CLI.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const DEFAULT_OPENCODE_BINARY: &str = "opencode";

#[derive(Debug, Clone)]
pub struct OpenCodeConfig {
    pub binary: String,
    pub model: Option<String>,
    pub agent: Option<String>,
    pub workspace: PathBuf,
    pub session: Option<String>,
    pub timeout: Duration,
}

impl OpenCodeConfig {
    pub fn new(workspace: PathBuf) -> Self {
        Self {
            binary: DEFAULT_OPENCODE_BINARY.to_owned(),
            model: None,
            agent: None,
            workspace,
            session: None,
            timeout: Duration::from_secs(90),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenCodeReply {
    pub text: String,
    pub session_id: Option<String>,
    pub cost_usd: Option<f64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub elapsed_ms: f64,
    pub events: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum OpenCodeError {
    #[error("failed to start opencode: {0}")]
    Spawn(String),
    #[error("opencode timed out after {0:?}")]
    Timeout(Duration),
    #[error("opencode failed: {0}")]
    Failed(String),
    #[error("opencode returned no text: {0}")]
    Empty(String),
}

#[derive(Debug)]
pub struct OpenCodeChat {
    config: OpenCodeConfig,
    session_id: Mutex<Option<String>>,
}

impl OpenCodeChat {
    pub fn new(config: OpenCodeConfig) -> Self {
        let session = config.session.clone();
        Self {
            config,
            session_id: Mutex::new(session),
        }
    }

    pub fn config(&self) -> &OpenCodeConfig {
        &self.config
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_session(&self, session: Option<String>) {
        *self
            .session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = session;
    }

    /// Send one prompt to the OpenCode session and return the reply text.
    pub fn chat(&self, prompt: &str) -> Result<OpenCodeReply, OpenCodeError> {
        let current_session = self.session_id();
        let mut command = Command::new(&self.config.binary);
        command.arg("run").arg("--format").arg("json");
        if let Some(model) = &self.config.model {
            command.arg("--model").arg(model);
        }
        if let Some(agent) = &self.config.agent {
            command.arg("--agent").arg(agent);
        }
        if let Some(session) = &current_session {
            command.arg("--session").arg(session);
        } else {
            command.arg("--title").arg("media-hub companion");
        }
        command.arg(prompt);
        command.current_dir(&self.config.workspace);
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        let started = Instant::now();
        let mut child = command
            .spawn()
            .map_err(|err| OpenCodeError::Spawn(format!("{}: {err}", self.config.binary)))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_reader = std::thread::spawn(move || {
            let mut out = String::new();
            if let Some(stdout) = stdout {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => out.push_str(&line),
                    }
                }
            }
            out
        });
        let stderr_reader = std::thread::spawn(move || {
            let mut err = String::new();
            if let Some(stderr) = stderr {
                let mut reader = stderr;
                let _ = reader.read_to_string(&mut err);
            }
            err
        });
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if started.elapsed() > self.config.timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(OpenCodeError::Failed(err.to_string()));
                }
            }
        };
        let stdout = stdout_reader.join().unwrap_or_default();
        let stderr = stderr_reader.join().unwrap_or_default();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let Some(status) = status else {
            return Err(OpenCodeError::Timeout(self.config.timeout));
        };

        let mut reply = OpenCodeReply {
            elapsed_ms,
            ..Default::default()
        };
        let mut errors = Vec::new();
        for line in stdout.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            reply.events += 1;
            if let Some(session) = event.get("sessionID").and_then(Value::as_str) {
                if !session.is_empty() {
                    reply.session_id = Some(session.to_owned());
                }
            }
            match event.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(text) = event
                        .get("part")
                        .and_then(|part| part.get("text"))
                        .and_then(Value::as_str)
                    {
                        reply.text.push_str(text);
                    }
                }
                "step_finish" => {
                    let part = event.get("part");
                    if let Some(cost) = part.and_then(|p| p.get("cost")).and_then(Value::as_f64) {
                        *reply.cost_usd.get_or_insert(0.0) += cost;
                    }
                    if let Some(tokens) = part.and_then(|p| p.get("tokens")) {
                        if let Some(input) = tokens.get("input").and_then(Value::as_u64) {
                            *reply.input_tokens.get_or_insert(0) += input;
                        }
                        if let Some(output) = tokens.get("output").and_then(Value::as_u64) {
                            *reply.output_tokens.get_or_insert(0) += output;
                        }
                    }
                }
                "error" => {
                    let message = event
                        .get("error")
                        .and_then(|error| error.get("message").or(Some(error)))
                        .map(|value| {
                            value
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| value.to_string())
                        })
                        .unwrap_or_else(|| "unknown error".to_owned());
                    errors.push(message);
                }
                _ => {}
            }
        }
        if let Some(session) = reply.session_id.clone() {
            let mut guard = self
                .session_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = Some(session);
        }
        let text = reply.text.trim().to_owned();
        reply.text = text;
        if !reply.text.is_empty() {
            return Ok(reply);
        }
        if !errors.is_empty() || !status.success() {
            let mut detail = errors.join("; ");
            if detail.is_empty() {
                detail = stderr.trim().chars().take(400).collect();
            }
            if detail.is_empty() {
                detail = format!("exit status {status}");
            }
            return Err(OpenCodeError::Failed(detail));
        }
        Err(OpenCodeError::Empty(
            stderr.trim().chars().take(300).collect(),
        ))
    }
}
