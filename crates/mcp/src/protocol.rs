//! JSON-RPC 2.0, as much of it as MCP uses.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub jsonrpc: String,
    /// Absent on a notification, which expects no reply.
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl Request {
    /// A notification gets no response, and answering one is a protocol
    /// error that some clients treat as fatal.
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Response {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, error: RpcError) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn parse_error(detail: impl std::fmt::Display) -> Self {
        Self {
            code: -32700,
            message: format!("could not parse the request: {detail}"),
            data: None,
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            message: format!("unknown method: {method}"),
            data: None,
        }
    }

    pub fn invalid_params(detail: impl std::fmt::Display) -> Self {
        Self {
            code: -32602,
            message: detail.to_string(),
            data: None,
        }
    }

    /// A Quarry error, with its stable code in `data` so a client that knows
    /// Quarry can act on it rather than only print it.
    pub fn from_quarry(e: &quarry_core::QuarryError) -> Self {
        Self {
            code: -32000,
            message: e.for_model(),
            data: Some(serde_json::json!({
                "code": e.code.as_str(),
                "params": e.params,
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarry_core::{ErrorCode, QuarryError, err};

    #[test]
    fn a_notification_is_recognised_by_its_missing_id() {
        let n: Request =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .unwrap();
        assert!(n.is_notification());

        let c: Request =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap();
        assert!(!c.is_notification());
    }

    #[test]
    fn a_string_id_round_trips_unchanged() {
        // Some clients use strings, some integers. Echoing back a different
        // type breaks the client's own request matching.
        let r: Request =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":"abc","method":"tools/list"}"#).unwrap();
        let out = serde_json::to_value(Response::ok(r.id.unwrap(), Value::Null)).unwrap();
        assert_eq!(out["id"], "abc");
    }

    #[test]
    fn a_successful_response_has_no_error_key_at_all() {
        // A null `error` makes some clients treat the call as failed.
        let out =
            serde_json::to_value(Response::ok(1.into(), serde_json::json!({"a": 1}))).unwrap();
        assert!(out.get("error").is_none());
        assert_eq!(out["jsonrpc"], "2.0");
    }

    #[test]
    fn a_failed_response_has_no_result_key_at_all() {
        let out =
            serde_json::to_value(Response::err(1.into(), RpcError::method_not_found("x"))).unwrap();
        assert!(out.get("result").is_none());
        assert_eq!(out["error"]["code"], -32601);
    }

    #[test]
    fn a_guardrail_refusal_carries_its_stable_code_for_the_client() {
        let e = err!(SqlTableNotAllowed, table = "payroll", allowed = "orders");
        let out = serde_json::to_value(RpcError::from_quarry(&e)).unwrap();
        assert_eq!(out["data"]["code"], "SQL_TABLE_NOT_ALLOWED");
        assert_eq!(out["data"]["params"]["table"], "payroll");
        // And the message is the one the model can act on.
        assert!(out["message"].as_str().unwrap().contains("allowed=orders"));
    }

    #[test]
    fn an_internal_error_still_produces_a_well_formed_rpc_error() {
        let out = serde_json::to_value(RpcError::from_quarry(&QuarryError::new(
            ErrorCode::Internal,
        )))
        .unwrap();
        assert_eq!(out["code"], -32000);
        assert_eq!(out["data"]["code"], "INTERNAL");
    }
}
