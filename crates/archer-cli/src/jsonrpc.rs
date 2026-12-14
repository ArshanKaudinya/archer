//! JSON-RPC 2.0 as Archer's servers speak it: the message envelope, request ids, the error
//! codes they answer with, and writing a message. Each server reads its own framing.

use std::io::{self, Write};

use serde::Serialize;
use serde_json::{Value, json};

/// A request's id: a string, or a whole number that fits in 64 bits, so that it comes back
/// exactly as sent.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct Id(Value);

impl Id {
    /// The id as a whole number, which every id of a request the server sends is.
    pub(crate) fn as_u64(&self) -> Option<u64> {
        self.0.as_u64()
    }
}

/// The errors Archer's servers answer with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorCode {
    Parse,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    /// The language server protocol's code for a request before `initialize`, in the range
    /// JSON-RPC leaves to servers.
    ServerNotInitialized,
}

impl ErrorCode {
    const fn number(self) -> i32 {
        match self {
            ErrorCode::Parse => -32700,
            ErrorCode::InvalidRequest => -32600,
            ErrorCode::MethodNotFound => -32601,
            ErrorCode::InvalidParams => -32602,
            ErrorCode::ServerNotInitialized => -32002,
        }
    }
}

/// A protocol error, sent as an error response.
#[derive(Debug)]
pub(crate) struct RpcError {
    code: ErrorCode,
    message: String,
}

impl RpcError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> RpcError {
        RpcError { code, message: message.into() }
    }
}

/// A message from the client, once its envelope is known to be valid.
#[derive(Debug)]
pub(crate) enum Message {
    Request {
        id: Id,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    /// A response to a request of the server's: its result, or `None` when it is an error.
    Response {
        id: Option<Id>,
        result: Option<Value>,
    },
}

/// How messages are delimited on the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    /// One message per line, as MCP sends them over stdio.
    Line,
    /// A `Content-Length` header before each message, as the language server protocol sends
    /// them.
    ContentLength,
}

/// Checks the JSON-RPC envelope of `value`. An invalid one comes back with the request's id
/// when it has a valid one, to answer it with.
pub(crate) fn read_message(value: Value) -> Result<Message, (Option<Id>, RpcError)> {
    let invalid = |id: &Option<Id>, message: &str| {
        (id.clone(), RpcError::new(ErrorCode::InvalidRequest, message))
    };
    let Value::Object(mut object) = value else {
        return Err(invalid(&None, "a message must be a JSON object"));
    };
    let id = match object.remove("id") {
        None => None,
        Some(id @ Value::String(_)) => Some(Id(id)),
        Some(Value::Number(number)) if number.is_i64() || number.is_u64() => {
            Some(Id(Value::Number(number)))
        }
        Some(_) => {
            return Err(invalid(
                &None,
                "a request's id must be a string or a whole number that fits in 64 bits",
            ));
        }
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid(&id, "a message must have \"jsonrpc\": \"2.0\""));
    }
    let method = match object.remove("method") {
        Some(Value::String(method)) => method,
        None if object.contains_key("error") => return Ok(Message::Response { id, result: None }),
        None if object.contains_key("result") => {
            return Ok(Message::Response { id, result: object.remove("result") });
        }
        _ => return Err(invalid(&id, "a request's method must be a string")),
    };
    let params = object.remove("params");
    Ok(match id {
        Some(id) => Message::Request { id, method, params },
        None => Message::Notification { method, params },
    })
}

/// The response that answers request `id` with `result`.
pub(crate) fn success(id: &Id, result: Value) -> Value {
    let mut response = json!({ "jsonrpc": "2.0", "id": id });
    response["result"] = result;
    response
}

/// The response that answers request `id` with `error`; `None` when the id is not known.
pub(crate) fn error_response(id: Option<&Id>, error: &RpcError) -> Value {
    let RpcError { code, message } = error;
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code.number(), "message": message },
    })
}

/// A request from the server, which the client answers with a response that has the same `id`.
pub(crate) fn request(id: u64, method: &str, params: Value) -> Value {
    let mut request = json!({ "jsonrpc": "2.0", "id": id, "method": method });
    request["params"] = params;
    request
}

/// A notification from the server, which the client does not answer.
pub(crate) fn notification(method: &str, params: Value) -> Value {
    let mut notification = json!({ "jsonrpc": "2.0", "method": method });
    notification["params"] = params;
    notification
}

/// Writes `message` to `output` in `framing`, and flushes it so the client reads it now.
///
/// # Errors
///
/// Fails when `output` cannot be written.
pub(crate) fn write(output: &mut impl Write, framing: Framing, message: &Value) -> io::Result<()> {
    match framing {
        Framing::Line => {
            serde_json::to_writer(&mut *output, message).map_err(io::Error::from)?;
            output.write_all(b"\n")?;
        }
        Framing::ContentLength => {
            let body = serde_json::to_vec(message).map_err(io::Error::from)?;
            write!(output, "Content-Length: {}\r\n\r\n", body.len())?;
            output.write_all(&body)?;
        }
    }
    output.flush()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Framing, write};

    #[test]
    fn a_line_framed_message_is_one_line_of_json() {
        let mut output = Vec::new();

        write(&mut output, Framing::Line, &json!({ "a": "b\nc" })).unwrap();

        assert_eq!(output, b"{\"a\":\"b\\nc\"}\n");
    }

    #[test]
    fn a_content_length_framed_message_counts_its_body_in_bytes() {
        let mut output = Vec::new();

        write(&mut output, Framing::ContentLength, &json!({ "a": "é" })).unwrap();

        assert_eq!(output, "Content-Length: 10\r\n\r\n{\"a\":\"é\"}".as_bytes());
    }
}
