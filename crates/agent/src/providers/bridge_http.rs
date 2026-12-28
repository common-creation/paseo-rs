//! The HTTP side of the bridges that let a provider's own plugin run tools for one agent.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// The status and the body of an answer.
pub(super) type Answer = (u16, Value);

pub(super) fn refusal(status: u16, error: impl Into<String>) -> Answer {
    (status, json!({"error": error.into()}))
}

/// Sends an answer and ends the connection.
pub(super) async fn respond(mut stream: BufReader<TcpStream>, status: u16, body: &Value) {
    let body = body.to_string();
    let head = format!(
        "HTTP/1.1 {status} Paseo\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all((head + &body).as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Resolves with `reason` once the client hangs up.
pub(super) async fn hung_up(stream: &mut BufReader<TcpStream>, reason: &str) -> String {
    let mut rest = [0; 256];
    while !matches!(stream.read(&mut rest).await, Ok(0) | Err(_)) {}
    reason.to_owned()
}

pub(super) struct Request {
    pub method: String,
    pub path: String,
    /// The bearer token.
    pub token: Option<String>,
    pub body: Value,
}

/// Reads a request whose JSON body has at most `limit` bytes.
pub(super) async fn read_request(
    stream: &mut BufReader<TcpStream>,
    limit: usize,
) -> Result<Request, Answer> {
    let malformed = || refusal(400, "Malformed request");
    let mut line = String::new();
    let head = stream.take(2 * limit as u64);
    let mut head = BufReader::new(head);
    head.read_line(&mut line).await.map_err(|_| malformed())?;
    let mut words = line.split_whitespace();
    let (Some(method), Some(path)) = (words.next(), words.next()) else {
        return Err(malformed());
    };
    let (method, path) = (method.to_owned(), path.to_owned());
    let (mut token, mut length) = (None, 0);
    loop {
        line.clear();
        let read = head.read_line(&mut line).await.map_err(|_| malformed())?;
        if read == 0 {
            return Err(malformed());
        }
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => token = value.strip_prefix("Bearer ").map(str::to_owned),
            "content-length" => length = value.parse().map_err(|_| malformed())?,
            _ => {}
        }
    }
    if length > limit {
        return Err(refusal(413, "Tool bridge request body is too large"));
    }
    let mut body = vec![0; length];
    head.read_exact(&mut body).await.map_err(|_| malformed())?;
    let body = match body.is_empty() {
        true => json!({}),
        false => serde_json::from_slice(&body)
            .map_err(|_| refusal(400, "Malformed JSON request body"))?,
    };
    Ok(Request {
        method,
        path,
        token,
        body,
    })
}

pub(super) fn url_decode(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = tail.get(..2).filter(|_| *first == b'%');
        let hex = hex.and_then(|hex| std::str::from_utf8(hex).ok());
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                bytes.push(byte);
                rest = &tail[2..];
            }
            None => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
