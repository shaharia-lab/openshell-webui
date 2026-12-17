//! Provider OAuth authorization: the WebUI's `openshell provider refresh
//! authorize` (CLI `commands/provider.rs`, `oauth_refresh_target`).
//!
//! The backend checks the provider's profile credential like the CLI, runs the
//! browser sign-in through [`crate::oauth::Flows`], saves the refresh token as
//! refresh material and rotates the credential once. The refresh token exists
//! only inside the completion handler: it never reaches a response, a log line
//! or an audit record.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    audit::{AuditLog, Entry},
    error::ApiError,
    oauth::{self, FlowError, FlowSpec, StartedFlow, Tokens},
    proto::api::{
        ConfigureProviderRefreshRequest, ListProviderProfilesResponse, ProviderCredentialRefreshStrategy,
        ProviderProfile, ProviderProfileCredential, ProviderResponse, RotateProviderCredentialRequest,
        RotateProviderCredentialResponse,
    },
    reflect,
    sensitive::{self, text},
    state::AppState,
    validate,
    workspace::Workspace,
};

/// The audit method of the start and outcome entries.
pub const AUDIT_METHOD: &str = "ProviderOAuthAuthorize";

/// The start request's body.
#[derive(Deserialize)]
pub struct AuthorizeInput {
    pub credential_key: String,
    pub issuer: String,
    pub client_id: String,
}

/// The start response: the flow, and the key this flow configures and rotates.
/// The browser acts on that key and never resolves it again itself.
#[derive(Debug, Serialize)]
pub struct StartedAuthorization {
    #[serde(flatten)]
    pub flow: StartedFlow,
    pub credential_key: String,
}

/// What an authorization was started against. Completion captures it again
/// and writes nothing unless it is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub gw: String,
    pub ws: Workspace,
    pub provider: String,
    /// The gateway's stable object id: a provider deleted and created again
    /// under the same name gets a new one. (`resource_version` is not
    /// compared: the gateway's own refresh loop updates it.)
    pub provider_id: String,
    pub provider_type: String,
    pub profile_workspace: String,
    pub profile_id: String,
    pub profile_scope: String,
    /// The credential key as the user gave it.
    pub input_key: String,
    pub target: Target,
    /// The gateway registration's identity (`RegistryWriter::fingerprint`).
    pub fingerprint: Option<String>,
}

/// Reads the provider and its profile, resolves the credential and takes the
/// gateway fingerprint.
pub async fn capture(
    s: &AppState,
    gw: &str,
    ws: &Workspace,
    provider: &str,
    input_key: &str,
) -> Result<Snapshot, ApiError> {
    let res =
        s.gateways.call_json(gw, "GetProvider", json!({"name": provider, "workspace_scope": ws.selector()})).await?;
    let p = reflect::from_dynamic::<ProviderResponse>(&res)?
        .provider
        .ok_or_else(|| ApiError::internal("unexpected gateway response"))?;
    let meta = p.metadata.unwrap_or_default();
    let own_ws = if meta.workspace.is_empty() { "default".to_owned() } else { meta.workspace.clone() };
    let list = s
        .gateways
        .list_all(gw, "ListProviderProfiles", json!({"workspace_scope": {"workspace": own_ws}}), "profiles")
        .await?;
    let profiles = reflect::from_dynamic::<ListProviderProfilesResponse>(&list)?.profiles;
    let profile = resolve_profile(Some(&profiles), &p.r#type, &p.profile_workspace, &own_ws).ok_or_else(|| {
        ApiError::bad_request(if p.profile_workspace.is_empty() {
            format!("no visible platform or static profile for '{}'", p.r#type)
        } else {
            format!(
                "provider profile '{}' not found; import a matching profile before using this provider type",
                p.r#type
            )
        })
    })?;
    let target = refresh_target(profile, input_key)?;
    Ok(Snapshot {
        gw: gw.to_owned(),
        ws: ws.clone(),
        provider: provider.to_owned(),
        provider_id: meta.id,
        provider_type: p.r#type.clone(),
        profile_workspace: p.profile_workspace.clone(),
        profile_id: profile.id.clone(),
        profile_scope: profile.scope.clone(),
        input_key: input_key.to_owned(),
        target,
        fingerprint: s.registry_writer.fingerprint(gw),
    })
}

/// One active authorization per credential: the flow key and the
/// per-credential lock key.
pub fn flow_key(snap: &Snapshot) -> String {
    format!("provider-oauth:{}:{}:{}:{}", snap.gw, snap.ws.label(), snap.provider, snap.target.credential_key)
}

/// Starts a browser authorization after the CLI's checks. Every outcome after
/// the read-only check is audited (`step: "start"`).
pub async fn start(
    s: &AppState,
    gw: &str,
    ws: Workspace,
    provider: &str,
    input: AuthorizeInput,
) -> Result<StartedAuthorization, ApiError> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let outcome = OutcomeAudit {
        audit: s.audit.clone(),
        gw: gw.to_owned(),
        ws: ws.clone(),
        provider: provider.to_owned(),
        credential_key: input.credential_key.clone(),
    };
    let result = start_checked(s, gw, &ws, provider, input, outcome.clone()).await;
    outcome.write("start", result.as_ref().map(|_| ()));
    result
}

async fn start_checked(
    s: &AppState,
    gw: &str,
    ws: &Workspace,
    provider: &str,
    input: AuthorizeInput,
    outcome: OutcomeAudit,
) -> Result<StartedAuthorization, ApiError> {
    if *ws == Workspace::All {
        return Err(ApiError::bad_request("pick one workspace: provider refresh is per workspace"));
    }
    if !validate::is_name(provider) {
        return Err(ApiError::bad_request("invalid name"));
    }
    if s.oauth.redirect_uri().is_none() {
        return Err(ApiError::bad_request("browser sign-in needs the WebUI on a loopback address"));
    }
    let client_id = input.client_id.trim().to_owned();
    if client_id.is_empty() {
        return Err(ApiError::bad_request("client id is required"));
    }
    let issuer = input.issuer.trim();
    token_endpoint(issuer, "issuer")?;
    let input_key = input.credential_key.trim();
    if input_key.is_empty() {
        return Err(ApiError::bad_request("credential is required"));
    }
    let snap = capture(s, gw, ws, provider, input_key).await?;

    let discovery = oauth::discover(s.oauth.http(), issuer).await?.without_authorization_query();
    token_endpoint(discovery.authorization_endpoint.as_str(), "authorization endpoint")?;
    if token_endpoint(discovery.token_endpoint.as_str(), "discovered token endpoint")? != snap.target.token_url {
        return Err(ApiError::bad_request(
            "the issuer's discovered token endpoint does not match the profile refresh token URL",
        ));
    }
    let key = flow_key(&snap);
    let scopes = snap.target.scopes.clone();
    let credential_key = snap.target.credential_key.clone();
    let completion = Completion::new(s, snap, client_id.clone());
    let flow = s.oauth.start(FlowSpec {
        discovery,
        client_id,
        scopes,
        extra_params: vec![],
        key: Some(key),
        on_tokens: Box::new(move |t| Box::pin(completion.run(t))),
        on_failure: Some(Box::new(move |text| outcome.failed(text))),
    })?;
    Ok(StartedAuthorization { flow, credential_key })
}

/// Writes the authorization's own audit entries. Targets are only
/// `provider`, `credential_key` (as the user gave it) and `step`.
#[derive(Clone)]
struct OutcomeAudit {
    audit: AuditLog,
    gw: String,
    ws: Workspace,
    provider: String,
    credential_key: String,
}

impl OutcomeAudit {
    fn write(&self, step: &str, outcome: Result<(), &ApiError>) {
        let target = BTreeMap::from([
            ("provider".to_owned(), self.provider.clone()),
            ("credential_key".to_owned(), self.credential_key.clone()),
            ("step".to_owned(), step.to_owned()),
        ]);
        self.audit.record(&Entry::with_target(&self.gw, self.ws.label(), AUDIT_METHOD, target, outcome));
    }

    /// The `step: "complete"` entry.
    fn record(&self, outcome: Result<(), &'static str>) {
        let err = outcome.err().map(ApiError::bad_request);
        self.write("complete", err.as_ref().map_or(Ok(()), Err));
    }

    /// The flow's `on_failure` hook: it ended before the completion handler ran.
    fn failed(self, text: &'static str) {
        self.record(Err(text));
    }
}

/// The completion handler `oauth::Flows` runs with the tokens.
#[derive(Clone)]
pub struct Completion {
    state: AppState,
    snapshot: Snapshot,
    client_id: String,
    outcome: OutcomeAudit,
    budget: Duration,
}

/// How long a completion may take before it reports its own result: below
/// the flow's 60 s completion deadline, so that deadline never decides it.
pub const COMPLETION_BUDGET: Duration = Duration::from_secs(50);

impl Completion {
    pub fn new(state: &AppState, snapshot: Snapshot, client_id: String) -> Self {
        let outcome = OutcomeAudit {
            audit: state.audit.clone(),
            gw: snapshot.gw.clone(),
            ws: snapshot.ws.clone(),
            provider: snapshot.provider.clone(),
            credential_key: snapshot.input_key.clone(),
        };
        Self { state: state.clone(), snapshot, client_id, outcome, budget: COMPLETION_BUDGET }
    }

    /// Replaces [`COMPLETION_BUDGET`] (tests).
    #[doc(hidden)]
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// Saves the refresh token as refresh material and rotates once. Writes
    /// nothing unless the start snapshot is unchanged and the flow was not
    /// cancelled. Records the outcome entry; every error is a fixed text.
    pub async fn run(self, tokens: Tokens) -> Result<(), FlowError> {
        let result = self.commit(tokens).await;
        self.outcome.record(result.map_err(|e| e.0));
        result
    }

    async fn commit(&self, tokens: Tokens) -> Result<(), FlowError> {
        let deadline = tokio::time::Instant::now() + self.budget;
        let Some(refresh_token) = tokens.refresh_token.filter(|t| !t.trim().is_empty()) else {
            return Err(FlowError(text("oauthNoRefreshToken")));
        };
        let snap = &self.snapshot;
        let late = || FlowError(oauth::COMPLETION_TIMEOUT_TEXT);
        let guard = tokio::time::timeout_at(deadline, self.state.credential_locks.lock(&flow_key(snap)))
            .await
            .map_err(|_| late())?;
        match tokio::time::timeout_at(
            deadline,
            capture(&self.state, &snap.gw, &snap.ws, &snap.provider, &snap.input_key),
        )
        .await
        {
            Err(_) => return Err(late()),
            Ok(Ok(now)) if now == *snap => {}
            Ok(_) => return Err(FlowError(text("oauthChanged"))),
        }
        // `cancel_key` marked this flow while it was completing.
        if oauth::flow_cancelled() {
            return Err(FlowError(oauth::CANCELLED_TEXT));
        }
        // The writes run in their own task, holding the credential lock: a
        // deadline drops this future, never a write halfway, and every write
        // is audited when it ends.
        let saved = Arc::new(AtomicBool::new(false));
        let writes = tokio::spawn(self.clone().write_all(refresh_token, saved.clone(), guard));
        match tokio::time::timeout_at(deadline, writes).await {
            Ok(Ok(result)) => result,
            Ok(Err(_panicked)) => Err(FlowError(oauth::COMPLETION_FAILED_TEXT)),
            // Not a failed rotation: the write task is still rotating.
            Err(_late) if saved.load(Ordering::SeqCst) => Err(FlowError(text("oauthSavedRotateUnconfirmed"))),
            Err(_late) => Err(FlowError(text("outcomeUncertain"))),
        }
    }

    /// ConfigureProviderRefresh, then RotateProviderCredential; `saved` is set
    /// once the material is stored.
    async fn write_all(
        self,
        refresh_token: String,
        saved: Arc<AtomicBool>,
        _guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<(), FlowError> {
        let snap = &self.snapshot;
        let key = snap.target.credential_key.clone();
        let configure = ConfigureProviderRefreshRequest {
            workspace_scope: Some(snap.ws.selector_proto()),
            provider: snap.provider.clone(),
            credential_key: key.clone(),
            strategy: ProviderCredentialRefreshStrategy::Oauth2RefreshToken as i32,
            material: HashMap::from([
                ("client_id".to_owned(), self.client_id.clone()),
                ("refresh_token".to_owned(), refresh_token),
            ]),
            secret_material_keys: vec!["refresh_token".to_owned()],
            ..Default::default()
        };
        let result = self.write("ConfigureProviderRefresh", reflect::to_dynamic(&configure, CONFIGURE)).await;
        drop(configure);
        let result = result.map_err(|e| sensitive::guard("ConfigureProviderRefresh", e));
        self.audit("ConfigureProviderRefresh", &key, result.as_ref().map(|_| ()));
        if let Err(e) = result {
            return Err(FlowError(sensitive::fixed_text("ConfigureProviderRefresh", &e)));
        }
        saved.store(true, Ordering::SeqCst);

        let rotate = RotateProviderCredentialRequest {
            workspace_scope: Some(snap.ws.selector_proto()),
            provider: snap.provider.clone(),
            credential_key: key.clone(),
            ..Default::default()
        };
        let mut failed = "oauthSavedRotateFailed";
        let refreshed = match self.write("RotateProviderCredential", reflect::to_dynamic(&rotate, ROTATE)).await {
            // Never the gateway's text: the audit gets the generic text for its code.
            Err(e) => {
                if unconfirmed(&e) {
                    failed = "oauthSavedRotateUnconfirmed";
                }
                Err(ApiError { message: sensitive::fixed_text("RotateProviderCredential", &e).to_owned(), ..e })
            }
            Ok(res) => match reflect::from_dynamic::<RotateProviderCredentialResponse>(&res) {
                Ok(RotateProviderCredentialResponse { status: Some(st) })
                    if st.last_error.is_empty() && st.status == "refreshed" =>
                {
                    Ok(())
                }
                // Only an explicit failure is one: a missing or unreadable
                // status, or one like `refresh_in_progress`, is no verdict.
                answer => {
                    let status = answer.ok().and_then(|r| r.status).map(|st| st.status);
                    if !matches!(status.as_deref(), Some("error" | "reauthorization_required")) {
                        failed = "oauthSavedRotateUnconfirmed";
                    }
                    Err(ApiError::bad_request(text(failed)))
                }
            },
        };
        self.audit("RotateProviderCredential", &key, refreshed.as_ref().map(|_| ()));
        refreshed.map_err(|_| FlowError(text(failed)))
    }

    async fn write(
        &self,
        method: &str,
        request: prost_reflect::DynamicMessage,
    ) -> Result<prost_reflect::DynamicMessage, ApiError> {
        let method = reflect::method(method)?;
        self.state.gateways.call(&self.snapshot.gw, &method, request, self.state.write_timeout).await
    }

    /// A gateway write's entry: only `provider` and `credential_key`.
    fn audit(&self, method: &str, key: &str, outcome: Result<(), &ApiError>) {
        let target = BTreeMap::from([
            ("provider".to_owned(), self.snapshot.provider.clone()),
            ("credential_key".to_owned(), key.to_owned()),
        ]);
        let snap = &self.snapshot;
        self.state.audit.record(&Entry::with_target(&snap.gw, snap.ws.label(), method, target, outcome));
    }
}

/// Whether a failed write may still have run, or be running, at the gateway:
/// it timed out, or failed with a code a broken connection also gives.
fn unconfirmed(e: &ApiError) -> bool {
    e.reason.as_deref() == Some("REQUEST_OUTCOME_UNCERTAIN")
        || matches!(
            e.grpc_code,
            Some("DeadlineExceeded" | "Unavailable" | "Canceled" | "Unknown" | "Internal" | "DataLoss")
        )
}

const CONFIGURE: &str = "openshell.v1.ConfigureProviderRefreshRequest";
const ROTATE: &str = "openshell.v1.RotateProviderCredentialRequest";

/// Per-credential async locks, keyed by [`flow_key`]: Configure + Rotate of
/// one credential never interleave with another completion in this process.
#[derive(Clone, Default)]
pub struct CredentialLocks {
    map: Arc<std::sync::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>>,
}

impl CredentialLocks {
    pub async fn lock(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let mutex = {
            let mut map = self.map.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // Forget locks nobody holds or waits for.
            map.retain(|_, w| w.strong_count() > 0);
            match map.get(key).and_then(Weak::upgrade) {
                Some(m) => m,
                None => {
                    let m = Arc::new(tokio::sync::Mutex::new(()));
                    map.insert(key.to_owned(), Arc::downgrade(&m));
                    m
                }
            }
        };
        mutex.lock_owned().await
    }
}

/// The credential a browser authorization configures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The key sent to the gateway: the single env alias, the alias given, or
    /// the credential name for a broker-only subject.
    pub credential_key: String,
    pub scopes: Vec<String>,
    /// The profile's `refresh.token_url`, normalized.
    pub token_url: url::Url,
}

/// Mirrors the CLI's `oauth_refresh_target`: finds the credential `key` names
/// (its name or one of its env vars), requires OAuth2 refresh-token refresh for
/// a public client, and picks the key to configure.
pub fn refresh_target(profile: &ProviderProfile, key: &str) -> Result<Target, ApiError> {
    let resolve = |key: &str| -> Result<&ProviderProfileCredential, ApiError> {
        let mut matches = profile.credentials.iter().filter(|c| c.name == key || c.env_vars.iter().any(|a| a == key));
        let credential = matches.next().ok_or_else(|| {
            ApiError::bad_request(format!("credential '{key}' is missing from profile '{}'", profile.id))
        })?;
        if let Some(other) = matches.next() {
            return Err(ApiError::bad_request(format!(
                "ambiguous credential '{key}' matches both '{}' and '{}' in profile '{}'",
                credential.name, other.name, profile.id
            )));
        }
        Ok(credential)
    };
    let credential = resolve(key)?;
    let refresh = credential
        .refresh
        .as_ref()
        .filter(|r| r.strategy == ProviderCredentialRefreshStrategy::Oauth2RefreshToken as i32)
        .ok_or_else(|| {
            ApiError::bad_request(format!("credential '{key}' must declare oauth2_refresh_token refresh"))
        })?;
    if let Some(m) =
        refresh.material.iter().find(|m| m.required && !matches!(m.name.as_str(), "refresh_token" | "client_id"))
    {
        return Err(ApiError::bad_request(format!(
            "browser authorization for a public client cannot supply required material '{}'",
            m.name
        )));
    }
    let credential_key = if credential.name == key && !credential.env_vars.iter().any(|a| a == key) {
        match credential.env_vars.as_slice() {
            [] => key,
            [alias] => {
                // Configure receives the env key, which can itself name another credential.
                resolve(alias)?;
                alias
            }
            aliases => {
                return Err(ApiError::bad_request(format!(
                    "select a credential environment key: {}",
                    aliases.join(", ")
                )));
            }
        }
    } else {
        key
    };
    let token_url = token_endpoint(&refresh.token_url, "profile refresh token endpoint")?;
    Ok(Target { credential_key: credential_key.to_owned(), scopes: refresh.scopes.clone(), token_url })
}

/// Parses and checks a token endpoint (or issuer) like upstream's
/// `token_endpoint.rs`: trimmed; `https`, or `http` for a loopback host; no
/// user information, query or fragment; no literal caret in the path. The
/// result compares normalized (lowercase scheme and host, no default port).
pub fn token_endpoint(raw: &str, field: &str) -> Result<url::Url, ApiError> {
    parse_endpoint(raw.trim()).map_err(|reason| ApiError::bad_request(format!("OIDC {field} {reason}")))
}

fn parse_endpoint(raw: &str) -> Result<url::Url, &'static str> {
    let parse = |s: &str| url::Url::parse(s).map_err(|_| "must be an absolute URL");
    let url = parse(raw)?;
    if raw.contains('^') && parse(&raw.replace('^', "_"))?.path() != url.path() {
        return Err(
            "contains a literal caret (^) in its path. Confirm the intended destination and reconfigure the URL",
        );
    }
    let Some(host) = url.host_str().filter(|h| !h.is_empty()) else {
        return Err("must include a host");
    };
    match url.scheme() {
        "https" => {}
        "http" if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") => {}
        _ => return Err("must use https, or http for a loopback host"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not include user information");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("must not include a query or fragment");
    }
    Ok(url)
}

/// Whether `id` is a valid profile id: `-`-separated non-empty segments of
/// `[a-z0-9]`.
fn is_profile_id(id: &str) -> bool {
    id.split('-').all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// The provider's profile, by the rule shared with the frontend
/// (`oauth-authorize.ts`) and the gateway. `list` is every profile visible in
/// the provider's own workspace `provider_ws` (`None`: unavailable).
/// - `profile_workspace` empty: a `platform`, then `""` scoped profile;
/// - `profile_workspace` = `provider_ws`: `workspace`, then `platform`, then `""`;
/// - anything else: none.
pub fn resolve_profile<'a>(
    list: Option<&'a [ProviderProfile]>,
    provider_type: &str,
    profile_workspace: &str,
    provider_ws: &str,
) -> Option<&'a ProviderProfile> {
    let list = list?;
    let id = provider_type.trim().to_ascii_lowercase();
    if !is_profile_id(&id) {
        return None;
    }
    let order: &[&str] = match profile_workspace {
        "" => &["platform", ""],
        pw if pw == provider_ws => &["workspace", "platform", ""],
        _ => return None,
    };
    let candidates: Vec<&ProviderProfile> = list.iter().filter(|p| p.id.trim().to_ascii_lowercase() == id).collect();
    order.iter().find_map(|scope| candidates.iter().find(|p| p.scope == *scope).copied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::api::{
        ProviderCredentialRefresh, ProviderCredentialRefreshMaterial, ProviderCredentialRefreshStrategy,
        ProviderProfile, ProviderProfileCredential,
    };

    fn material(name: &str, required: bool) -> ProviderCredentialRefreshMaterial {
        ProviderCredentialRefreshMaterial { name: name.into(), required, ..Default::default() }
    }

    fn oauth(materials: Vec<ProviderCredentialRefreshMaterial>) -> Option<ProviderCredentialRefresh> {
        Some(ProviderCredentialRefresh {
            strategy: ProviderCredentialRefreshStrategy::Oauth2RefreshToken as i32,
            token_url: "https://sso.example.test/token".into(),
            scopes: vec!["openid".into(), "offline_access".into()],
            material: materials,
            ..Default::default()
        })
    }

    fn cred(name: &str, env_vars: &[&str], refresh: Option<ProviderCredentialRefresh>) -> ProviderProfileCredential {
        ProviderProfileCredential {
            name: name.into(),
            env_vars: env_vars.iter().map(|s| (*s).to_owned()).collect(),
            refresh,
            ..Default::default()
        }
    }

    fn profile(credentials: Vec<ProviderProfileCredential>) -> ProviderProfile {
        ProviderProfile { id: "corp-sso".into(), credentials, ..Default::default() }
    }

    fn key(p: &ProviderProfile, k: &str) -> Result<String, String> {
        refresh_target(p, k).map(|t| t.credential_key).map_err(|e| e.message)
    }

    #[tokio::test]
    async fn credential_locks_serialize_one_key_only() {
        let locks = CredentialLocks::default();
        let first = locks.lock("k").await;
        let mut second = Box::pin(locks.lock("k"));
        assert!(futures::poll!(second.as_mut()).is_pending(), "a second lock on k waits");
        let other = tokio::time::timeout(std::time::Duration::from_secs(1), locks.lock("j")).await;
        assert!(other.is_ok(), "another key does not wait");
        drop(first);
        tokio::time::timeout(std::time::Duration::from_secs(1), second).await.expect("k is free again");
    }

    #[test]
    fn target_resolves_name_to_its_single_env_alias() {
        let p = profile(vec![cred("access_token", &["SSO_TOKEN"], oauth(vec![]))]);
        let t = refresh_target(&p, "access_token").unwrap();
        assert_eq!(t.credential_key, "SSO_TOKEN");
        assert_eq!(t.scopes, ["openid", "offline_access"]);
        assert_eq!(t.token_url.as_str(), "https://sso.example.test/token");
    }

    #[test]
    fn target_accepts_an_env_alias() {
        let p = profile(vec![cred("access_token", &["SSO_TOKEN"], oauth(vec![]))]);
        assert_eq!(key(&p, "SSO_TOKEN"), Ok("SSO_TOKEN".into()));
    }

    #[test]
    fn broker_only_credential_sends_its_name() {
        let p = profile(vec![cred("user-token", &[], oauth(vec![]))]);
        assert_eq!(key(&p, "user-token"), Ok("user-token".into()));
    }

    #[test]
    fn several_aliases_ask_to_pick_one() {
        let p = profile(vec![cred("multi", &["A_TOKEN", "B_TOKEN"], oauth(vec![]))]);
        assert_eq!(key(&p, "multi"), Err("select a credential environment key: A_TOKEN, B_TOKEN".into()));
        assert_eq!(key(&p, "B_TOKEN"), Ok("B_TOKEN".into()));
    }

    #[test]
    fn ambiguous_key_is_refused() {
        let p = profile(vec![cred("shared_a", &["SHARED"], oauth(vec![])), cred("SHARED", &[], oauth(vec![]))]);
        assert_eq!(
            key(&p, "SHARED"),
            Err("ambiguous credential 'SHARED' matches both 'shared_a' and 'SHARED' in profile 'corp-sso'".into())
        );
    }

    #[test]
    fn alias_that_matches_another_credential_is_ambiguous() {
        let p = profile(vec![cred("x", &["Y"], oauth(vec![])), cred("Y", &[], None)]);
        assert_eq!(key(&p, "x"), Err("ambiguous credential 'Y' matches both 'x' and 'Y' in profile 'corp-sso'".into()));
    }

    #[test]
    fn missing_and_non_oauth_credentials_are_refused() {
        let client_credentials = Some(ProviderCredentialRefresh {
            strategy: ProviderCredentialRefreshStrategy::Oauth2ClientCredentials as i32,
            ..Default::default()
        });
        let p = profile(vec![cred("static", &[], None), cred("cc", &[], client_credentials)]);
        assert_eq!(key(&p, "nope"), Err("credential 'nope' is missing from profile 'corp-sso'".into()));
        assert_eq!(key(&p, "static"), Err("credential 'static' must declare oauth2_refresh_token refresh".into()));
        assert_eq!(key(&p, "cc"), Err("credential 'cc' must declare oauth2_refresh_token refresh".into()));
    }

    #[test]
    fn public_client_material_only() {
        let p = profile(vec![
            cred("conf", &[], oauth(vec![material("client_secret", true)])),
            cred(
                "pub",
                &[],
                oauth(vec![
                    material("client_secret", false),
                    material("refresh_token", true),
                    material("client_id", true),
                ]),
            ),
        ]);
        assert_eq!(
            key(&p, "conf"),
            Err("browser authorization for a public client cannot supply required material 'client_secret'".into())
        );
        assert_eq!(key(&p, "pub"), Ok("pub".into()));
    }

    #[test]
    fn token_endpoints_compare_normalized() {
        let ep = |s: &str| token_endpoint(s, "x").map_err(|e| e.message);
        assert_eq!(ep(" HTTPS://SSO.Example.TEST:443/token "), ep("https://sso.example.test/token"));
        assert!(ep("https://sso.example.test/token").is_ok());
        assert_ne!(ep("https://sso.example.test/a"), ep("https://sso.example.test/b"));
        assert!(ep("http://127.0.0.1:9/t").is_ok());
        assert!(ep("http://localhost:9/t").is_ok());
        assert!(ep("http://[::1]:9/t").is_ok());
        for bad in [
            "http://sso.example.test/t",
            "https://u:p@h/t",
            "https://h/t?a",
            "https://h/t#f",
            "https://h/a^b",
            "not a url",
        ] {
            let e = ep(bad).unwrap_err();
            assert!(e.starts_with("OIDC x "), "{bad}: {e}");
        }
        assert_eq!(ep("not a url").unwrap_err(), "OIDC x must be an absolute URL");
        assert_eq!(ep("http://sso.example.test/t").unwrap_err(), "OIDC x must use https, or http for a loopback host");
    }

    #[test]
    fn profile_resolution_table() {
        type Row = (
            &'static str,
            &'static str,
            Option<Vec<(&'static str, Option<&'static str>)>>,
            Option<(&'static str, &'static str)>,
        );
        let rows: [Row; 13] = [
            ("kc", "", Some(vec![("kc", Some("platform"))]), Some(("kc", "platform"))),
            ("kc", "", Some(vec![("kc", Some("workspace")), ("kc", Some("platform"))]), Some(("kc", "platform"))),
            ("kc", "", Some(vec![("kc", Some("workspace"))]), None),
            ("kc", "team", Some(vec![("kc", Some("workspace")), ("kc", Some("platform"))]), Some(("kc", "workspace"))),
            ("kc", "team", Some(vec![("kc", Some("platform"))]), Some(("kc", "platform"))),
            ("kc", "", Some(vec![("kc", Some(""))]), Some(("kc", ""))),
            ("kc", "team", Some(vec![("kc", None)]), Some(("kc", ""))),
            (" KC ", "", Some(vec![("kc", Some("platform"))]), Some(("kc", "platform"))),
            ("kc_x", "", Some(vec![("kc", Some("platform"))]), None),
            ("kc", "other", Some(vec![("kc", Some("workspace")), ("kc", Some("platform"))]), None),
            ("nope", "", Some(vec![("kc", Some("platform"))]), None),
            ("kc", "", None, None),
            ("kc", "team", Some(vec![("kc", Some("static-ish"))]), None),
        ];
        for (i, (ty, pw, list, want)) in rows.into_iter().enumerate() {
            let list: Option<Vec<ProviderProfile>> = list.map(|l| {
                l.into_iter()
                    .map(|(id, scope)| ProviderProfile {
                        id: id.into(),
                        scope: scope.unwrap_or_default().into(),
                        ..Default::default()
                    })
                    .collect()
            });
            let got = resolve_profile(list.as_deref(), ty, pw, "team").map(|p| (p.id.as_str(), p.scope.as_str()));
            assert_eq!(got, want, "row {}", i + 1);
        }
    }
}
