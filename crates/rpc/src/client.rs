//! Sequential JSON-RPC client over a Unix socket.

use crate::{read_line_limited, write_json_line, FrameError, MAX_MESSAGE_BYTES};
use media_hub_protocol::{
    RpcError, RpcFailure, RpcId, RpcNotification, RpcRequest, RpcResponse, RpcSuccess,
    JSONRPC_VERSION,
};
use serde_json::Value;
use std::path::Path;
use tokio::io::BufReader;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("server returned error: {0}")]
    Rpc(#[from] RpcError),
}

/// One message read from the server.
#[derive(Debug, Clone)]
pub enum Incoming {
    Response(RpcResponse),
    Notification(RpcNotification),
}

/// A client connection. Requests are synchronous on this connection: `call`
/// sends a request and waits for the response with the matching id, skipping
/// notifications (use `send_request` + `read_message` for subscriptions).
pub struct RpcClient {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    next_id: i64,
}

impl RpcClient {
    pub async fn connect(socket_path: &Path) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(socket_path).await?;
        Ok(Self::from_stream(stream))
    }

    pub fn from_stream(stream: UnixStream) -> Self {
        let (read_half, write_half) = stream.into_split();
        Self {
            reader: BufReader::new(read_half),
            writer: write_half,
            next_id: 1,
        }
    }

    /// Send a request and return its id.
    pub async fn send_request(
        &mut self,
        method: &str,
        params: Option<Value>,
    ) -> Result<RpcId, ClientError> {
        let id = RpcId::Number(self.next_id);
        self.next_id += 1;
        let request = RpcRequest::new(id.clone(), method, params);
        write_json_line(&mut self.writer, &request).await?;
        Ok(id)
    }

    /// Read the next non-blank message from the server.
    pub async fn read_message(&mut self) -> Result<Option<Incoming>, ClientError> {
        loop {
            let Some(line) = read_line_limited(&mut self.reader, MAX_MESSAGE_BYTES).await? else {
                return Ok(None);
            };
            if line.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }
            let value: Value = serde_json::from_slice(&line)
                .map_err(|err| ClientError::Protocol(format!("invalid JSON from server: {err}")))?;
            if value.get("method").is_some() {
                let notification: RpcNotification = serde_json::from_value(value)
                    .map_err(|err| ClientError::Protocol(err.to_string()))?;
                return Ok(Some(Incoming::Notification(notification)));
            }
            let response: RpcResponse = serde_json::from_value(value)
                .map_err(|err| ClientError::Protocol(err.to_string()))?;
            return Ok(Some(Incoming::Response(response)));
        }
    }

    /// Read the next notification, skipping responses.
    pub async fn next_notification(&mut self) -> Result<Option<RpcNotification>, ClientError> {
        loop {
            match self.read_message().await? {
                None => return Ok(None),
                Some(Incoming::Notification(note)) => return Ok(Some(note)),
                Some(Incoming::Response(_)) => continue,
            }
        }
    }

    /// Send a request and wait for its response.
    pub async fn call(
        &mut self,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, ClientError> {
        let id = self.send_request(method, params).await?;
        loop {
            match self.read_message().await? {
                None => {
                    return Err(ClientError::Protocol(format!(
                        "connection closed before response to '{method}'"
                    )))
                }
                Some(Incoming::Notification(_)) => continue,
                Some(Incoming::Response(RpcResponse::Success(success))) if success.id == id => {
                    return Ok(success.result);
                }
                Some(Incoming::Response(RpcResponse::Failure(failure))) if failure.id == id => {
                    return Err(failure.error.into());
                }
                Some(Incoming::Response(_)) => continue,
            }
        }
    }
}

/// Build a success response (helper for servers/tests).
pub fn success_response(id: RpcId, result: Value) -> RpcResponse {
    RpcResponse::Success(RpcSuccess {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id,
        result,
    })
}

/// Build a failure response (helper for servers/tests).
pub fn failure_response(id: RpcId, error: RpcError) -> RpcResponse {
    RpcResponse::Failure(RpcFailure {
        jsonrpc: JSONRPC_VERSION.to_owned(),
        id,
        error,
    })
}
