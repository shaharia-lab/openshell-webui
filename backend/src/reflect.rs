//! Reflection helpers over the OpenShell descriptor pool: method lookup,
//! proto JSON in and out, and the request fields the backend fills in.

use std::sync::LazyLock;

use prost_reflect::{
    DeserializeOptions, DynamicMessage, Kind, MessageDescriptor, MethodDescriptor, ReflectMessage, SerializeOptions,
    ServiceDescriptor, Value,
};

use crate::{
    error::ApiError,
    proto::{POOL, SERVICES},
};

static SERVICE_DESCS: LazyLock<Vec<ServiceDescriptor>> = LazyLock::new(|| {
    SERVICES
        .iter()
        .map(|s| POOL.get_service_by_name(s).unwrap_or_else(|| panic!("{s} is in the descriptor pool")))
        .collect()
});

/// A gateway method by its short name, e.g. `ListSandboxes`, looked up across
/// exactly `proto::SERVICES` (never the whole pool). The descriptor's
/// `parent_service()` is the service that owns it. A name in more than one
/// service is an internal error, never a guess.
pub fn method(name: &str) -> Result<MethodDescriptor, ApiError> {
    find_method(SERVICE_DESCS.iter(), name)
}

fn find_method<'a>(
    services: impl IntoIterator<Item = &'a ServiceDescriptor>,
    name: &str,
) -> Result<MethodDescriptor, ApiError> {
    let mut found = services.into_iter().flat_map(|s| s.methods()).filter(|m| m.name() == name);
    let first = found.next().ok_or_else(|| ApiError::not_found(format!("unknown gateway method {name}")))?;
    if found.next().is_some() {
        return Err(ApiError::internal(format!("gateway method {name} is in more than one service")));
    }
    Ok(first)
}

/// A message type by its full name, e.g. `openshell.sandbox.v1.SandboxPolicy`.
pub fn message(full_name: &str) -> MessageDescriptor {
    POOL.get_message_by_name(full_name).unwrap_or_else(|| panic!("{full_name} is in the descriptor pool"))
}

/// Parses proto JSON (proto or JSON field names) into a message. Unknown
/// fields are errors, as with Go's protojson.
pub fn from_json(desc: &MessageDescriptor, json: serde_json::Value) -> Result<DynamicMessage, ApiError> {
    DynamicMessage::deserialize_with_options(desc.clone(), json, &DeserializeOptions::new())
        .map_err(|e| ApiError::bad_request(format!("invalid {}: {e}", desc.name())))
}

/// Serializes a message as proto JSON with proto field names.
pub fn to_json(msg: &DynamicMessage) -> serde_json::Value {
    msg.serialize_with_options(serde_json::value::Serializer, &SerializeOptions::new().use_proto_field_name(true))
        .expect("a dynamic message always serializes to JSON")
}

/// Converts a generated message into a dynamic one of the same type.
pub fn to_dynamic<M: prost::Message>(msg: &M, full_name: &str) -> DynamicMessage {
    DynamicMessage::decode(message(full_name), msg.encode_to_vec().as_slice())
        .expect("a generated message decodes as its own descriptor")
}

/// A string field's value, or empty when unset or absent.
pub fn string_field(msg: &DynamicMessage, name: &str) -> String {
    match msg.get_field_by_name(name).as_deref() {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

fn bool_field(msg: &DynamicMessage, name: &str) -> bool {
    matches!(msg.get_field_by_name(name).as_deref(), Some(Value::Bool(true)))
}

/// Sets `workspace_scope` when the request has one. Requests with
/// `global: true` act on the gateway as a whole and must not carry a scope.
pub fn set_workspace(msg: &mut DynamicMessage, selector: serde_json::Value) -> Result<(), ApiError> {
    let Some(field) = msg.descriptor().get_field_by_name("workspace_scope") else {
        return Ok(());
    };
    if bool_field(msg, "global") {
        msg.clear_field(&field);
        return Ok(());
    }
    if let Kind::Message(desc) = field.kind() {
        msg.set_field(&field, Value::Message(from_json(&desc, selector)?));
    }
    Ok(())
}

/// Removes `workspace_scope`, for requests that act at platform scope.
pub fn clear_workspace(msg: &mut DynamicMessage) {
    if let Some(field) = msg.descriptor().get_field_by_name("workspace_scope") {
        msg.clear_field(&field);
    }
}

/// Clears `request_id`. The gateway keeps every request ID for 24 hours, at
/// most 1000 per caller, and refuses the caller's ID-carrying writes beyond
/// that. Except for the methods in `rpcs::keeps_request_id` (checked with
/// `check_request_id` instead), the WebUI never retries with the same ID, so it
/// sends none, like the CLI.
pub fn clear_request_id(msg: &mut DynamicMessage) {
    msg.clear_field_by_name("request_id");
}

/// Accepts a request whose `request_id` is absent or empty, or a hyphenated
/// `8-4-4-4-12` hex UUID that is not all zeros.
pub fn check_request_id(msg: &DynamicMessage) -> Result<(), ApiError> {
    let id = string_field(msg, "request_id");
    if id.is_empty() || is_nonzero_uuid(&id) {
        Ok(())
    } else {
        Err(ApiError::bad_request("invalid request_id: expected a nonzero UUID"))
    }
}

fn is_nonzero_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    let lens_ok = groups.len() == 5 && groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12]);
    lens_ok
        && groups.iter().all(|g| g.bytes().all(|b| b.is_ascii_hexdigit()))
        && id.bytes().any(|b| b != b'0' && b != b'-')
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use serde_json::json;

    use super::*;
    use crate::proto::{EXCLUDED_SERVICES, SERVICES};

    #[test]
    fn request_id_must_be_a_nonzero_uuid() {
        let desc = method("UpdateSandbox").unwrap().input();
        let msg = |id: Option<&str>| {
            let mut body = json!({"name": "sb"});
            if let Some(id) = id {
                body["request_id"] = json!(id);
            }
            from_json(&desc, body).unwrap()
        };
        assert!(check_request_id(&msg(None)).is_ok());
        assert!(check_request_id(&msg(Some(""))).is_ok());
        assert!(check_request_id(&msg(Some("3f1c6c2e-1a2b-4c3d-8e4f-5a6b7c8d9e0f"))).is_ok());
        assert!(check_request_id(&msg(Some("3F1C6C2E-1A2B-4C3D-8E4F-5A6B7C8D9E0F"))).is_ok());
        for bad in [
            "not-a-uuid",
            "00000000-0000-0000-0000-000000000000",
            "3f1c6c2e1a2b4c3d8e4f5a6b7c8d9e0f",
            "3f1c6c2e-1a2b-4c3d-8e4f-5a6b7c8d9e0",
            "3f1c6c2e-1a2b-4c3d-8e4f-5a6b7c8d9e0fa",
            "3f1c6c2e-1a2b-4c3d-8e4f_5a6b7c8d9e0f",
            "3f1c6c2g-1a2b-4c3d-8e4f-5a6b7c8d9e0f",
        ] {
            let err = check_request_id(&msg(Some(bad))).unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "{bad}");
            assert_eq!(err.message, "invalid request_id: expected a nonzero UUID", "{bad}");
        }
    }

    #[test]
    fn methods_resolve_in_their_own_service() {
        let svc = |n: &str| method(n).unwrap().parent_service().full_name().to_owned();
        assert_eq!(svc("ListSandboxes"), "openshell.v1.OpenShell");
        assert_eq!(svc("UpdateSandbox"), "openshell.v1.SandboxUpdates");
        assert_eq!(svc("GetServiceRouteSnapshot"), "openshell.v1.ServiceDiscovery");
        assert!(method("WatchServiceRoutes").unwrap().is_server_streaming());
    }

    #[test]
    fn a_name_in_two_services_is_an_error() {
        let os = POOL.get_service_by_name("openshell.v1.OpenShell").unwrap();
        let err = find_method([&os, &os], "ListSandboxes").unwrap_err();
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(find_method([&os], "UpdateSandbox").is_err()); // not searched outside the given list
    }

    #[test]
    fn every_pool_service_is_supported_or_excluded() {
        // A new upstream service needs a deliberate support-or-exclude decision.
        for s in POOL.services() {
            let n = s.full_name();
            let (sup, exc) = (SERVICES.contains(&n), EXCLUDED_SERVICES.contains(&n));
            assert!(sup ^ exc, "{n} must be in exactly one of SERVICES and EXCLUDED_SERVICES");
        }
        for n in SERVICES.iter().chain(EXCLUDED_SERVICES.iter()) {
            assert!(POOL.get_service_by_name(n).is_some(), "{n} is not in the descriptor pool");
        }
    }

    #[test]
    fn method_names_are_unique_across_services() {
        // Every method of every listed service resolves (none is ambiguous today).
        for s in SERVICES {
            for m in POOL.get_service_by_name(s).unwrap().methods() {
                assert_eq!(method(m.name()).unwrap().full_name(), m.full_name());
            }
        }
    }

    #[test]
    fn json_round_trip_uses_proto_names_and_rejects_unknown_fields() {
        let m = method("ListSandboxes").unwrap();
        let req = from_json(&m.input(), json!({"workspace_scope": {"workspace": "default"}, "pageSize": 5})).unwrap();
        assert_eq!(to_json(&req), json!({"workspace_scope": {"workspace": "default"}, "page_size": 5}));
        assert!(from_json(&m.input(), json!({"nope": 1})).is_err());
        assert!(method("NoSuchMethod").is_err());
    }

    #[test]
    fn workspace_is_filled_and_request_id_cleared() {
        let m = method("CreateSandbox").unwrap();
        let mut req = from_json(&m.input(), json!({"request_id": "3f1c6c2e-0000-4000-8000-000000000000"})).unwrap();
        set_workspace(&mut req, json!({"workspace": "team"})).unwrap();
        clear_request_id(&mut req);
        let out = to_json(&req);
        assert_eq!(out["workspace_scope"], json!({"workspace": "team"}));
        assert!(out.get("request_id").is_none());
    }

    #[test]
    fn clear_workspace_removes_a_scope_from_the_body() {
        let m = method("ImportProviderProfiles").unwrap();
        let mut req = from_json(&m.input(), json!({"workspace_scope": {"workspace": "team"}})).unwrap();
        clear_workspace(&mut req);
        assert!(to_json(&req).get("workspace_scope").is_none());
    }

    #[test]
    fn global_requests_have_no_workspace_scope() {
        let m = method("UpdateConfig").unwrap();
        let mut req = from_json(&m.input(), json!({"global": true, "setting_key": "k"})).unwrap();
        set_workspace(&mut req, json!({"workspace": "team"})).unwrap();
        assert!(to_json(&req).get("workspace_scope").is_none());
    }
}
