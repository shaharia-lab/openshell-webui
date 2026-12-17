//! The API error type. Every handler returns `Result<_, ApiError>`, which
//! renders as `{"error": "...", "code": "...", "reason": "..."}` with a
//! matching HTTP status (`code` and `reason` only when there is one).

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use prost::Message;
use serde::Serialize;
use tonic::Code;

/// The domain of the `google.rpc.ErrorInfo` details OpenShell attaches.
pub const OPENSHELL_DOMAIN: &str = "openshell.nvidia.com";

/// The `google.rpc.ErrorInfo` reasons the WebUI passes on: the reason table of
/// upstream `docs/sdk/api-errors.mdx` at `a1efbb38`. Add a reason here only
/// from that upstream table, in the change that acts on it.
pub const KNOWN_REASONS: &[&str] = &[
    "INVALID_ARGUMENT",
    "RESOURCE_VERSION_CONFLICT",
    "PROFILE_SOURCE_UNAVAILABLE",
    "DATABASE_UNAVAILABLE",
    "MUTATION_LOCK_TIMEOUT",
    "REQUEST_ID_PAYLOAD_MISMATCH",
    "REQUEST_OUTCOME_UNCERTAIN",
    "REQUEST_REPLAY_UNAVAILABLE",
    "REQUEST_STREAM_UNAVAILABLE",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    /// gRPC status code name, set when the error came from a gateway.
    pub grpc_code: Option<&'static str>,
    /// The gateway's `google.rpc.ErrorInfo` reason, only when its domain is
    /// OpenShell's and the reason is one of `KNOWN_REASONS` (it is external
    /// input). ErrorInfo metadata is never copied.
    pub reason: Option<String>,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), grpc_code: None, reason: None }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    pub fn read_only() -> Self {
        Self::forbidden("the WebUI runs in read-only mode")
    }
}

impl From<tonic::Status> for ApiError {
    fn from(s: tonic::Status) -> Self {
        Self {
            status: http_status(s.code()),
            message: s.message().to_owned(),
            grpc_code: Some(code_name(s.code())),
            reason: error_info_reason(s.details()),
        }
    }
}

/// The `google.rpc.Status` and `google.rpc.ErrorInfo` messages, decoded with
/// prost (both are stable three-field protos; no extra crate needed).
pub mod rpc_status {
    use std::collections::HashMap;

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct RpcStatus {
        #[prost(int32, tag = "1")]
        pub code: i32,
        #[prost(string, tag = "2")]
        pub message: String,
        #[prost(message, repeated, tag = "3")]
        pub details: Vec<prost_types::Any>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct ErrorInfo {
        #[prost(string, tag = "1")]
        pub reason: String,
        #[prost(string, tag = "2")]
        pub domain: String,
        #[prost(map = "string, string", tag = "3")]
        pub metadata: HashMap<String, String>,
    }
}

const ERROR_INFO_TYPE: &str = "google.rpc.ErrorInfo";

/// The reason of the first `google.rpc.ErrorInfo` in encoded `grpc-status-details-bin`,
/// when its domain is OpenShell's and the reason is in `KNOWN_REASONS`; otherwise none.
/// Undecodable details give none.
pub fn error_info_reason(details: &[u8]) -> Option<String> {
    if details.is_empty() {
        return None;
    }
    let status = rpc_status::RpcStatus::decode(details).ok()?;
    let any = status.details.iter().find(|a| a.type_url.rsplit('/').next() == Some(ERROR_INFO_TYPE))?;
    let info = rpc_status::ErrorInfo::decode(any.value.as_slice()).ok()?;
    if info.domain != OPENSHELL_DOMAIN {
        return None;
    }
    KNOWN_REASONS.iter().find(|r| **r == info.reason).map(|r| (*r).to_owned())
}

/// A status carrying a `google.rpc.ErrorInfo` with `reason` and `domain`, as a
/// gateway sends it. For tests and the fake gateway.
#[doc(hidden)]
pub fn status_with_reason(code: Code, msg: &str, reason: &str, domain: &str) -> tonic::Status {
    status_with_error_info(code, msg, reason, domain, &[])
}

/// As [`status_with_reason`], with `ErrorInfo.metadata` filled in.
#[doc(hidden)]
pub fn status_with_error_info(
    code: Code,
    msg: &str,
    reason: &str,
    domain: &str,
    metadata: &[(&str, &str)],
) -> tonic::Status {
    let info = rpc_status::ErrorInfo {
        reason: reason.into(),
        domain: domain.into(),
        metadata: metadata.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
    };
    let status = rpc_status::RpcStatus {
        code: code as i32,
        message: msg.into(),
        details: vec![prost_types::Any {
            type_url: format!("type.googleapis.com/{ERROR_INFO_TYPE}"),
            value: info.encode_to_vec(),
        }],
    };
    tonic::Status::with_details(code, msg, status.encode_to_vec().into())
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

#[derive(Serialize)]
struct Body<'a> {
    error: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Body { error: &self.message, code: self.grpc_code, reason: self.reason.as_deref() };
        (self.status, Json(body)).into_response()
    }
}

/// Maps a gRPC status to the closest HTTP status; anything unmapped is a
/// gateway failure (502).
pub fn http_status(code: Code) -> StatusCode {
    match code {
        Code::InvalidArgument | Code::FailedPrecondition | Code::OutOfRange => StatusCode::BAD_REQUEST,
        Code::NotFound => StatusCode::NOT_FOUND,
        Code::AlreadyExists | Code::Aborted => StatusCode::CONFLICT,
        Code::PermissionDenied => StatusCode::FORBIDDEN,
        Code::Unauthenticated => StatusCode::UNAUTHORIZED,
        Code::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
        Code::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Code::DeadlineExceeded => StatusCode::GATEWAY_TIMEOUT,
        Code::Unimplemented => StatusCode::NOT_IMPLEMENTED,
        _ => StatusCode::BAD_GATEWAY,
    }
}

/// The canonical gRPC code name, as the gateway and the Go server report it.
pub fn code_name(code: Code) -> &'static str {
    match code {
        Code::Ok => "OK",
        Code::Cancelled => "Canceled",
        Code::Unknown => "Unknown",
        Code::InvalidArgument => "InvalidArgument",
        Code::DeadlineExceeded => "DeadlineExceeded",
        Code::NotFound => "NotFound",
        Code::AlreadyExists => "AlreadyExists",
        Code::PermissionDenied => "PermissionDenied",
        Code::ResourceExhausted => "ResourceExhausted",
        Code::FailedPrecondition => "FailedPrecondition",
        Code::Aborted => "Aborted",
        Code::OutOfRange => "OutOfRange",
        Code::Unimplemented => "Unimplemented",
        Code::Internal => "Internal",
        Code::Unavailable => "Unavailable",
        Code::DataLoss => "DataLoss",
        Code::Unauthenticated => "Unauthenticated",
    }
}

#[cfg(test)]
mod tests {
    use tonic::Status;

    use super::*;

    #[test]
    fn error_info_reason_is_exposed_only_for_the_openshell_domain() {
        let s = status_with_reason(Code::FailedPrecondition, "x", "REQUEST_OUTCOME_UNCERTAIN", "openshell.nvidia.com");
        let e = ApiError::from(s);
        assert_eq!(e.reason.as_deref(), Some("REQUEST_OUTCOME_UNCERTAIN"));
        assert_eq!(e.grpc_code, Some("FailedPrecondition"));
        let other = ApiError::from(status_with_reason(Code::Aborted, "x", "R", "example.com"));
        assert_eq!(other.reason, None);
        // Unknown reasons, even in the OpenShell domain, are dropped: reason is external input.
        let unknown = ApiError::from(status_with_reason(
            Code::InvalidArgument,
            "x",
            "SENTINEL-not-a-real-secret-7",
            "openshell.nvidia.com",
        ));
        assert_eq!(unknown.reason, None);
        assert_eq!(unknown.grpc_code, Some("InvalidArgument"));
        for r in KNOWN_REASONS {
            assert_eq!(
                ApiError::from(status_with_reason(Code::Aborted, "x", r, "openshell.nvidia.com")).reason.as_deref(),
                Some(*r)
            );
        }
        // A known reason in a known-looking but different domain is still dropped.
        let r = ApiError::from(status_with_reason(Code::Aborted, "x", "RESOURCE_VERSION_CONFLICT", "nvidia.com"));
        assert_eq!(r.reason, None);
        assert_eq!(ApiError::from(Status::aborted("plain")).reason, None);
        assert_eq!(error_info_reason(b"\xff\xff"), None); // garbage details never panic
    }

    #[test]
    fn the_error_body_has_a_reason_only_when_there_is_one() {
        async fn body(e: ApiError) -> serde_json::Value {
            let res = e.into_response();
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
            serde_json::from_slice(&bytes).unwrap()
        }
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let e = ApiError::from(status_with_reason(
                Code::Aborted,
                "m",
                "RESOURCE_VERSION_CONFLICT",
                "openshell.nvidia.com",
            ));
            assert_eq!(
                body(e).await,
                serde_json::json!({"error": "m", "code": "Aborted", "reason": "RESOURCE_VERSION_CONFLICT"})
            );
            assert_eq!(body(ApiError::bad_request("m")).await, serde_json::json!({"error": "m"}));
        });
    }

    #[test]
    fn grpc_status_maps_to_http_and_keeps_code_name() {
        let e = ApiError::from(tonic::Status::not_found("no sandbox"));
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        assert_eq!(e.grpc_code, Some("NotFound"));
        assert_eq!(e.message, "no sandbox");
        assert_eq!(http_status(Code::Internal), StatusCode::BAD_GATEWAY);
    }
}
