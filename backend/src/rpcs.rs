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

use Access::{Read, Write};

const ALLOWED: &[(&str, Access)] = &[
    // Sandboxes.
    ("CreateSandbox", Write),
    ("StartSandbox", Write),
    ("StopSandbox", Write),
    ("DeleteSandbox", Write),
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
    // Workspace secrets (RevealSecret and SetSecretRefreshUse are operator-only; never allowlisted).
    ("CreateSecret", Write),
    ("UpdateSecret", Write),
    ("DeleteSecret", Write),
];

/// Methods on resources that exist per workspace only: refused with
/// `?workspace=*` (secrets).
const NAMED_WORKSPACE_ONLY: &[&str] = &["CreateSecret", "UpdateSecret", "DeleteSecret"];

/// Whether `method` must target one named workspace.
pub fn named_workspace_only(method: &str) -> bool {
    NAMED_WORKSPACE_ONLY.contains(&method)
}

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
            "SetSecretRefreshUse",
        ] {
            assert_eq!(lookup(name), None, "{name}");
        }
        // Gateway methods that reveal or copy secret material; they must exist
        // so a typo cannot make the check above vacuous.
        for name in
            ["RevealSecret", "GetSandboxProviderAccessToken", "InlineProviderRefreshSecrets", "SetSecretRefreshUse"]
        {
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
    fn local_only_methods_are_not_allowlisted() {
        // Used only inside backend domain modules (reachability probe, port
        // forwards, SSH); never callable from the browser.
        for name in ["Health", "CreateSshSession", "RevokeSshSession", "ForwardTcp"] {
            assert_eq!(lookup(name), None, "{name}");
            assert!(reflect::method(name).is_ok(), "{name} is not a gateway method");
        }
    }

    #[test]
    fn secret_writes_are_allowlisted_and_named_only() {
        for name in ["CreateSecret", "UpdateSecret", "DeleteSecret"] {
            assert_eq!(lookup(name), Some(Write), "{name}");
            assert!(named_workspace_only(name), "{name}");
        }
        // Reads go through the dedicated GET routes only.
        assert_eq!(lookup("GetSecret"), None);
        assert_eq!(lookup("ListSecrets"), None);
        assert!(named_workspace_only("DeleteSecret") && !named_workspace_only("DeleteSandbox"));
    }
}
