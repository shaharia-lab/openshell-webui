//! Methods whose gateway error messages never leave the backend. A gateway
//! error can echo request values (secret material, for example), so for the
//! methods in `SANITIZED` the response and the audit record carry a fixed text
//! chosen by the error's reason, then its gRPC code. Status, code and reason
//! are kept. Every other method behaves as before.

use std::fmt::Display;

use crate::error::ApiError;

/// Allowlisted methods whose gateway error message never leaves the backend.
/// Add a method in the same change that allowlists it, under its branch's
/// comment.
const SANITIZED: &[&str] = &[
    // Value-carrying refresh writes (PR 1; PR 4 consumes, does not re-add):
    "ConfigureProviderRefresh",
    // Sandbox lifecycle writes (PR 3):
    "SuspendSandbox",
    "ResumeSandbox",
    "UpdateSandbox",
    // Value-carrying secret writes (PR 4):
];

/// Not a gateway method: lets unit tests sanitize without depending on which
/// real methods are listed.
#[cfg(test)]
const TEST_METHOD: &str = "TestSanitizedMethod";

/// The message for a malformed request body of a sanitized method.
pub const INVALID_BODY: &str = "invalid request body";

/// Every fixed text, by key. The single backend source: it must equal
/// `frontend/src/api/sanitized-errors.json` (`fixed_texts_match_the_shared_fixture`).
pub const TEXTS: &[(&str, &str)] = &[
    ("conflict", "the resource changed since it was read"),
    ("outcomeUncertain", "the gateway has not confirmed the outcome of the request"),
    ("requestIdMismatch", "the request ID was already used for a different request"),
    ("invalid", "gateway rejected a field"),
    ("precondition", "gateway refused the request in its current state"),
    ("exists", "already exists"),
    ("notFound", "not found"),
    ("limit", "limit reached"),
    ("denied", "permission denied"),
    ("unauthenticated", "not authenticated"),
    ("unsupported", "not supported by this gateway"),
    ("other", "gateway request failed"),
    ("invalidBody", INVALID_BODY),
    ("readOnly", "the WebUI runs in read-only mode"),
];

/// Whether `method`'s gateway errors are replaced by fixed texts.
pub fn sanitizes_errors(method: &str) -> bool {
    #[cfg(test)]
    if method == TEST_METHOD {
        return true;
    }
    SANITIZED.contains(&method)
}

/// The fixed text for `key`. Panics on an unknown key (a programming error).
pub fn text(key: &str) -> &'static str {
    TEXTS.iter().find(|(k, _)| *k == key).map(|(_, v)| *v).unwrap_or_else(|| panic!("no fixed error text {key}"))
}

/// Replaces the message with a fixed text; keeps status, gRPC code and reason.
pub fn sanitize(method: &str, err: ApiError) -> ApiError {
    let message = method_text(method, &err).unwrap_or_else(|| generic_text(&err));
    ApiError { message: message.to_owned(), ..err }
}

/// Method-specific texts: the extension point for later changes. An arm checks
/// `err.reason` first and may fall back to matching `err.message` (server side
/// only: the message is discarded afterwards).
fn method_text(method: &str, _err: &ApiError) -> Option<&'static str> {
    #[allow(clippy::match_single_binding)]
    match method {
        _ => None,
    }
}

/// The generic text: by reason first, then by gRPC code.
fn generic_text(err: &ApiError) -> &'static str {
    let by_reason = match err.reason.as_deref() {
        Some("RESOURCE_VERSION_CONFLICT") => Some("conflict"),
        Some("REQUEST_OUTCOME_UNCERTAIN") => Some("outcomeUncertain"),
        Some("REQUEST_ID_PAYLOAD_MISMATCH") => Some("requestIdMismatch"),
        _ => None,
    };
    let key = by_reason.unwrap_or(match err.grpc_code {
        Some("Aborted") => "conflict",
        Some("InvalidArgument") => "invalid",
        Some("FailedPrecondition") => "precondition",
        Some("AlreadyExists") => "exists",
        Some("NotFound") => "notFound",
        Some("ResourceExhausted") => "limit",
        Some("PermissionDenied") => "denied",
        Some("Unauthenticated") => "unauthenticated",
        Some("Unimplemented") => "unsupported",
        _ => "other",
    });
    text(key)
}

/// `sanitize` for listed methods; anything else unchanged.
pub fn guard(method: &str, err: ApiError) -> ApiError {
    if sanitizes_errors(method) { sanitize(method, err) } else { err }
}

/// The error for a request body that does not parse. Sanitized methods get
/// `INVALID_BODY` (the parse error can quote the body).
pub fn body_error(method: &str, detail: impl Display) -> ApiError {
    if sanitizes_errors(method) {
        ApiError::bad_request(INVALID_BODY)
    } else {
        ApiError::bad_request(format!("invalid {method} request: {detail}"))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use tonic::{Code, Status};

    use super::*;
    use crate::error::{ApiError, status_with_reason};

    const SECRET: &str = "not-a-real-secret";

    fn from(code: Code) -> ApiError {
        ApiError::from(Status::new(code, format!("value {SECRET} rejected")))
    }

    fn with_reason(code: Code, reason: &str) -> ApiError {
        ApiError::from(status_with_reason(code, &format!("value {SECRET} rejected"), reason, "openshell.nvidia.com"))
    }

    #[test]
    fn only_listed_methods_are_sanitized() {
        assert!(sanitizes_errors(TEST_METHOD));
        assert!(sanitizes_errors("ConfigureProviderRefresh"));
        assert!(!sanitizes_errors("DeleteSandbox"));
        for m in SANITIZED {
            assert_eq!(crate::rpcs::lookup(m), Some(crate::rpcs::Access::Write), "{m} must be an allowlisted write");
        }
    }

    #[test]
    fn sanitize_uses_the_reason_first_then_the_code() {
        let cases = [
            (with_reason(Code::FailedPrecondition, "RESOURCE_VERSION_CONFLICT"), "conflict"),
            (from(Code::Aborted), "conflict"),
            (with_reason(Code::FailedPrecondition, "REQUEST_OUTCOME_UNCERTAIN"), "outcomeUncertain"),
            (with_reason(Code::InvalidArgument, "REQUEST_ID_PAYLOAD_MISMATCH"), "requestIdMismatch"),
            (from(Code::InvalidArgument), "invalid"),
            (with_reason(Code::InvalidArgument, "SOMETHING_NEW"), "invalid"),
            (from(Code::FailedPrecondition), "precondition"),
            (from(Code::AlreadyExists), "exists"),
            (from(Code::NotFound), "notFound"),
            (from(Code::ResourceExhausted), "limit"),
            (from(Code::PermissionDenied), "denied"),
            (from(Code::Unauthenticated), "unauthenticated"),
            (from(Code::Unimplemented), "unsupported"),
            (from(Code::Unavailable), "other"),
            (ApiError::internal(format!("connect error to 10.0.0.1 {SECRET}")), "other"),
        ];
        for (err, key) in cases {
            let out = sanitize(TEST_METHOD, err.clone());
            assert_eq!(out.message, text(key), "{err:?}");
            assert_eq!((out.status, out.grpc_code, &out.reason), (err.status, err.grpc_code, &err.reason));
            assert!(!out.message.contains(SECRET));
        }
        // An unknown reason was dropped when the status was converted.
        assert_eq!(with_reason(Code::InvalidArgument, "SOMETHING_NEW").reason, None);
    }

    #[test]
    fn guard_and_body_error_follow_the_list() {
        let err = || ApiError::from(Status::invalid_argument(format!("bad value {SECRET}")));
        assert_eq!(guard(TEST_METHOD, err()).message, "gateway rejected a field");
        assert_eq!(guard("DeleteSandbox", err()).message, format!("bad value {SECRET}"));
        assert_eq!(
            body_error(TEST_METHOD, format!("invalid type at line 1 column 25: {SECRET}")),
            ApiError::bad_request(INVALID_BODY)
        );
        assert_eq!(body_error("DeleteSandbox", "x").message, "invalid DeleteSandbox request: x");
    }

    #[test]
    fn fixed_texts_match_the_shared_fixture() {
        let fixture: BTreeMap<String, String> =
            serde_json::from_str(include_str!("../../frontend/src/api/sanitized-errors.json")).unwrap();
        let texts: BTreeMap<String, String> = TEXTS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(
            texts, fixture,
            "sensitive::TEXTS and frontend/src/api/sanitized-errors.json must list the same texts"
        );
        assert_eq!(ApiError::read_only().message, text("readOnly"));
        assert_eq!(text("invalidBody"), INVALID_BODY);
    }
}
