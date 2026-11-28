//! Stable error codes. Every `{ok:false}` reply (HTTP) and every MCP tool error carries a
//! snake_case `code` next to the human-readable `error`; clients branch on `code`, never on the
//! text.
//!
//! Errors stay `anyhow::Error` inside winseatd. A [`CodedError`] somewhere in the chain gives the
//! code (outer `.context(...)` keeps it); errors without one are `bad_request` (argument
//! validation is by far the most common untagged failure).

use std::fmt;

use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Code {
    /// Bad or missing arguments, bad JSON, wrong method.
    BadRequest,
    /// No such tool / endpoint.
    UnknownTool,
    /// Missing or wrong `X-Winseat-Token`.
    Unauthorized,
    /// Looks like a browser request (Origin header, foreign Host, non-JSON POST).
    ForbiddenOrigin,
    /// Unknown app_id, no process/window matching pid/title/exe, unknown lease/device.
    NotFound,
    /// The app has no (visible) window, or it disappeared.
    NoWindow,
    /// Target bitness differs from winseatd's and the hook is not loaded yet.
    BitnessMismatch,
    /// Injecting winseat_hook.dll failed (or its pipe never appeared).
    InjectFailed,
    /// Talking to the hook's named pipe failed.
    PipeFailed,
    /// Deny-list: anti-cheat, credential/elevation UI, elevated process, user deny.txt.
    Denied,
    /// The human owns the app right now (pass `force: true` to override).
    Refused,
    /// wait_idle ran out of time.
    Timeout,
    /// Recognised but not implemented (backend sandbox, jpeg, minimized window, ...).
    Unsupported,
    /// An OS permission winseatd needs is not granted (macOS Accessibility / Screen Recording).
    Permission,
    /// Anything else that is our fault.
    Internal,
}

impl Code {
    pub const ALL: [Code; 15] = [
        Code::BadRequest,
        Code::UnknownTool,
        Code::Unauthorized,
        Code::ForbiddenOrigin,
        Code::NotFound,
        Code::NoWindow,
        Code::BitnessMismatch,
        Code::InjectFailed,
        Code::PipeFailed,
        Code::Denied,
        Code::Refused,
        Code::Timeout,
        Code::Unsupported,
        Code::Permission,
        Code::Internal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Code::BadRequest => "bad_request",
            Code::UnknownTool => "unknown_tool",
            Code::Unauthorized => "unauthorized",
            Code::ForbiddenOrigin => "forbidden_origin",
            Code::NotFound => "not_found",
            Code::NoWindow => "no_window",
            Code::BitnessMismatch => "bitness_mismatch",
            Code::InjectFailed => "inject_failed",
            Code::PipeFailed => "pipe_failed",
            Code::Denied => "denied",
            Code::Refused => "refused",
            Code::Timeout => "timeout",
            Code::Unsupported => "unsupported",
            Code::Permission => "permission",
            Code::Internal => "internal",
        }
    }

    /// HTTP status for a reply with this code (API.md, "Error codes").
    pub fn http_status(self) -> u16 {
        match self {
            Code::BadRequest | Code::BitnessMismatch => 400,
            Code::Unauthorized => 401,
            Code::ForbiddenOrigin | Code::Permission => 403,
            Code::UnknownTool | Code::NotFound | Code::NoWindow => 404,
            Code::Refused | Code::Timeout => 409,
            Code::Denied => 422,
            Code::InjectFailed | Code::PipeFailed | Code::Internal => 500,
            Code::Unsupported => 501,
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An error with a stable code and optional extra reply fields (e.g. `owner` for `timeout`).
#[derive(Debug)]
pub struct CodedError {
    pub code: Code,
    pub message: String,
    pub data: Map<String, Value>,
}

impl fmt::Display for CodedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodedError {}

/// New coded error.
pub fn coded(code: Code, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(CodedError { code, message: message.into(), data: Map::new() })
}

/// New coded error with extra reply fields.
pub fn coded_with(code: Code, message: impl Into<String>, data: Value) -> anyhow::Error {
    let data = match data {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    anyhow::Error::new(CodedError { code, message: message.into(), data })
}

fn find(e: &anyhow::Error) -> Option<&CodedError> {
    e.chain().find_map(|c| c.downcast_ref::<CodedError>())
}

/// Give `e` a code unless it already has one (the innermost/first code wins: it is the most
/// specific). The message is kept as is.
pub fn tag(code: Code, e: anyhow::Error) -> anyhow::Error {
    if find(&e).is_some() { e } else { coded(code, format!("{e:#}")) }
}

/// The code of an error (`bad_request` when untagged).
pub fn code_of(e: &anyhow::Error) -> Code {
    find(e).map_or(Code::BadRequest, |c| c.code)
}

/// `.code(Code::X)` on a Result: tag its error.
pub trait CodeExt<T> {
    fn code(self, code: Code) -> anyhow::Result<T>;
}

impl<T, E: Into<anyhow::Error>> CodeExt<T> for Result<T, E> {
    fn code(self, code: Code) -> anyhow::Result<T> {
        self.map_err(|e| tag(code, e.into()))
    }
}

/// `{ok:false, code, error, ...extra}` for a failed tool call.
pub fn error_json(e: &anyhow::Error) -> Value {
    let mut m = Map::new();
    m.insert("ok".into(), Value::Bool(false));
    m.insert("code".into(), json!(code_of(e).as_str()));
    m.insert("error".into(), json!(format!("{e:#}")));
    if let Some(c) = find(e) {
        for (k, v) in &c.data {
            if !m.contains_key(k) {
                m.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(m)
}

/// `{ok:false, code, error}` for errors raised by the doors themselves.
pub fn plain_json(code: Code, message: impl Into<String>) -> Value {
    json!({ "ok": false, "code": code.as_str(), "error": message.into() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;

    #[test]
    fn codes_are_snake_case_unique_and_mapped() {
        for (i, a) in Code::ALL.iter().enumerate() {
            let s = a.as_str();
            assert!(s.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{s}");
            assert!([400, 401, 403, 404, 409, 422, 500, 501].contains(&a.http_status()), "{s}");
            for b in &Code::ALL[i + 1..] {
                assert_ne!(s, b.as_str());
            }
        }
        assert_eq!(Code::Refused.http_status(), 409);
        assert_eq!(Code::Denied.http_status(), 422);
        assert_eq!(Code::Unauthorized.http_status(), 401);
        assert_eq!(Code::ForbiddenOrigin.http_status(), 403);
        assert_eq!(Code::Permission.http_status(), 403);
        assert_eq!(Code::Permission.as_str(), "permission");
        assert_eq!(Code::NotFound.http_status(), 404);
        assert_eq!(Code::Unsupported.http_status(), 501);
        assert_eq!(Code::Internal.http_status(), 500);
        assert_eq!(Code::BadRequest.http_status(), 400);
    }

    #[test]
    fn code_survives_context_and_first_tag_wins() {
        let e = coded(Code::PipeFailed, "pipe broke");
        let e = Err::<(), _>(e).context("attach").unwrap_err();
        assert_eq!(code_of(&e), Code::PipeFailed);
        let e = tag(Code::Internal, e);
        assert_eq!(code_of(&e), Code::PipeFailed);
        assert!(format!("{e:#}").contains("pipe broke"));

        let plain = anyhow::anyhow!("missing x");
        assert_eq!(code_of(&plain), Code::BadRequest);
        let t = Err::<(), _>(anyhow::anyhow!("boom")).code(Code::Internal).unwrap_err();
        assert_eq!(code_of(&t), Code::Internal);
        assert_eq!(t.to_string(), "boom");
    }

    #[test]
    fn json_shape() {
        let e = coded_with(Code::Timeout, "still busy", json!({ "owner": "human", "ok": true }));
        let v = error_json(&e);
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "timeout");
        assert_eq!(v["error"], "still busy");
        assert_eq!(v["owner"], "human");
        let p = plain_json(Code::Unauthorized, "token");
        assert_eq!(p["code"], "unauthorized");
    }
}
