//! The allowlist of gateway methods reachable through
//! `POST /api/gw/{gw}/call/{method}`. Anything not listed here (sandbox
//! tokens, provider environments, supervisor and peer RPCs) is unreachable
//! from the browser.

/// Whether a method changes state. Writes are refused in read-only mode and
/// recorded in the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

use std::time::Duration;

use Access::{Read, Write};

const ALLOWED: &[(&str, Access)] = &[
    // Sandboxes.
    ("CreateSandbox", Write),
    ("StartSandbox", Write),
    ("StopSandbox", Write),
    ("DeleteSandbox", Write),
    ("SuspendSandbox", Write),
    ("ResumeSandbox", Write),
    ("UpdateSandbox", Write),
    ("AttachSandboxProvider", Write),
    ("DetachSandboxProvider", Write),
    ("ListSandboxProviders", Read),
    ("GetSandboxProviderStatus", Read),
    // Policy and settings.
    ("UpdateConfig", Write),
    ("GetSandboxPolicyStatus", Read),
    ("GetGatewayConfig", Read),
    // Policy proposals (drafts).
    ("GetDraftPolicy", Read),
    ("GetDraftHistory", Read),
    ("ApproveDraftChunk", Write),
    ("RejectDraftChunk", Write),
    ("ApproveAllDraftChunks", Write),
    ("UndoDraftChunk", Write),
    ("ClearDraftChunks", Write),
    ("EditDraftChunk", Write),
    // Providers and profiles.
    ("GetProvider", Read),
    ("CreateProvider", Write),
    ("UpdateProvider", Write),
    ("DeleteProvider", Write),
    ("RotateProviderCredential", Write),
    ("GetProviderRefreshStatus", Read),
    ("ConfigureProviderRefresh", Write),
    ("DeleteProviderRefresh", Write),
    ("GetProviderProfile", Read),
    ("LintProviderProfiles", Read),
    ("ImportProviderProfiles", Write),
    ("UpdateProviderProfiles", Write),
    ("DeleteProviderProfile", Write),
    // Templates and services.
    ("GetSandboxTemplate", Read),
    ("CreateSandboxTemplate", Write),
    ("DeleteSandboxTemplate", Write),
    ("GetService", Read),
    ("ExposeService", Write),
    ("DeleteService", Write),
    // Workspaces and members.
    ("GetWorkspace", Read),
    ("CreateWorkspace", Write),
    ("DeleteWorkspace", Write),
    ("ListWorkspaceMembers", Read),
    ("AddWorkspaceMember", Write),
    ("RemoveWorkspaceMember", Write),
];

/// Methods that also act on platform profiles, shared by every workspace:
/// called without a workspace scope (`?scope=platform`). The gateway allows
/// that for platform admins only.
const PLATFORM_SCOPED: &[&str] = &[
    "GetProviderProfile",
    "LintProviderProfiles",
    "ImportProviderProfiles",
    "UpdateProviderProfiles",
    "DeleteProviderProfile",
];

/// Whether `method` may be called at platform scope.
pub fn platform_scoped(method: &str) -> bool {
    PLATFORM_SCOPED.contains(&method)
}

/// Whether `method` forwards the browser's `request_id` to the gateway. Only
/// `UpdateSandbox` does: its outcome can be uncertain, and asking the gateway
/// again with the same ID and body (durable admission) replays the result
/// instead of applying the update twice. Every other method drops it.
pub fn keeps_request_id(method: &str) -> bool {
    method == "UpdateSandbox"
}

/// The call timeout of `method`, given the configured one for its access
/// level. `UpdateSandbox` gets at least 180 s: the gateway runs two stages of
/// up to a minute each (preflight and the accepted attempt), plus margin. A
/// longer configured timeout is kept.
pub fn call_timeout(method: &str, configured: Duration) -> Duration {
    match method {
        "UpdateSandbox" => configured.max(Duration::from_secs(180)),
        _ => configured,
    }
}

/// The access level of an allowlisted method, or `None` when the method is
/// not reachable from the UI.
pub fn lookup(method: &str) -> Option<Access> {
    ALLOWED.iter().find(|(name, _)| *name == method).map(|(_, a)| *a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reflect;

    #[test]
    fn every_allowlisted_method_exists_and_is_unary() {
        for (name, _) in ALLOWED {
            let m = reflect::method(name).unwrap_or_else(|_| panic!("{name} is not a method of a gateway service"));
            assert!(!m.is_client_streaming() && !m.is_server_streaming(), "{name} is streaming");
        }
    }

    #[test]
    fn sensitive_methods_are_not_allowlisted() {
        for name in [
            "IssueSandboxToken",
            "RefreshSandboxToken",
            "ExchangeProviderSubjectToken",
            "GetSandboxProviderEnvironment",
            "GetProviderCredentials",
            "RevealSecret",
            "GetSandboxProviderAccessToken",
            "InlineProviderRefreshSecrets",
        ] {
            assert_eq!(lookup(name), None, "{name}");
        }
        // Gateway methods that reveal or copy secret material; they must exist
        // so a typo cannot make the check above vacuous.
        for name in ["RevealSecret", "GetSandboxProviderAccessToken", "InlineProviderRefreshSecrets"] {
            assert!(reflect::method(name).is_ok(), "{name} is not a gateway method");
        }
        assert_eq!(lookup("DeleteSandbox"), Some(Write));
        for name in PLATFORM_SCOPED {
            assert!(lookup(name).is_some(), "{name} is not allowlisted");
        }
        assert!(!platform_scoped("CreateSandbox"));
        assert_eq!(lookup("GetDraftPolicy"), Some(Read));
    }

    #[test]
    fn lifecycle_methods_are_sanitized_writes_with_update_specific_handling() {
        for name in ["SuspendSandbox", "ResumeSandbox", "UpdateSandbox"] {
            assert_eq!(lookup(name), Some(Write), "{name}");
            assert!(crate::sensitive::sanitizes_errors(name), "{name}");
        }
        assert!(!crate::sensitive::sanitizes_errors("DeleteSandbox"));
        assert!(keeps_request_id("UpdateSandbox"));
        assert!(ALLOWED.iter().filter(|(n, _)| *n != "UpdateSandbox").all(|(n, _)| !keeps_request_id(n)));
        assert_eq!(call_timeout("UpdateSandbox", Duration::from_secs(30)), Duration::from_secs(180));
        assert_eq!(call_timeout("StartSandbox", Duration::from_secs(30)), Duration::from_secs(30));
    }

    #[test]
    fn update_timeout_never_shortens_a_longer_configured_timeout() {
        assert_eq!(call_timeout("UpdateSandbox", Duration::from_secs(600)), Duration::from_secs(600));
    }
}
