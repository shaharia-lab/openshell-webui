//! Registry writes behind the WebUI's gateway dialogs: `openshell gateway
//! add`, `remove` and `select`. Every change goes through the
//! [`RegistryWriter`](super::registry_write::RegistryWriter) inside one
//! exclusive registry transaction.

use std::{path::PathBuf, time::Duration};

use axum::http::StatusCode;
use prost_reflect::DynamicMessage;
use serde::{Deserialize, Serialize};
use tonic::Code;

use super::{
    AuthMode, Gateway, GatewayClient, Gateways,
    cli_metadata::{self, CliMetadata, DEFAULT_OIDC_CLIENT_ID, OidcFields},
    endpoint::{self, Endpoint, Scheme},
    local_tls,
    registry::env_override,
    registry_write::{GatewayFile, RegistryTxn, RegistryWriteError, RegistryWriter},
};
use crate::{error::ApiError, oauth, reflect};

pub const INVALID_BODY: &str = "the request body is not a valid gateway registration";
pub const EDGE_UNSUPPORTED: &str =
    "Cloudflare edge gateways are registered with the CLI: openshell gateway add https://<host>";
pub const SCHEME_MISMATCH_HTTP: &str = "plaintext gateways need an http:// endpoint";
pub const SCHEME_MISMATCH_HTTPS: &str = "mTLS and OIDC gateways need an https:// endpoint";
pub const NO_TLS: &str = "mTLS certificates were not found. Start the gateway package so it provisions client TLS \
                          material, then try again";
pub const ROLLBACK_INCOMPLETE: &str = "the gateway was not added, and undoing the failed add did not fully succeed: files may have been left behind in the gateway's directory in the OpenShell CLI configuration";
pub const UNREACHABLE: &str = "the gateway did not answer a health check; it was added anyway. Check that it is running and the endpoint is correct";

/// How the gateway authenticates clients. Any other `mode` is refused.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AddMode {
    Plaintext,
    Mtls,
    Oidc {
        issuer: String,
        #[serde(default)]
        client_id: Option<String>,
        #[serde(default)]
        audience: Option<String>,
        #[serde(default)]
        scopes: Option<String>,
    },
}

const MODES: [&str; 3] = ["plaintext", "mtls", "oidc"];

fn yes() -> bool {
    true
}

/// The body of `POST /api/gateways`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AddRequest {
    pub endpoint: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(flatten)]
    pub mode: AddMode,
    #[serde(default = "yes")]
    pub set_default: bool,
}

/// The result of an add.
#[derive(Debug, Serialize)]
pub struct Added {
    pub gateway: Gateway,
    pub reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_override: Option<String>,
}

/// A registration that passed every rule; nothing has touched the disk yet.
#[derive(Debug, Clone)]
pub struct Validated {
    pub name: String,
    pub endpoint: Endpoint,
    pub meta: CliMetadata,
}

/// What the audit log records of an add: the auth mode and the canonical
/// endpoint, never the OIDC settings.
pub fn audit_target(v: &Validated) -> std::collections::BTreeMap<String, String> {
    [
        ("auth_mode".to_owned(), v.meta.auth_mode.clone().unwrap_or_default()),
        ("endpoint".to_owned(), v.endpoint.canonical.clone()),
    ]
    .into()
}

/// Parses the add body. Serde's messages can quote input, so every error is a
/// fixed text: [`EDGE_UNSUPPORTED`] for an unknown `mode`, else [`INVALID_BODY`].
pub fn parse_add_request(body: &[u8]) -> Result<AddRequest, ApiError> {
    let invalid = || ApiError::bad_request(INVALID_BODY);
    let value: serde_json::Value = serde_json::from_slice(body).map_err(|_| invalid())?;
    if let Some(mode) = value.get("mode").and_then(serde_json::Value::as_str)
        && !MODES.contains(&mode)
    {
        return Err(ApiError::bad_request(EDGE_UNSUPPORTED));
    }
    serde_json::from_value(value).map_err(|_| invalid())
}

/// Checks a registration as `openshell gateway add` would, before any I/O.
pub fn validate(req: AddRequest) -> Result<Validated, ApiError> {
    let ep = endpoint::normalize_endpoint(&req.endpoint)?;
    match (&req.mode, ep.scheme) {
        (AddMode::Plaintext, Scheme::Https) => return Err(ApiError::bad_request(SCHEME_MISMATCH_HTTP)),
        (AddMode::Mtls | AddMode::Oidc { .. }, Scheme::Http) => {
            return Err(ApiError::bad_request(SCHEME_MISMATCH_HTTPS));
        }
        _ => {}
    }
    let name = match req.name.as_deref().filter(|n| !n.is_empty()) {
        Some(n) => {
            endpoint::check_name(n)?;
            n.to_owned()
        }
        None => endpoint::derive_name(&ep)?,
    };
    let meta = match req.mode {
        AddMode::Plaintext => cli_metadata::plaintext(&name, &ep),
        AddMode::Mtls => cli_metadata::mtls_local(&name, &ep),
        AddMode::Oidc { issuer, client_id, audience, scopes } => {
            let present = |v: Option<String>| v.filter(|s| !s.is_empty());
            let (client_id, audience, scopes) = (present(client_id), present(audience), present(scopes));
            for (v, spaces) in [(&client_id, false), (&audience, false), (&scopes, true)] {
                if let Some(v) = v {
                    endpoint::check_oidc_text(v, spaces)?;
                }
            }
            let o = OidcFields {
                issuer: endpoint::check_issuer(&issuer)?,
                client_id: client_id.unwrap_or_else(|| DEFAULT_OIDC_CLIENT_ID.to_owned()),
                audience,
                scopes,
            };
            cli_metadata::oidc(&name, &ep, &o)
        }
    };
    Ok(Validated { name, endpoint: ep, meta })
}

/// Registers a validated gateway; see the module docs. The reachability probe
/// runs after the registry lock is released; failing it is only a warning.
pub async fn add(
    gws: &Gateways,
    w: &RegistryWriter,
    tls_dirs: &[PathBuf],
    v: Validated,
    set_default: bool,
) -> Result<Added, ApiError> {
    let name = v.name.clone();
    let result = {
        let txn = w.transaction_exclusive(&name).await;
        let r = register(w, &txn, gws.registry().dir(), tls_dirs, &v, set_default);
        gws.forget(&name);
        r
    };
    result?;
    let gateway = gws.registry().get(&name)?;
    let reachable = probe(&gateway).await;
    Ok(Added {
        gateway,
        reachable,
        warning: (!reachable).then_some(UNREACHABLE),
        env_override: if set_default { override_notice(env_override(), &name) } else { None },
    })
}

const MTLS_FILES: [GatewayFile; 3] = [GatewayFile::MtlsCa, GatewayFile::MtlsCert, GatewayFile::MtlsKey];

/// Steps 1 to 6 of an add, under the exclusive transaction. On a failure
/// after the gateway directory exists, rolls back: a fresh entry (its
/// directory did not exist before) is removed entirely, which also clears a stale
/// `active_gateway` naming it; otherwise the written files are restored or
/// removed and `metadata.json` is removed. A rollback that fails partly is
/// reported as [`ROLLBACK_INCOMPLETE`]; the cause is then only logged.
fn register(
    w: &RegistryWriter,
    txn: &RegistryTxn,
    root: &std::path::Path,
    tls_dirs: &[PathBuf],
    v: &Validated,
    set_default: bool,
) -> Result<(), ApiError> {
    if !w.is_writable() {
        return Err(RegistryWriteError::NotWritable.into());
    }
    let gw_dir = root.join("gateways").join(&v.name);
    // Only a directory this add creates is removed whole on rollback.
    let fresh = std::fs::symlink_metadata(&gw_dir).is_err();
    txn.create_gateway()?;
    let mut written = Vec::new();
    let result = write_files(txn, &gw_dir, tls_dirs, v, set_default, &mut written);
    let Err(cause) = result else { return Ok(()) };
    let failed = roll_back(txn, fresh, &written);
    if failed.is_empty() {
        return Err(cause);
    }
    tracing::warn!(gateway = %v.name, cause = %cause.message, ?failed, "could not fully undo a failed gateway add");
    Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, ROLLBACK_INCOMPLETE))
}

/// Undoes a failed add, going on past a failed step. Returns the fixed error
/// text of each step that failed. When a fresh directory cannot be removed
/// whole, its files are removed one by one.
fn roll_back(txn: &RegistryTxn, fresh: bool, written: &Written) -> Vec<String> {
    let mut failed = Vec::new();
    if fresh {
        match txn.remove_gateway() {
            Ok(()) => return failed,
            Err(e) => failed.push(e.message),
        }
    }
    let restores = written.iter().rev().map(|(file, previous)| match previous {
        Some(bytes) => txn.write(*file, bytes),
        None => txn.remove(*file),
    });
    let steps = restores.chain(std::iter::once_with(|| txn.remove(GatewayFile::Metadata)));
    failed.extend(steps.filter_map(|r| r.err()).map(|e| e.message));
    failed
}

/// Each written mTLS file with its previous bytes (`None`: it did not exist).
type Written = Vec<(GatewayFile, Option<Vec<u8>>)>;

fn write_files(
    txn: &RegistryTxn,
    gw_dir: &std::path::Path,
    tls_dirs: &[PathBuf],
    v: &Validated,
    set_default: bool,
    written: &mut Written,
) -> Result<(), ApiError> {
    if v.meta.auth_mode.as_deref() == Some("mtls") {
        let bundle = local_tls::find_bundle(tls_dirs).unwrap_or_else(|e| {
            tracing::warn!(kind = ?e.kind(), "could not read the local TLS bundle");
            None
        });
        match bundle {
            Some(b) => {
                for (file, bytes) in MTLS_FILES.into_iter().zip([&b.ca, &b.cert, &b.key]) {
                    let previous = if txn.exists(file) {
                        Some(
                            std::fs::read(gw_dir.join(file.relative_path()))
                                .map_err(|_| ApiError::from(RegistryWriteError::Io))?,
                        )
                    } else {
                        None
                    };
                    txn.write(file, bytes)?;
                    written.push((file, previous));
                }
            }
            None if MTLS_FILES.iter().all(|f| txn.exists(*f)) => {}
            None => return Err(ApiError::bad_request(NO_TLS)),
        }
    }
    txn.write(GatewayFile::Metadata, &cli_metadata::to_bytes(&v.meta))?;
    if set_default {
        txn.write_active(Some(&v.name))?;
    }
    Ok(())
}

/// Removes a registration (`openshell gateway remove`): cancels a pending
/// browser login for it, then deletes what the CLI deletes: the metadata, the
/// stored tokens, and `active_gateway` when it names it. `mtls/` stays.
pub async fn remove(gws: &Gateways, w: &RegistryWriter, flows: &oauth::Flows, name: &str) -> Result<(), ApiError> {
    endpoint::check_name(name)?;
    // Same order as logout (PR 12): cancel, then the transaction.
    flows.cancel_key(&format!("gateway-login:{name}"));
    let txn = w.transaction_exclusive(name).await;
    if !w.is_writable() {
        return Err(RegistryWriteError::NotWritable.into());
    }
    // `exists` is false through a link; report the link, not "not registered".
    let dir = gws.registry().dir().join("gateways").join(name);
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(RegistryWriteError::Symlink.into());
    }
    // The CLI's rule: an entry is a gateway with metadata (parseable or not).
    if !txn.exists(GatewayFile::Metadata) {
        return Err(RegistryWriteError::NotFound.into());
    }
    let result = txn.unregister_gateway();
    gws.forget(name);
    drop(txn);
    result
}

/// Makes `name` the CLI's active gateway (`openshell gateway select`).
/// Returns the `OPENSHELL_GATEWAY` value when it overrides this choice.
pub async fn set_default(gws: &Gateways, w: &RegistryWriter, name: &str) -> Result<Option<String>, ApiError> {
    endpoint::check_name(name)?;
    let txn = w.transaction_exclusive(name).await;
    if !w.is_writable() {
        return Err(RegistryWriteError::NotWritable.into());
    }
    // The CLI selects only a gateway whose metadata loads.
    gws.registry().get(name)?;
    txn.write_active(Some(name))?;
    gws.forget(name);
    Ok(override_notice(env_override(), name))
}

/// The `OPENSHELL_GATEWAY` value when it names a gateway other than `name`:
/// the CLI then ignores the default just written.
fn override_notice(env: Option<String>, name: &str) -> Option<String> {
    env.filter(|v| v != name)
}

/// The reachability probe's deadline (one `Health` call).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// True when the gateway answers one `Health` call within [`PROBE_TIMEOUT`],
/// over a fresh client (never the cached one). For OIDC, a refusal for want of
/// a token also proves the gateway is there.
pub async fn probe(gw: &Gateway) -> bool {
    let target = probe_target(gw);
    let Ok(client) = GatewayClient::connect(&target) else {
        return false;
    };
    let Ok(method) = reflect::method("Health") else {
        return false;
    };
    let request = DynamicMessage::new(method.input());
    match client.unary(&method, request, PROBE_TIMEOUT).await {
        Ok(_) => true,
        Err(s) => gw.auth_mode == AuthMode::Oidc && matches!(s.code(), Code::Unauthenticated | Code::PermissionDenied),
    }
}

/// OIDC gateways are probed without a bearer token (none exists yet): TLS
/// with the native roots, as plaintext mode over `https://` gives.
fn probe_target(gw: &Gateway) -> Gateway {
    let mut target = gw.clone();
    if target.auth_mode == AuthMode::Oidc {
        target.auth_mode = AuthMode::Plaintext;
    }
    target
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::gateway::{Registry, registry_write::REMOVE_INCOMPLETE};

    struct Reg {
        tmp: tempfile::TempDir,
        gws: Gateways,
        w: RegistryWriter,
    }

    fn reg() -> Reg {
        let tmp = tempfile::tempdir().unwrap();
        let gws = Gateways::new(Registry::new(tmp.path()), Duration::from_secs(2));
        let w = RegistryWriter::new(tmp.path().to_path_buf());
        Reg { tmp, gws, w }
    }

    impl Reg {
        fn gw(&self, name: &str) -> PathBuf {
            self.tmp.path().join("gateways").join(name)
        }
        fn active(&self) -> Option<String> {
            fs::read_to_string(self.tmp.path().join("active_gateway")).ok()
        }
        /// Makes `active_gateway` a directory, so writing it fails after the
        /// gateway files are written.
        fn break_active(&self) {
            fs::create_dir_all(self.tmp.path().join("active_gateway")).unwrap();
        }
    }

    fn req(v: serde_json::Value) -> AddRequest {
        parse_add_request(v.to_string().as_bytes()).unwrap()
    }

    fn validated(v: serde_json::Value) -> Validated {
        validate(req(v)).unwrap()
    }

    fn local_bundle(dir: &std::path::Path, key: Option<&[u8]>) {
        fs::create_dir_all(dir.join("client")).unwrap();
        fs::write(dir.join("ca.crt"), b"fake-local-ca").unwrap();
        fs::write(dir.join("client/tls.crt"), b"fake-local-cert").unwrap();
        if let Some(k) = key {
            fs::write(dir.join("client/tls.key"), k).unwrap();
        }
    }

    fn existing_mtls(r: &Reg, name: &str) {
        let m = r.gw(name).join("mtls");
        fs::create_dir_all(&m).unwrap();
        for f in ["ca.crt", "tls.crt", "tls.key"] {
            fs::write(m.join(f), format!("fake-existing-{f}")).unwrap();
        }
    }

    fn assert_existing_mtls(r: &Reg, name: &str) {
        for f in ["ca.crt", "tls.crt", "tls.key"] {
            assert_eq!(fs::read_to_string(r.gw(name).join("mtls").join(f)).unwrap(), format!("fake-existing-{f}"));
        }
    }

    #[tokio::test]
    async fn plaintext_add_writes_metadata_and_active() {
        let r = reg();
        let v = validated(json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1"}));
        let added = add(&r.gws, &r.w, &[], v, true).await.unwrap();
        assert_eq!(added.gateway.name, "openshell");
        assert_eq!(added.gateway.auth_mode, AuthMode::Plaintext);
        let meta = fs::read(r.gw("openshell").join("metadata.json")).unwrap();
        let ep = endpoint::normalize_endpoint("http://127.0.0.1:1").unwrap();
        assert_eq!(meta, cli_metadata::to_bytes(&cli_metadata::plaintext("openshell", &ep)));
        assert_eq!(r.active().as_deref(), Some("openshell"));
        assert!(!added.reachable);
        assert_eq!(added.warning, Some(UNREACHABLE));
        assert!(!r.gws.is_cached("openshell"));
    }

    #[tokio::test]
    async fn set_default_false_leaves_active_alone() {
        let r = reg();
        fs::write(r.tmp.path().join("active_gateway"), "other").unwrap();
        let v = validated(json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "dev"}));
        add(&r.gws, &r.w, &[], v, false).await.unwrap();
        assert_eq!(r.active().as_deref(), Some("other"));
        assert!(r.gw("dev").join("metadata.json").is_file());
    }

    #[tokio::test]
    async fn existing_entry_is_a_conflict() {
        let r = reg();
        fs::create_dir_all(r.gw("dev")).unwrap();
        fs::write(r.gw("dev").join("metadata.json"), "{\"keep\":1}").unwrap();
        let v = validated(json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "dev"}));
        let e = add(&r.gws, &r.w, &[], v, true).await.unwrap_err();
        assert_eq!(e.status, StatusCode::CONFLICT);
        assert_eq!(e.message, RegistryWriteError::Exists.text());
        assert_eq!(fs::read_to_string(r.gw("dev").join("metadata.json")).unwrap(), "{\"keep\":1}");
        assert_eq!(r.active(), None);
    }

    #[tokio::test]
    async fn mtls_imports_the_local_bundle_with_key_mode_0600() {
        let r = reg();
        let local = r.tmp.path().join("local-tls");
        local_bundle(&local, Some(b"fake-local-key"));
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        let added = add(&r.gws, &r.w, &[local], v, true).await.unwrap();
        assert_eq!(added.gateway.auth_mode, AuthMode::Mtls);
        let m = r.gw("openshell").join("mtls");
        assert_eq!(fs::read(m.join("ca.crt")).unwrap(), b"fake-local-ca");
        assert_eq!(fs::read(m.join("tls.crt")).unwrap(), b"fake-local-cert");
        assert_eq!(fs::read(m.join("tls.key")).unwrap(), b"fake-local-key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(m.join("tls.key")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn mtls_uses_certs_already_present() {
        let r = reg();
        existing_mtls(&r, "openshell");
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        add(&r.gws, &r.w, &[r.tmp.path().join("no-local-tls")], v, true).await.unwrap();
        assert_existing_mtls(&r, "openshell");
        assert!(r.gw("openshell").join("metadata.json").is_file());
    }

    #[tokio::test]
    async fn missing_key_rolls_back_and_leaves_no_entry() {
        let r = reg();
        let local = r.tmp.path().join("local-tls");
        local_bundle(&local, None);
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        let e = add(&r.gws, &r.w, &[local], v, true).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::BAD_REQUEST, NO_TLS));
        assert!(!r.gw("openshell").exists());
        assert_eq!(r.active(), None);
    }

    #[tokio::test]
    async fn failed_metadata_write_rolls_back_imported_certs() {
        let r = reg();
        let local = r.tmp.path().join("local-tls");
        local_bundle(&local, Some(b"fake-local-key"));
        r.break_active();
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        let e = add(&r.gws, &r.w, &[local], v, true).await.unwrap_err();
        assert_eq!(e.message, RegistryWriteError::Io.text());
        assert!(!r.gw("openshell").exists(), "a fresh entry is removed entirely");
    }

    #[tokio::test]
    async fn existing_mtls_dir_is_kept_on_rollback() {
        // Without a local bundle: the existing files are used, then kept.
        let r = reg();
        existing_mtls(&r, "openshell");
        r.break_active();
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        add(&r.gws, &r.w, &[], v, true).await.unwrap_err();
        assert_existing_mtls(&r, "openshell");
        assert!(!r.gw("openshell").join("metadata.json").exists());

        // With a local bundle: it overwrote the existing files, which are restored.
        let r = reg();
        existing_mtls(&r, "openshell");
        let local = r.tmp.path().join("local-tls");
        local_bundle(&local, Some(b"fake-local-key"));
        r.break_active();
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        add(&r.gws, &r.w, &[local], v, true).await.unwrap_err();
        assert_existing_mtls(&r, "openshell");
        assert!(!r.gw("openshell").join("metadata.json").exists());
    }

    #[tokio::test]
    async fn rollback_keeps_a_directory_it_did_not_create() {
        // A directory holding only files the WebUI does not know (the CLI's last sandbox).
        let r = reg();
        fs::create_dir_all(r.gw("openshell")).unwrap();
        fs::write(r.gw("openshell").join("last_sandbox"), "default/sb-1").unwrap();
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        let e = add(&r.gws, &r.w, &[], v, true).await.unwrap_err();
        assert_eq!(e.message, NO_TLS);
        assert_eq!(fs::read_to_string(r.gw("openshell").join("last_sandbox")).unwrap(), "default/sb-1");
        assert!(!r.gw("openshell").join("metadata.json").exists());
    }

    #[tokio::test]
    async fn rollback_continues_past_a_failed_restore() {
        let r = reg();
        existing_mtls(&r, "openshell");
        fs::write(r.gw("openshell").join("metadata.json"), "{}").unwrap();
        let written: Written = MTLS_FILES
            .into_iter()
            .zip(["ca.crt", "tls.crt", "tls.key"].map(|f| format!("fake-existing-{f}").into()))
            .map(|(f, b)| (f, Some(b)))
            .collect();
        let txn = r.w.transaction_exclusive("openshell").await;
        for f in MTLS_FILES {
            txn.write(f, b"fake-imported").unwrap();
        }
        // The middle step fails: a file cannot be renamed over a directory.
        let cert = r.gw("openshell").join("mtls/tls.crt");
        fs::remove_file(&cert).unwrap();
        fs::create_dir(&cert).unwrap();
        assert_eq!(roll_back(&txn, false, &written), [RegistryWriteError::Io.text()]);
        for f in ["ca.crt", "tls.key"] {
            let text = fs::read_to_string(r.gw("openshell").join("mtls").join(f)).unwrap();
            assert_eq!(text, format!("fake-existing-{f}"));
        }
        assert!(!r.gw("openshell").join("metadata.json").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn incomplete_rollback_is_reported() {
        let r = reg();
        let local = r.tmp.path().join("local-tls");
        local_bundle(&local, Some(b"fake-local-key"));
        // The link refuses both the write of `active_gateway` and the removal
        // of the new directory.
        fs::write(r.tmp.path().join("target"), "other").unwrap();
        std::os::unix::fs::symlink("target", r.tmp.path().join("active_gateway")).unwrap();
        let v = validated(json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1"}));
        let e = add(&r.gws, &r.w, &[local], v, true).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::INTERNAL_SERVER_ERROR, ROLLBACK_INCOMPLETE));
        assert!(r.gws.registry().list().unwrap().is_empty(), "the rest of the rollback still ran");
        for f in MTLS_FILES {
            assert!(!r.gw("openshell").join(f.relative_path()).exists(), "{f:?}");
        }
        assert_eq!(fs::read_to_string(r.tmp.path().join("target")).unwrap(), "other");
    }

    #[tokio::test]
    async fn read_only_registry_is_refused_before_any_write() {
        let tmp = tempfile::tempdir().unwrap();
        let gws = Gateways::new(Registry::new(tmp.path().join("missing")), Duration::from_secs(1));
        let w = RegistryWriter::new(tmp.path().join("missing"));
        let v = validated(json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1"}));
        let e = add(&gws, &w, &[], v, true).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::FORBIDDEN, RegistryWriteError::NotWritable.text()));
        assert!(!tmp.path().join("missing").exists());
    }

    #[test]
    fn validate_rejects_mode_scheme_mismatch_and_unknown_modes() {
        let e = validate(req(json!({"mode": "plaintext", "endpoint": "https://gw.test"}))).unwrap_err();
        assert_eq!(e.message, SCHEME_MISMATCH_HTTP);
        for mode in ["mtls", "oidc"] {
            let e = validate(req(json!({"mode": mode, "endpoint": "http://gw.test", "issuer": "https://idp.test"})))
                .unwrap_err();
            assert_eq!(e.message, SCHEME_MISMATCH_HTTPS, "{mode}");
        }
        for mode in ["cloudflare_jwt", "edge", "MTLS"] {
            let e = parse_add_request(json!({"mode": mode, "endpoint": "https://gw.test"}).to_string().as_bytes())
                .unwrap_err();
            assert_eq!((e.status, e.message.as_str()), (StatusCode::BAD_REQUEST, EDGE_UNSUPPORTED), "{mode}");
        }
        for bad in [
            "",
            "[]",
            "{}",
            "not json",
            r#"{"mode":"plaintext"}"#,
            r#"{"endpoint":"http://x"}"#,
            r#"{"mode":"oidc","endpoint":"https://SENTINEL"}"#,
            r#"{"mode":3,"endpoint":"http://x"}"#,
        ] {
            let e = parse_add_request(bad.as_bytes()).unwrap_err();
            assert_eq!(e.message, INVALID_BODY, "{bad}");
        }
        // The derived name, or the given one, checked before any I/O.
        let v = validated(json!({"mode": "plaintext", "endpoint": "http://gw.example.test:8080"}));
        assert_eq!(v.name, "gw.example.test");
        assert!(v.meta.is_remote);
        let e = validate(req(json!({"mode": "plaintext", "endpoint": "http://x", "name": "../evil"}))).unwrap_err();
        assert_eq!(e.message, RegistryWriteError::InvalidName.text());
        let e = validate(req(json!({"mode": "plaintext", "endpoint": "https://u:p@x"}))).unwrap_err();
        assert_eq!(e.message, endpoint::CREDENTIALS_IN_URL);
        // set_default defaults to true.
        assert!(req(json!({"mode": "plaintext", "endpoint": "http://x"})).set_default);
    }

    #[test]
    fn oidc_defaults_client_id() {
        for client_id in [json!(null), json!("")] {
            let v = validated(json!({"mode": "oidc", "endpoint": "https://gw.test", "issuer": "https://idp.test/",
                "client_id": client_id, "audience": "", "scopes": "a b"}));
            assert_eq!(v.meta.oidc_client_id.as_deref(), Some(DEFAULT_OIDC_CLIENT_ID));
            assert_eq!(v.meta.oidc_issuer.as_deref(), Some("https://idp.test"));
            assert_eq!(v.meta.oidc_audience, None);
            assert_eq!(v.meta.oidc_scopes.as_deref(), Some("a b"));
        }
        let e = validate(req(json!({"mode": "oidc", "endpoint": "https://gw.test", "issuer": "http://idp.test"})))
            .unwrap_err();
        assert_eq!(e.message, endpoint::BAD_ISSUER);
        let e = validate(req(json!({"mode": "oidc", "endpoint": "https://gw.test", "issuer": "https://idp.test",
            "client_id": "a b"})))
        .unwrap_err();
        assert_eq!(e.message, endpoint::BAD_OIDC_FIELD);
    }

    async fn registered(r: &Reg, name: &str) {
        let v = validated(json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": name}));
        let txn = r.w.transaction_exclusive(name).await;
        register(&r.w, &txn, r.tmp.path(), &[], &v, false).unwrap();
    }

    fn flows() -> oauth::Flows {
        oauth::Flows::new(None)
    }

    #[tokio::test]
    async fn remove_deletes_the_dir_and_clears_active() {
        let r = reg();
        registered(&r, "gw-1").await;
        fs::write(r.tmp.path().join("active_gateway"), "gw-1").unwrap();
        r.gws.client("gw-1").unwrap();
        remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap();
        assert!(!r.gw("gw-1").exists(), "an empty directory goes too");
        assert_eq!(r.active(), None);
        assert!(!r.gws.is_cached("gw-1"));
    }

    /// The files `openshell gateway remove` deletes besides `metadata.json`.
    const CREDENTIALS: [&str; 4] = ["oidc_token.json", "oidc_login_prompt_required", "edge_token", "cf_token"];

    fn credentials(r: &Reg, name: &str) {
        for f in CREDENTIALS {
            fs::write(r.gw(name).join(f), format!("fake-{f}")).unwrap();
        }
    }

    #[tokio::test]
    async fn remove_deletes_what_the_cli_deletes_and_keeps_the_rest() {
        let r = reg();
        registered(&r, "gw-1").await;
        credentials(&r, "gw-1");
        existing_mtls(&r, "gw-1");
        fs::write(r.gw("gw-1").join("last_sandbox"), "default/sb-1").unwrap();
        fs::write(r.tmp.path().join("active_gateway"), "gw-1").unwrap();
        remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap();
        assert_existing_mtls(&r, "gw-1");
        let mut left: Vec<_> =
            fs::read_dir(r.gw("gw-1")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["last_sandbox", "mtls"]);
        assert_eq!(r.active(), None);
        assert!(r.gws.registry().list().unwrap().is_empty());
    }

    #[tokio::test]
    async fn mtls_readd_after_remove_uses_the_kept_certificates() {
        let r = reg();
        existing_mtls(&r, "gw-1");
        let mtls = json!({"mode": "mtls", "endpoint": "https://127.0.0.1:1", "name": "gw-1"});
        add(&r.gws, &r.w, &[], validated(mtls.clone()), true).await.unwrap();
        remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap();
        // A failed re-add rolls back without touching them.
        r.break_active();
        add(&r.gws, &r.w, &[], validated(mtls.clone()), true).await.unwrap_err();
        assert_existing_mtls(&r, "gw-1");
        assert!(r.gws.registry().list().unwrap().is_empty());
        fs::remove_dir(r.tmp.path().join("active_gateway")).unwrap();
        let added = add(&r.gws, &r.w, &[], validated(mtls), true).await.unwrap();
        assert_eq!(added.gateway.auth_mode, AuthMode::Mtls);
        assert_existing_mtls(&r, "gw-1");
        assert_eq!(r.active().as_deref(), Some("gw-1"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remove_that_cannot_delete_the_metadata_changes_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let r = reg();
        registered(&r, "gw-1").await;
        credentials(&r, "gw-1");
        fs::write(r.tmp.path().join("active_gateway"), "gw-1").unwrap();
        let set = |mode| fs::set_permissions(r.gw("gw-1"), fs::Permissions::from_mode(mode)).unwrap();
        set(0o555);
        if fs::write(r.gw("gw-1").join(".root-probe"), b"x").is_ok() {
            eprintln!("skipped: running with permission overrides (root)");
            return;
        }
        let e = remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap_err();
        set(0o755);
        assert_eq!(e.message, RegistryWriteError::Io.text());
        assert_eq!(r.active().as_deref(), Some("gw-1"));
        for f in CREDENTIALS {
            assert!(r.gw("gw-1").join(f).is_file(), "{f}");
        }
        assert_eq!(r.gws.registry().list().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unregister_deletes_the_metadata_first() {
        let r = reg();
        // A directory in its place: only the metadata cannot be deleted.
        fs::create_dir_all(r.gw("gw-1").join("metadata.json")).unwrap();
        credentials(&r, "gw-1");
        fs::write(r.tmp.path().join("active_gateway"), "gw-1").unwrap();
        let txn = r.w.transaction_exclusive("gw-1").await;
        assert_eq!(txn.unregister_gateway().unwrap_err().message, RegistryWriteError::Io.text());
        assert_eq!(r.active().as_deref(), Some("gw-1"));
        for f in CREDENTIALS {
            assert!(r.gw("gw-1").join(f).is_file(), "{f}");
        }
    }

    #[tokio::test]
    async fn remove_that_cannot_delete_a_token_says_so_and_deletes_the_rest() {
        let r = reg();
        registered(&r, "gw-1").await;
        credentials(&r, "gw-1");
        fs::write(r.tmp.path().join("active_gateway"), "gw-1").unwrap();
        // A directory in the token's place cannot be unlinked as a file.
        let token = r.gw("gw-1").join("oidc_token.json");
        fs::remove_file(&token).unwrap();
        fs::create_dir(&token).unwrap();
        let e = remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::INTERNAL_SERVER_ERROR, REMOVE_INCOMPLETE));
        assert!(r.gws.registry().list().unwrap().is_empty(), "no longer listed");
        assert_eq!(r.active(), None);
        for f in ["metadata.json", "oidc_login_prompt_required", "edge_token", "cf_token"] {
            assert!(!r.gw("gw-1").join(f).exists(), "{f}");
        }
    }

    #[tokio::test]
    async fn add_refuses_a_name_with_leftover_credentials() {
        for f in CREDENTIALS {
            let r = reg();
            existing_mtls(&r, "gw-1");
            let leftover = r.gw("gw-1").join(f);
            fs::write(&leftover, "fake-leftover").unwrap();
            fs::write(r.tmp.path().join("active_gateway"), "gw-2").unwrap();
            let v = || validated(json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "gw-1"}));
            let e = add(&r.gws, &r.w, &[], v(), true).await.unwrap_err();
            let want = RegistryWriteError::LeftoverCredentials;
            assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, want.text()), "{f}");
            assert!(!r.gw("gw-1").join("metadata.json").exists(), "{f}");
            assert_eq!(fs::read_to_string(&leftover).unwrap(), "fake-leftover");
            assert_eq!(r.active().as_deref(), Some("gw-2"));
            assert_existing_mtls(&r, "gw-1");

            fs::remove_file(&leftover).unwrap();
            add(&r.gws, &r.w, &[], v(), true).await.unwrap();
            assert!(r.gw("gw-1").join("metadata.json").is_file(), "{f}");
            assert_existing_mtls(&r, "gw-1");
        }
    }

    #[tokio::test]
    async fn readd_after_an_incomplete_remove_is_refused() {
        let r = reg();
        registered(&r, "gw-1").await;
        let token = r.gw("gw-1").join("oidc_token.json");
        fs::create_dir(&token).unwrap();
        assert_eq!(remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap_err().message, REMOVE_INCOMPLETE);
        let v = validated(json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "gw-1"}));
        let e = add(&r.gws, &r.w, &[], v, false).await.unwrap_err();
        assert_eq!(e.message, RegistryWriteError::LeftoverCredentials.text());
        assert!(r.gws.registry().list().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remove_refuses_a_symlinked_file_before_deleting_anything() {
        for link in ["edge_token", "oidc_token.json", "../../active_gateway"] {
            let r = reg();
            registered(&r, "gw-1").await;
            let target = r.tmp.path().join("target");
            fs::write(&target, "gw-1").unwrap();
            std::os::unix::fs::symlink(&target, r.gw("gw-1").join(link)).unwrap();
            let e = remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap_err();
            assert_eq!(e.message, RegistryWriteError::Symlink.text(), "{link}");
            assert!(r.gw("gw-1").join("metadata.json").is_file(), "{link}");
            assert!(target.is_file());
        }
    }

    #[tokio::test]
    async fn remove_keeps_active_when_it_names_another_gateway() {
        let r = reg();
        registered(&r, "gw-1").await;
        fs::write(r.tmp.path().join("active_gateway"), "gw-2").unwrap();
        remove(&r.gws, &r.w, &flows(), "gw-1").await.unwrap();
        assert_eq!(r.active().as_deref(), Some("gw-2"));
    }

    #[tokio::test]
    async fn remove_unknown_is_not_found() {
        let r = reg();
        let e = remove(&r.gws, &r.w, &flows(), "nope").await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::NOT_FOUND, RegistryWriteError::NotFound.text()));
        // A directory holding only mtls/ is not an entry.
        existing_mtls(&r, "half");
        let e = remove(&r.gws, &r.w, &flows(), "half").await.unwrap_err();
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        assert_existing_mtls(&r, "half");
        let e = remove(&r.gws, &r.w, &flows(), "..").await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::BAD_REQUEST, RegistryWriteError::InvalidName.text()));
    }

    #[tokio::test]
    async fn remove_waits_for_a_held_transaction() {
        let r = reg();
        registered(&r, "gw-1").await;
        let held = r.w.transaction("gw-1").await;
        let (gws, w) = (r.gws.clone(), r.w.clone());
        let task = tokio::spawn(async move { remove(&gws, &w, &flows(), "gw-1").await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!task.is_finished());
        assert!(r.gw("gw-1").exists());
        drop(held);
        task.await.unwrap().unwrap();
        assert!(!r.gw("gw-1").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remove_refuses_a_symlinked_gateway_dir() {
        let r = reg();
        let elsewhere = r.tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("metadata.json"), r#"{"name":"x","gateway_endpoint":"http://127.0.0.1:1"}"#).unwrap();
        fs::create_dir_all(r.tmp.path().join("gateways")).unwrap();
        std::os::unix::fs::symlink("../elsewhere", r.gw("x")).unwrap();
        let e = remove(&r.gws, &r.w, &flows(), "x").await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, RegistryWriteError::Symlink.text()));
        assert!(elsewhere.join("metadata.json").is_file());
    }

    #[tokio::test]
    async fn set_default_writes_active_gateway() {
        let r = reg();
        registered(&r, "gw-1").await;
        set_default(&r.gws, &r.w, "gw-1").await.unwrap();
        assert_eq!(r.active().unwrap().trim(), "gw-1");
    }

    #[tokio::test]
    async fn set_default_unknown_is_not_found() {
        let r = reg();
        let e = set_default(&r.gws, &r.w, "nope").await.unwrap_err();
        assert_eq!(e.status, StatusCode::NOT_FOUND);
        assert_eq!(r.active(), None);
        let e = set_default(&r.gws, &r.w, "../x").await.unwrap_err();
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn env_override_notice_only_for_another_gateway() {
        assert_eq!(override_notice(None, "a"), None);
        assert_eq!(override_notice(Some("a".into()), "a"), None);
        assert_eq!(override_notice(Some("b".into()), "a").as_deref(), Some("b"));
    }
}
