//! Model discovery for the Providers page: which models a local inference
//! endpoint serves, read from its `/v1/models`, for allowlisted loopback
//! endpoints only.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use axum::http::StatusCode;

use crate::{
    error::ApiError,
    gateway::Gateways,
    proto::{
        api::{ProviderProfile, ProviderProfileResponse, ProviderResponse},
        openshell::sandbox::v1::{NetworkAccessPreset, NetworkEndpoint},
    },
};

/// Parses one `--model-discovery-endpoint` value: a literal loopback
/// `127.0.0.1:port` or `[::1]:port` with a nonzero port. Names such as
/// `localhost` are refused so the WebUI never resolves DNS.
pub fn parse_allowlist_entry(s: &str) -> Result<SocketAddr, String> {
    const FORMS: &str = "expected 127.0.0.1:<port> or [::1]:<port> with a port from 1 to 65535";
    let addr: SocketAddr = s.trim().parse().map_err(|_| format!("invalid model discovery endpoint: {FORMS}"))?;
    let loopback = matches!(addr.ip(), IpAddr::V4(ip) if ip == Ipv4Addr::LOCALHOST)
        || addr.ip() == IpAddr::V6(Ipv6Addr::LOCALHOST);
    if !loopback || addr.port() == 0 {
        return Err(format!("model discovery endpoint {addr} is not allowed: {FORMS}"));
    }
    Ok(addr)
}

/// Bounds of a lookup. Tests shorten them; production uses the defaults.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Limits {
    /// Total time for one endpoint request.
    pub fetch_timeout: Duration,
    /// Time for one whole lookup: both gateway calls and the fetch.
    pub lookup_deadline: Duration,
    /// How long a completed endpoint response is reused.
    pub cache_ttl: Duration,
    /// Most cached endpoints.
    pub cache_cap: usize,
    /// Most lookups running at once.
    pub concurrency: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            fetch_timeout: Duration::from_secs(2),
            lookup_deadline: Duration::from_secs(5),
            cache_ttl: Duration::from_secs(5),
            cache_cap: 256,
            concurrency: 4,
        }
    }
}

/// Model discovery for the endpoints the operator allowlisted. Off when the
/// allowlist is empty.
pub struct ModelDiscovery {
    allow: Vec<SocketAddr>,
    limits: Limits,
    client: reqwest::Client,
    cache: Mutex<Cache>,
    /// Bounds whole lookups, not only endpoint requests.
    permits: Semaphore,
}

impl ModelDiscovery {
    pub fn new(allow: Vec<SocketAddr>) -> Self {
        Self::with_limits(allow, Limits::default())
    }

    #[doc(hidden)]
    pub fn with_limits(allow: Vec<SocketAddr>, limits: Limits) -> Self {
        let client = http_client(limits.fetch_timeout);
        let permits = Semaphore::new(limits.concurrency);
        Self { allow, limits, client, cache: Mutex::default(), permits }
    }

    /// Whether any endpoint is allowlisted.
    pub fn enabled(&self) -> bool {
        !self.allow.is_empty()
    }
}

/// What the Model column shows for one provider. Every outcome that is not a
/// failure of the WebUI's own request is one of these, never an `error`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "source", rename_all = "kebab-case")]
pub enum ProviderModelsResult {
    /// The endpoint answered with its model list.
    Endpoint { server: Server, models: Vec<ModelInfo> },
    /// Discovery does not apply to this provider.
    Unsupported { reason: Unsupported },
    /// The endpoint could not be read.
    Unreachable { reason: Unreachable },
}

/// The kind of server, as far as `/v1/models` tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Server {
    Llamacpp,
    Ollama,
    OpenaiCompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unsupported {
    DiscoveryDisabled,
    RemoteGateway,
    NotInference,
    NoLocalEndpoint,
    AmbiguousEndpoint,
    EndpointNotAllowed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unreachable {
    Refused,
    Timeout,
    BadResponse,
    TooLarge,
    /// The endpoint cache is full and every entry is still being fetched.
    Busy,
}

/// Whether a model is in memory, as reported by the server. `Unknown` unless
/// the server says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelStatus {
    Loaded,
    Loading,
    Unloaded,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub status: ModelStatus,
    /// Context window in tokens, when the server reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<u32>,
}

/// Longest model id passed on, in characters.
const MAX_ID_CHARS: usize = 256;
/// Most models passed on.
const MAX_MODELS: usize = 500;
/// Largest context window accepted (2^24 tokens).
const MAX_CONTEXT: u64 = 16_777_216;

/// Parses an OpenAI-compatible `/v1/models` body into validated models.
/// A model is `Loaded`, `Loading` or `Unloaded` only when llama.cpp says so;
/// every other server's models are `Unknown`.
pub fn parse_models(body: &[u8]) -> Result<(Server, Vec<ModelInfo>), Unreachable> {
    let value: Value = serde_json::from_slice(body).map_err(|_| Unreachable::BadResponse)?;
    let data = value.get("data").and_then(Value::as_array).ok_or(Unreachable::BadResponse)?;
    let owned_by = |e: &Value| e.get("owned_by").and_then(Value::as_str).map(str::to_owned);
    let server = if data.iter().any(|e| owned_by(e).as_deref() == Some("llamacpp")) {
        Server::Llamacpp
    } else if data.iter().any(|e| matches!(owned_by(e).as_deref(), Some("library" | "ollama"))) {
        Server::Ollama
    } else {
        Server::OpenaiCompatible
    };
    let single = data.len() == 1;
    let models = data
        .iter()
        .filter_map(|e| {
            let id = model_id(e.get("id")?)?;
            let meta = e.get("meta").and_then(Value::as_object);
            let context = meta
                .and_then(|m| m.get("n_ctx"))
                .and_then(Value::as_u64)
                .filter(|n| (1..=MAX_CONTEXT).contains(n))
                .and_then(|n| u32::try_from(n).ok());
            let status = if owned_by(e).as_deref() != Some("llamacpp") {
                ModelStatus::Unknown
            } else if let Some(status) = e.get("status") {
                match status.get("value").and_then(Value::as_str) {
                    Some("loaded") => ModelStatus::Loaded,
                    Some("loading") => ModelStatus::Loading,
                    Some("unloaded") => ModelStatus::Unloaded,
                    _ => ModelStatus::Unknown,
                }
            } else if single && meta.is_some_and(|m| !m.is_empty()) {
                ModelStatus::Loaded
            } else {
                ModelStatus::Unknown
            };
            Some(ModelInfo { id, status, context })
        })
        .take(MAX_MODELS)
        .collect();
    Ok((server, models))
}

/// A trimmed, non-empty id without control characters, cut to
/// [`MAX_ID_CHARS`].
fn model_id(v: &Value) -> Option<String> {
    let id = v.as_str()?.trim();
    if id.is_empty() || id.chars().any(char::is_control) {
        return None;
    }
    Some(id.chars().take(MAX_ID_CHARS).collect())
}

// ---------- endpoint selection ----------

/// Profile hosts that mean "this machine" from the sandbox's point of view.
const LOCAL_HOSTS: &[&str] = &["host.openshell.internal", "localhost", "127.0.0.1", "::1"];
/// The path the WebUI requests.
const MODELS_PATH: &str = "/v1/models";

/// Picks the one local REST endpoint of an inference profile that may serve
/// `GET /v1/models`, maps it to a literal loopback address and checks it
/// against the operator allowlist. Any doubt means "not a candidate".
/// Candidates are counted before the allowlist, so an allowlist never hides
/// ambiguity.
pub fn select_endpoint(profile: &ProviderProfile, allow: &[SocketAddr]) -> Result<SocketAddr, Unsupported> {
    if !profile.inference_capable {
        return Err(Unsupported::NotInference);
    }
    let mut candidates = profile.endpoints.iter().filter_map(candidate);
    let addr = match (candidates.next(), candidates.next()) {
        (None, _) => return Err(Unsupported::NoLocalEndpoint),
        (Some(_), Some(_)) => return Err(Unsupported::AmbiguousEndpoint),
        (Some(addr), None) => addr,
    };
    if allow.contains(&addr) { Ok(addr) } else { Err(Unsupported::EndpointNotAllowed) }
}

/// The loopback address of a candidate endpoint, or `None` when it is not one.
fn candidate(ep: &NetworkEndpoint) -> Option<SocketAddr> {
    let host = ep.host.to_ascii_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if !LOCAL_HOSTS.contains(&host) || !ep.protocol.eq_ignore_ascii_case("rest") {
        return None;
    }
    let port = match ep.ports.as_slice() {
        [port] => *port,
        [] => ep.port,
        _ => return None,
    };
    let port = u16::try_from(port).ok().filter(|p| *p != 0)?;
    if !permits_get_v1_models(ep) {
        return None;
    }
    let ip = if host == "::1" { IpAddr::V6(Ipv6Addr::LOCALHOST) } else { IpAddr::V4(Ipv4Addr::LOCALHOST) };
    Some(SocketAddr::new(ip, port))
}

/// Whether the endpoint explicitly grants `GET /v1/models` and no deny rule
/// could block it.
fn permits_get_v1_models(ep: &NetworkEndpoint) -> bool {
    let path_ok = ep.path.is_empty() || path_glob_matches(&ep.path, MODELS_PATH) == Some(true);
    let is_get = |m: &str| m.eq_ignore_ascii_case("GET") || m == "*";
    let preset = matches!(
        NetworkAccessPreset::try_from(ep.access),
        Ok(NetworkAccessPreset::ReadOnly | NetworkAccessPreset::ReadWrite | NetworkAccessPreset::Full)
    );
    let rule = ep.rules.iter().filter_map(|r| r.allow.as_ref()).any(|a| {
        is_get(&a.method)
            && !a.path.is_empty()
            && path_glob_matches(&a.path, MODELS_PATH) == Some(true)
            && a.query.is_empty()
    });
    // A deny rule's query matchers only narrow it; it could still match.
    let denied = ep.deny_rules.iter().any(|d| {
        (d.method.is_empty() || is_get(&d.method))
            && (d.path.is_empty() || path_glob_matches(&d.path, MODELS_PATH) != Some(false))
    });
    path_ok && (preset || rule) && !denied
}

/// Matches a path glob: `**` spans any number of segments, `*` matches
/// within one segment. `None` when the glob uses syntax this matcher does
/// not understand (`?`, `[`, `]`, `{`, `}`, `\`).
fn path_glob_matches(glob: &str, path: &str) -> Option<bool> {
    if glob.contains(['?', '[', ']', '{', '}', '\\']) {
        return None;
    }
    let glob: Vec<&str> = glob.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    Some(segments_match(&glob, &path))
}

/// Iterative: after each glob segment, `reach[j]` says whether the glob so
/// far matches the first `j` path segments. Worst case is one
/// `segment_matches` call per (glob segment, path segment) pair.
fn segments_match(glob: &[&str], path: &[&str]) -> bool {
    let mut reach = vec![false; path.len() + 1];
    reach[0] = true;
    for &seg in glob {
        if seg == "**" {
            // Spans any number of segments: reachable from any earlier point.
            let mut any = false;
            for r in &mut reach {
                any |= *r;
                *r = any;
            }
        } else {
            // Backwards so each step reads the previous segment's state.
            for j in (1..=path.len()).rev() {
                reach[j] = reach[j - 1] && segment_matches(seg, path[j - 1]);
            }
            reach[0] = false;
        }
        if !reach.contains(&true) {
            return false;
        }
    }
    reach[path.len()]
}

/// `*` matches any run of characters within one segment, greedily: linear
/// in the glob and the segment.
fn segment_matches(glob: &str, s: &str) -> bool {
    let mut parts = glob.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = s.strip_prefix(first) else { return false };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else { return rest.is_empty() };
    for part in middle {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

// ---------- fetch and cache ----------

/// Largest `/v1/models` body read, in bytes.
const MAX_BODY: usize = 1 << 20;

/// The HTTP client for endpoint requests: no proxy (the proxy environment is
/// ignored), no redirects, no cookies or credentials, bounded by `timeout`.
fn http_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .user_agent(concat!("openshell-webui/", env!("CARGO_PKG_VERSION")))
        .build()
        .expect("model discovery HTTP client")
}

impl Unreachable {
    /// The reason as sent to the browser and written to the log.
    fn as_str(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Timeout => "timeout",
            Self::BadResponse => "bad-response",
            Self::TooLarge => "too-large",
            Self::Busy => "busy",
        }
    }
}

/// Reads `GET http://{addr}/v1/models` within `timeout`. The log line
/// carries only the address, a reason, the duration and the size: never
/// the body or an error's text.
async fn fetch(client: reqwest::Client, addr: SocketAddr, timeout: Duration) -> ProviderModelsResult {
    let start = Instant::now();
    let body = match tokio::time::timeout(timeout, read_body(&client, addr)).await {
        Ok(body) => body,
        Err(_) => Err(Unreachable::Timeout),
    };
    let bytes = body.as_ref().map_or(0, Vec::len);
    let result = body.and_then(|b| parse_models(&b));
    let reason = result.as_ref().err().map_or("ok", |r| r.as_str());
    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::debug!(%addr, reason, elapsed_ms, bytes, "model discovery request");
    match result {
        Ok((server, models)) => ProviderModelsResult::Endpoint { server, models },
        Err(reason) => ProviderModelsResult::Unreachable { reason },
    }
}

async fn read_body(client: &reqwest::Client, addr: SocketAddr) -> Result<Vec<u8>, Unreachable> {
    let mut resp = client
        .get(format!("http://{addr}/v1/models"))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(classify)?;
    if !resp.status().is_success() {
        return Err(Unreachable::BadResponse);
    }
    if resp.content_length().is_some_and(|n| n > MAX_BODY as u64) {
        return Err(Unreachable::TooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(classify)? {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(Unreachable::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn classify(e: reqwest::Error) -> Unreachable {
    if e.is_timeout() {
        Unreachable::Timeout
    } else if e.is_connect() {
        Unreachable::Refused
    } else {
        Unreachable::BadResponse
    }
}

/// The result of a spawned fetch; a panic counts as a bad response.
fn outcome(joined: Result<ProviderModelsResult, tokio::task::JoinError>) -> ProviderModelsResult {
    joined.unwrap_or(ProviderModelsResult::Unreachable { reason: Unreachable::BadResponse })
}

/// A completed fetch and when it completed; `None` while in flight.
type Slot = Option<(Instant, ProviderModelsResult)>;

struct Entry {
    rx: watch::Receiver<Slot>,
    last_used: u64,
}

impl Entry {
    fn completed_at(&self) -> Option<Instant> {
        self.rx.borrow().as_ref().map(|(at, _)| *at)
    }
}

/// Endpoint responses by address. Only responses are cached; providers,
/// profiles and the allowlist are checked fresh on every lookup.
#[derive(Default)]
struct Cache {
    entries: HashMap<SocketAddr, Entry>,
    /// Use counter for LRU eviction.
    tick: u64,
}

impl ModelDiscovery {
    /// The models at `addr`, from a response at most `cache_ttl` old.
    /// Concurrent callers share one request. The request runs in its own
    /// task, so it completes its entry even when every caller gives up.
    pub(crate) async fn fetch_cached(&self, addr: SocketAddr) -> ProviderModelsResult {
        let mut rx = {
            let mut cache = self.cache.lock().expect("model cache lock poisoned");
            let now = Instant::now();
            let ttl = self.limits.cache_ttl;
            let expired = |e: &Entry| e.completed_at().is_some_and(|at| now.duration_since(at) >= ttl);
            if cache.entries.get(&addr).is_some_and(expired) {
                cache.entries.remove(&addr);
            }
            cache.tick += 1;
            let tick = cache.tick;
            if let Some(entry) = cache.entries.get_mut(&addr) {
                entry.last_used = tick;
                entry.rx.clone()
            } else {
                if cache.entries.len() >= self.limits.cache_cap {
                    cache.entries.retain(|_, e| !expired(e));
                }
                if cache.entries.len() >= self.limits.cache_cap {
                    let lru = cache
                        .entries
                        .iter()
                        .filter(|(_, e)| e.completed_at().is_some())
                        .min_by_key(|(_, e)| e.last_used)
                        .map(|(a, _)| *a);
                    match lru {
                        Some(a) => cache.entries.remove(&a),
                        None => return ProviderModelsResult::Unreachable { reason: Unreachable::Busy },
                    };
                }
                let (tx, rx) = watch::channel(None);
                cache.entries.insert(addr, Entry { rx: rx.clone(), last_used: tick });
                let (client, timeout) = (self.client.clone(), self.limits.fetch_timeout);
                tokio::spawn(async move {
                    let result = outcome(tokio::spawn(fetch(client, addr, timeout)).await);
                    tx.send_replace(Some((Instant::now(), result)));
                });
                rx
            }
        };
        match rx.wait_for(Option::is_some).await {
            Ok(slot) => slot.as_ref().map(|(_, r)| r.clone()),
            Err(_) => None,
        }
        .unwrap_or(ProviderModelsResult::Unreachable { reason: Unreachable::BadResponse })
    }
}

// ---------- lookup ----------

impl ModelDiscovery {
    /// The models of provider `name` in workspace `workspace` on gateway
    /// `gw`. Provider, profile and allowlist are checked on every call; only
    /// the endpoint's response is cached. Gateway errors carry fixed text.
    pub async fn lookup(
        &self,
        gateways: &Gateways,
        gw: &str,
        workspace: &str,
        name: &str,
    ) -> Result<ProviderModelsResult, ApiError> {
        let unsupported = |reason| Ok(ProviderModelsResult::Unsupported { reason });
        if !self.enabled() {
            return unsupported(Unsupported::DiscoveryDisabled);
        }
        if !gateways.registry().get(gw)?.local {
            return unsupported(Unsupported::RemoteGateway);
        }
        tokio::time::timeout(self.limits.lookup_deadline, self.lookup_within_deadline(gateways, gw, workspace, name))
            .await
            .unwrap_or_else(|_| Err(ApiError::new(StatusCode::GATEWAY_TIMEOUT, "provider lookup timed out")))
    }

    async fn lookup_within_deadline(
        &self,
        gateways: &Gateways,
        gw: &str,
        workspace: &str,
        name: &str,
    ) -> Result<ProviderModelsResult, ApiError> {
        let unsupported = |reason| Ok(ProviderModelsResult::Unsupported { reason });
        let _permit = self.permits.acquire().await.map_err(|_| sanitize(ApiError::internal("closed")))?;

        let request = json!({ "name": name, "workspace_scope": { "workspace": workspace } });
        let provider = gateways
            .call_json(gw, "GetProvider", request)
            .await
            .and_then(|m| transcode::<ProviderResponse>(&m))
            .map_err(sanitize)?
            .provider
            .unwrap_or_default();
        if provider.r#type.is_empty() {
            return unsupported(Unsupported::NotInference);
        }

        let mut request = json!({ "id": provider.r#type });
        if !provider.profile_workspace.is_empty() {
            request["workspace_scope"] = json!({ "workspace": provider.profile_workspace });
        }
        let profile = match gateways.call_json(gw, "GetProviderProfile", request).await {
            Err(e) if matches!(e.grpc_code, Some("NotFound" | "Unimplemented")) => {
                return unsupported(Unsupported::NotInference);
            }
            result => result.and_then(|m| transcode::<ProviderProfileResponse>(&m)).map_err(sanitize)?,
        };
        let Some(profile) = profile.profile else { return unsupported(Unsupported::NotInference) };

        match select_endpoint(&profile, &self.allow) {
            Ok(addr) => Ok(self.fetch_cached(addr).await),
            Err(reason) => unsupported(reason),
        }
    }
}

/// Reads a gateway response as its generated type, so only the fields the
/// lookup needs are used and nothing else is passed on.
fn transcode<T: prost::Message + Default>(m: &prost_reflect::DynamicMessage) -> Result<T, ApiError> {
    m.transcode_to::<T>().map_err(|_| ApiError::internal("invalid gateway response"))
}

/// Replaces a gateway error's text with a fixed message for its status;
/// gateway text may carry secrets.
fn sanitize(e: ApiError) -> ApiError {
    let message = match e.status {
        StatusCode::NOT_FOUND => "provider not found",
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "permission denied",
        StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT => "gateway unavailable",
        _ => "provider lookup failed",
    };
    ApiError { message: message.into(), ..e }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use clap::Parser;
    use serde_json::json;

    use super::*;
    use crate::{
        config::Config,
        proto::api::ProviderProfile,
        proto::openshell::sandbox::v1::{
            L7Allow, L7DenyRule, L7QueryMatcher, L7Rule, NetworkAccessPreset, NetworkEndpoint, NetworkEnforcementMode,
            NetworkTlsMode,
        },
    };

    #[test]
    fn allowlist_entries() {
        assert_eq!(parse_allowlist_entry("127.0.0.1:8080"), Ok("127.0.0.1:8080".parse().unwrap()));
        assert_eq!(parse_allowlist_entry(" [::1]:11434 "), Ok("[::1]:11434".parse().unwrap()));
        for bad in [
            "localhost:8080",
            "127.0.0.2:8080",
            "0.0.0.0:8080",
            "10.0.0.5:8080",
            "[::2]:80",
            "127.0.0.1",
            "127.0.0.1:0",
            "127.0.0.1:70000",
            "host.openshell.internal:8080",
            "",
        ] {
            assert!(parse_allowlist_entry(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn flag_parses_into_the_allowlist() {
        let c = Config::try_parse_from([
            "x",
            "--model-discovery-endpoint",
            "127.0.0.1:8080",
            "--model-discovery-endpoint",
            "[::1]:11434",
        ])
        .unwrap();
        assert_eq!(c.model_discovery_endpoint.len(), 2);
        assert!(Config::try_parse_from(["x", "--model-discovery-endpoint", "localhost:8080"]).is_err());
        assert!(Config::try_parse_from(["x"]).unwrap().model_discovery_endpoint.is_empty());
    }

    const SINGLE: &str = r#"{"object":"list","data":[{"id":"ggml-org/gemma-4-E4B-it-GGUF:Q4_0","owned_by":"llamacpp","meta":{"n_ctx":32768}}],"models":[{"name":"x"}]}"#;

    fn parse(v: serde_json::Value) -> Result<(Server, Vec<ModelInfo>), Unreachable> {
        parse_models(v.to_string().as_bytes())
    }

    fn statuses(v: serde_json::Value) -> Vec<ModelStatus> {
        parse(v).unwrap().1.into_iter().map(|m| m.status).collect()
    }

    fn model(id: &str, status: ModelStatus, context: Option<u32>) -> ModelInfo {
        ModelInfo { id: id.into(), status, context }
    }

    #[test]
    fn llamacpp_single_with_meta_is_loaded() {
        let (server, models) = parse_models(SINGLE.as_bytes()).unwrap();
        assert_eq!(server, Server::Llamacpp);
        assert_eq!(models, [model("ggml-org/gemma-4-E4B-it-GGUF:Q4_0", ModelStatus::Loaded, Some(32768))]);
    }

    #[test]
    fn llamacpp_single_with_null_or_missing_meta_is_unknown() {
        for entry in
            [json!({"id": "m", "owned_by": "llamacpp", "meta": null}), json!({"id": "m", "owned_by": "llamacpp"})]
        {
            let (server, models) = parse(json!({ "data": [entry] })).unwrap();
            assert_eq!(server, Server::Llamacpp);
            assert_eq!(models, [model("m", ModelStatus::Unknown, None)]);
        }
    }

    #[test]
    fn llamacpp_router_reports_status_and_several_loaded() {
        let entry = |id: &str, value: &str| json!({"id": id, "owned_by": "llamacpp", "status": {"value": value}});
        let body = json!({"data": [entry("a", "loaded"), entry("b", "loaded"), entry("c", "loading"), entry("d", "unloaded")]});
        let (server, models) = parse(body).unwrap();
        assert_eq!(server, Server::Llamacpp);
        let got: Vec<_> = models.iter().map(|m| (m.id.as_str(), m.status)).collect();
        assert_eq!(
            got,
            [
                ("a", ModelStatus::Loaded),
                ("b", ModelStatus::Loaded),
                ("c", ModelStatus::Loading),
                ("d", ModelStatus::Unloaded)
            ]
        );
    }

    #[test]
    fn llamacpp_router_unrecognized_status_is_unknown() {
        let body = json!({"data": [
            {"id": "a", "owned_by": "llamacpp", "status": {"value": "sleeping"}},
            {"id": "b", "owned_by": "llamacpp", "status": {"value": 3}},
            {"id": "c", "owned_by": "llamacpp", "status": "loaded"},
        ]});
        assert_eq!(statuses(body), [ModelStatus::Unknown; 3]);
    }

    #[test]
    fn status_of_other_servers_is_ignored() {
        for owner in [json!("vllm"), json!("library"), serde_json::Value::Null] {
            let mut entry = json!({"id": "a", "status": {"value": "loaded"}, "meta": {"n_ctx": 4096}});
            if !owner.is_null() {
                entry["owned_by"] = owner;
            }
            assert_eq!(statuses(json!({ "data": [entry] })), [ModelStatus::Unknown]);
        }
    }

    #[test]
    fn generic_multi_model_is_unknown() {
        for owner in ["openai", "vllm"] {
            let body = json!({"data": [
                {"id": "a", "owned_by": owner, "meta": {"n_ctx": 4096}},
                {"id": "b", "owned_by": owner, "meta": {"n_ctx": 4096}},
            ]});
            let (server, models) = parse(body).unwrap();
            assert_eq!(server, Server::OpenaiCompatible);
            assert!(models.iter().all(|m| m.status == ModelStatus::Unknown));
        }
    }

    #[test]
    fn ollama_is_labelled_but_unknown() {
        let (server, models) = parse(json!({"data": [{"id": "llama3:8b", "owned_by": "library"}]})).unwrap();
        assert_eq!(server, Server::Ollama);
        assert_eq!(models, [model("llama3:8b", ModelStatus::Unknown, None)]);
    }

    #[test]
    fn empty_list_is_ok() {
        assert_eq!(parse(json!({"data": []})), Ok((Server::OpenaiCompatible, vec![])));
    }

    #[test]
    fn malformed_is_bad_response() {
        for body in [&b"not json"[..], b"{}", br#"{"data":{}}"#, b"[]"] {
            assert_eq!(parse_models(body), Err(Unreachable::BadResponse));
        }
    }

    #[test]
    fn missing_context_is_none() {
        let body = json!({"data": [{"id": "m", "owned_by": "llamacpp", "meta": {"n_vocab": 1}}]});
        assert_eq!(parse(body).unwrap().1, [model("m", ModelStatus::Loaded, None)]);
    }

    #[test]
    fn rejects_or_caps_hostile_fields() {
        let long = "x".repeat(10_000);
        let ids = |body: serde_json::Value| parse(body).unwrap().1.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(json!({"data": [{"id": long}]})), ["x".repeat(256)]);
        assert_eq!(ids(json!({"data": [{"id": "  padded  "}]})), ["padded"]);
        let dropped = json!({"data": [{"id": ""}, {"id": "   "}, {"id": 42}, {"owned_by": "x"}, {"id": "a\u{0007}b"}, {"id": "ok"}]});
        assert_eq!(ids(dropped), ["ok"]);
        assert_eq!(ids(json!({"data": [{"id": "dup"}, {"id": "dup"}]})), ["dup", "dup"]);

        for n_ctx in [json!(0), json!(-1), json!(1.5), json!(100_000_000)] {
            let body = json!({"data": [{"id": "m", "owned_by": "llamacpp", "meta": {"n_ctx": n_ctx}}]});
            assert_eq!(parse(body).unwrap().1[0].context, None, "{n_ctx}");
        }
        let body = json!({"data": [{"id": "m", "owned_by": "llamacpp", "meta": "str"}]});
        assert_eq!(parse(body).unwrap().1, [model("m", ModelStatus::Unknown, None)]);

        let many: Vec<_> = (0..5_000).map(|i| json!({ "id": format!("m{i}") })).collect();
        assert_eq!(parse(json!({ "data": many })).unwrap().1.len(), 500);
    }

    #[test]
    fn results_serialize_as_tagged_json() {
        let r = ProviderModelsResult::Endpoint {
            server: Server::OpenaiCompatible,
            models: vec![model("a", ModelStatus::Loaded, Some(8)), model("b", ModelStatus::Unknown, None)],
        };
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"source": "endpoint", "server": "openai-compatible", "models": [
                {"id": "a", "status": "loaded", "context": 8}, {"id": "b", "status": "unknown"}]})
        );
        let r = ProviderModelsResult::Unsupported { reason: Unsupported::EndpointNotAllowed };
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"source": "unsupported", "reason": "endpoint-not-allowed"})
        );
        let r = ProviderModelsResult::Unreachable { reason: Unreachable::TooLarge };
        assert_eq!(serde_json::to_value(&r).unwrap(), json!({"source": "unreachable", "reason": "too-large"}));
    }

    // ---------- endpoint selection ----------

    fn ep(host: &str, port: u32, ports: &[u32], protocol: &str) -> NetworkEndpoint {
        NetworkEndpoint {
            host: host.into(),
            port,
            ports: ports.to_vec(),
            protocol: protocol.into(),
            access: NetworkAccessPreset::ReadWrite.into(),
            ..Default::default()
        }
    }

    fn rest(host: &str, port: u32) -> NetworkEndpoint {
        ep(host, port, &[], "rest")
    }

    fn profile(endpoints: Vec<NetworkEndpoint>) -> ProviderProfile {
        ProviderProfile { inference_capable: true, endpoints, ..Default::default() }
    }

    fn allow() -> Vec<SocketAddr> {
        vec!["127.0.0.1:8080".parse().unwrap(), "[::1]:8081".parse().unwrap()]
    }

    fn select(endpoints: Vec<NetworkEndpoint>) -> Result<SocketAddr, Unsupported> {
        select_endpoint(&profile(endpoints), &allow())
    }

    const LOCAL: &str = "127.0.0.1:8080";

    fn ok() -> Result<SocketAddr, Unsupported> {
        Ok(LOCAL.parse().unwrap())
    }

    fn allow_rule(method: &str, path: &str) -> L7Rule {
        L7Rule { allow: Some(L7Allow { method: method.into(), path: path.into(), ..Default::default() }) }
    }

    fn deny_rule(method: &str, path: &str) -> L7DenyRule {
        L7DenyRule { method: method.into(), path: path.into(), ..Default::default() }
    }

    fn query() -> HashMap<String, L7QueryMatcher> {
        [("x".to_owned(), L7QueryMatcher { glob: "*".into(), ..Default::default() })].into()
    }

    /// A rest endpoint on 8080 without an access preset, with these rules.
    fn with_rules(rules: Vec<L7Rule>) -> NetworkEndpoint {
        NetworkEndpoint { access: NetworkAccessPreset::Unspecified.into(), rules, ..rest("localhost", 8080) }
    }

    fn with_deny(deny_rules: Vec<L7DenyRule>) -> NetworkEndpoint {
        NetworkEndpoint { deny_rules, ..rest("localhost", 8080) }
    }

    #[test]
    fn picks_the_single_local_rest_endpoint() {
        let e = NetworkEndpoint {
            enforcement: NetworkEnforcementMode::Enforce.into(),
            ..rest("host.openshell.internal", 8080)
        };
        assert_eq!(select(vec![e]), ok());
    }

    #[test]
    fn maps_ipv6_loopback_to_ipv6() {
        for host in ["::1", "[::1]"] {
            assert_eq!(select(vec![rest(host, 8081)]), Ok("[::1]:8081".parse().unwrap()), "{host}");
        }
    }

    #[test]
    fn host_and_protocol_match_case_insensitively() {
        assert_eq!(select(vec![rest("Host.OpenShell.Internal", 8080)]), ok());
        assert_eq!(select(vec![rest("LOCALHOST", 8080)]), ok());
        assert_eq!(select(vec![ep("localhost", 8080, &[], "REST")]), ok());
    }

    #[test]
    fn refused_hosts_are_not_candidates() {
        for host in ["api.openai.com", "10.0.0.5", "0.0.0.0", "*.internal", ""] {
            assert_eq!(select(vec![rest(host, 8080)]), Err(Unsupported::NoLocalEndpoint), "{host}");
        }
    }

    #[test]
    fn non_rest_protocols_are_not_candidates() {
        for protocol in ["", "tcp", "websocket"] {
            assert_eq!(select(vec![ep("localhost", 8080, &[], protocol)]), Err(Unsupported::NoLocalEndpoint));
        }
    }

    #[test]
    fn port_must_be_single_and_valid() {
        assert_eq!(select(vec![rest("localhost", 0)]), Err(Unsupported::NoLocalEndpoint));
        assert_eq!(select(vec![rest("localhost", 70000)]), Err(Unsupported::NoLocalEndpoint));
        assert_eq!(select(vec![ep("localhost", 0, &[8080, 8081], "rest")]), Err(Unsupported::NoLocalEndpoint));
        assert_eq!(select(vec![ep("localhost", 0, &[8080], "rest")]), ok());
    }

    #[test]
    fn two_candidates_are_ambiguous() {
        assert_eq!(select(vec![rest("localhost", 8080), rest("127.0.0.1", 8080)]), Err(Unsupported::AmbiguousEndpoint));
        // Counted before the allowlist: one allowed and one not is still ambiguous.
        assert_eq!(select(vec![rest("localhost", 8080), rest("localhost", 9999)]), Err(Unsupported::AmbiguousEndpoint));
    }

    #[test]
    fn unlisted_endpoint_is_not_allowed() {
        assert_eq!(select(vec![rest("localhost", 9999)]), Err(Unsupported::EndpointNotAllowed));
        assert_eq!(select_endpoint(&profile(vec![rest("localhost", 8080)]), &[]), Err(Unsupported::EndpointNotAllowed));
    }

    #[test]
    fn tls_mode_does_not_exclude() {
        let e = NetworkEndpoint { tls: NetworkTlsMode::Skip.into(), ..rest("localhost", 8080) };
        assert_eq!(select(vec![e]), ok());
    }

    #[test]
    fn needs_an_explicit_grant_for_get_v1_models() {
        assert_eq!(select(vec![with_rules(vec![])]), Err(Unsupported::NoLocalEndpoint));
        assert_eq!(select(vec![with_rules(vec![allow_rule("GET", "/v1/**")])]), ok());
        assert_eq!(select(vec![with_rules(vec![allow_rule("*", "**")])]), ok());
        assert_eq!(select(vec![with_rules(vec![allow_rule("get", "/v1/models")])]), ok());
        assert_eq!(
            select(vec![with_rules(vec![allow_rule("POST", "/v1/chat/completions")])]),
            Err(Unsupported::NoLocalEndpoint)
        );
        assert_eq!(select(vec![with_rules(vec![allow_rule("GET", "")])]), Err(Unsupported::NoLocalEndpoint));
        assert_eq!(select(vec![with_rules(vec![L7Rule { allow: None }])]), Err(Unsupported::NoLocalEndpoint));
    }

    #[test]
    fn query_constrained_allow_does_not_qualify() {
        let mut q = allow_rule("GET", "/v1/models");
        q.allow.as_mut().unwrap().query = query();
        assert_eq!(select(vec![with_rules(vec![q.clone()])]), Err(Unsupported::NoLocalEndpoint));
        assert_eq!(select(vec![with_rules(vec![q, allow_rule("GET", "/v1/**")])]), ok());
    }

    #[test]
    fn matching_deny_rule_rejects() {
        for deny in [
            deny_rule("GET", "/v1/models"),
            deny_rule("*", "/v1/**"),
            deny_rule("", "/v1/models"),
            deny_rule("get", ""),
            deny_rule("GET", "/v1/m[o]dels"),
            L7DenyRule { query: query(), ..deny_rule("GET", "/v1/models") },
        ] {
            assert_eq!(select(vec![with_deny(vec![deny.clone()])]), Err(Unsupported::NoLocalEndpoint), "{deny:?}");
        }
        assert_eq!(select(vec![with_deny(vec![deny_rule("POST", "/v1/models")])]), ok());
        assert_eq!(select(vec![with_deny(vec![deny_rule("GET", "/v1/chat/**")])]), ok());
    }

    #[test]
    fn endpoint_path_must_cover_v1_models() {
        let at = |path: &str| NetworkEndpoint { path: path.into(), ..rest("localhost", 8080) };
        assert_eq!(select(vec![at("/v1/**")]), ok());
        assert_eq!(select(vec![at("/v1/chat/**")]), Err(Unsupported::NoLocalEndpoint));
        assert_eq!(select(vec![at("/v1/m{o}dels")]), Err(Unsupported::NoLocalEndpoint));
    }

    #[test]
    fn not_inference_capable() {
        let p = ProviderProfile { inference_capable: false, ..profile(vec![rest("localhost", 8080)]) };
        assert_eq!(select_endpoint(&p, &allow()), Err(Unsupported::NotInference));
    }

    #[test]
    fn globs() {
        for (glob, path) in [
            ("**", "/v1/models"),
            ("/v1/*", "/v1/models"),
            ("/v1/mod*", "/v1/models"),
            ("/v1/models", "/v1/models"),
            ("/**/models", "/v1/models"),
        ] {
            assert_eq!(path_glob_matches(glob, path), Some(true), "{glob}");
        }
        for (glob, path) in
            [("/v1/*", "/v1/models/x"), ("/v2/**", "/v1/models"), ("/v1/model", "/v1/models"), ("*", "/v1/models")]
        {
            assert_eq!(path_glob_matches(glob, path), Some(false), "{glob}");
        }
        for glob in ["/v1/m?dels", "/v1/[a]", "/v1/{a,b}", "/v1/a\\b"] {
            assert_eq!(path_glob_matches(glob, "/v1/models"), None, "{glob}");
        }
    }

    /// Many `**` and `*` segments against a long path that does not match
    /// must finish fast, not explore every split of the path.
    #[test]
    fn adversarial_globs_are_bounded() {
        let stars = "/**".repeat(40);
        let long_path = "/a".repeat(40);
        let wild = "/*a*a*a*a*a*b".repeat(10);
        let cases = vec![
            (format!("{stars}/nomatch"), long_path.clone(), false),
            (format!("{stars}/a"), long_path.clone(), true),
            (format!("{}/nomatch", "/**".repeat(3000)), MODELS_PATH.to_owned(), false),
            (format!("{}/models", "/**".repeat(3000)), MODELS_PATH.to_owned(), true),
            (format!("{stars}{wild}"), "/aaaaaaaaaaaaaaaaaaaa".repeat(40), false),
        ];
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (glob, path, want) in cases {
                let start = Instant::now();
                assert_eq!(path_glob_matches(&glob, &path), Some(want), "{} segments", glob.split('/').count());
                tx.send(start.elapsed()).unwrap();
            }
        });
        for _ in 0..5 {
            let took = rx.recv_timeout(Duration::from_secs(5)).expect("glob matcher must finish within 5 s");
            assert!(took < Duration::from_secs(1), "took {took:?}");
        }
    }

    // ---------- fetch and cache ----------

    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering::SeqCst},
        },
        time::Duration,
    };

    use axum::{Router, body::Body, http::HeaderMap, response::IntoResponse, routing::get};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::watch,
    };

    fn loaded() -> ProviderModelsResult {
        let (server, models) = parse_models(SINGLE.as_bytes()).unwrap();
        ProviderModelsResult::Endpoint { server, models }
    }

    fn unreachable(reason: Unreachable) -> ProviderModelsResult {
        ProviderModelsResult::Unreachable { reason }
    }

    /// Serves `router` on loopback and counts every request.
    async fn serve(router: Router) -> (SocketAddr, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let router = router.layer(tower::util::MapRequestLayer::new(move |req: axum::extract::Request| {
            counter.fetch_add(1, SeqCst);
            req
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (addr, hits)
    }

    /// A latch handlers wait on until the test releases it.
    #[derive(Clone)]
    struct Gate(watch::Sender<bool>);

    impl Gate {
        fn new() -> Self {
            Self(watch::channel(false).0)
        }

        fn release(&self) {
            self.0.send_replace(true);
        }

        async fn wait(&self) {
            let mut rx = self.0.subscribe();
            let _ = rx.wait_for(|open| *open).await;
        }
    }

    fn single() -> Router {
        Router::new().route("/v1/models", get(|| async { SINGLE }))
    }

    fn gated(gate: Gate) -> Router {
        Router::new().route(
            "/v1/models",
            get(move || {
                let gate = gate.clone();
                async move {
                    gate.wait().await;
                    SINGLE
                }
            }),
        )
    }

    async fn wait_until(hits: &AtomicUsize, n: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while hits.load(SeqCst) < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("requests did not arrive");
    }

    fn discovery(limits: Limits) -> Arc<ModelDiscovery> {
        Arc::new(ModelDiscovery::with_limits(vec![], limits))
    }

    async fn fetch_once(addr: SocketAddr) -> ProviderModelsResult {
        fetch(http_client(Duration::from_secs(2)), addr, Duration::from_secs(2)).await
    }

    #[tokio::test]
    async fn fetches_and_parses() {
        let seen: Arc<Mutex<Option<HeaderMap>>> = Arc::default();
        let record = seen.clone();
        let router = Router::new().route(
            "/v1/models",
            get(move |headers: HeaderMap| {
                *record.lock().unwrap() = Some(headers);
                async { SINGLE }
            }),
        );
        let (addr, _) = serve(router).await;
        assert_eq!(fetch_once(addr).await, loaded());
        let headers = seen.lock().unwrap().take().unwrap();
        assert!(headers.get("authorization").is_none());
        assert!(headers.get("cookie").is_none());
        assert_eq!(headers["accept"], "application/json");
    }

    #[tokio::test]
    async fn non_2xx_and_non_json_are_bad_response() {
        let router = Router::new()
            .route("/v1/models", get(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, SINGLE) }));
        let (addr, _) = serve(router).await;
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::BadResponse));
        let (addr, _) = serve(Router::new().route("/v1/models", get(|| async { "<html>" }))).await;
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::BadResponse));
    }

    #[tokio::test]
    async fn redirect_not_followed() {
        let ok_hits = Arc::new(AtomicUsize::new(0));
        let counter = ok_hits.clone();
        let router = Router::new()
            .route(
                "/v1/models",
                get(|| async { (axum::http::StatusCode::FOUND, [("location", "/ok")]).into_response() }),
            )
            .route(
                "/ok",
                get(move || {
                    counter.fetch_add(1, SeqCst);
                    async { SINGLE }
                }),
            );
        let (addr, _) = serve(router).await;
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::BadResponse));
        assert_eq!(ok_hits.load(SeqCst), 0);
    }

    #[tokio::test]
    async fn oversized_body_is_too_large() {
        let streamed = Router::new().route(
            "/v1/models",
            get(|| async {
                let chunks = (0..32).map(|_| Ok::<_, std::io::Error>(vec![b' '; 64 * 1024]));
                Body::from_stream(futures::stream::iter(chunks))
            }),
        );
        let (addr, _) = serve(streamed).await;
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::TooLarge));

        let declared = Router::new().route("/v1/models", get(|| async { vec![b' '; MAX_BODY + 1] }));
        let (addr, _) = serve(declared).await;
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::TooLarge));
    }

    #[tokio::test]
    async fn slow_endpoint_times_out() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                SINGLE
            }),
        );
        let (addr, _) = serve(router).await;
        let timeout = Duration::from_millis(200);
        assert_eq!(fetch(http_client(timeout), addr, timeout).await, unreachable(Unreachable::Timeout));
    }

    #[tokio::test]
    async fn closed_port_is_refused() {
        let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::Refused));
    }

    /// A raw server that answers the first request with `reply` and closes.
    async fn raw_server(reply: &'static [u8]) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(reply).await;
                let _ = sock.shutdown().await;
            }
        });
        addr
    }

    #[tokio::test]
    async fn malformed_http_is_bad_response() {
        let addr = raw_server(b"garbage\r\n\r\n").await;
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::BadResponse));
    }

    #[tokio::test]
    async fn tls_only_server_is_bad_response() {
        let addr = raw_server(&[0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x46]).await;
        assert_eq!(fetch_once(addr).await, unreachable(Unreachable::BadResponse));
    }

    #[tokio::test]
    async fn same_address_is_fetched_once_and_expires() {
        let gate = Gate::new();
        let (addr, hits) = serve(gated(gate.clone())).await;
        let d = discovery(Limits { cache_ttl: Duration::from_millis(300), ..Limits::default() });
        let waiters = futures::future::join_all((0..20).map(|_| d.fetch_cached(addr)));
        let release = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            gate.release();
        };
        let (results, ()) = tokio::join!(waiters, release);
        assert!(results.iter().all(|r| *r == loaded()));
        assert_eq!(hits.load(SeqCst), 1);
        // The TTL counts from completion, not from the first request.
        assert_eq!(d.fetch_cached(addr).await, loaded());
        assert_eq!(hits.load(SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(d.fetch_cached(addr).await, loaded());
        assert_eq!(hits.load(SeqCst), 2);
    }

    #[tokio::test]
    async fn in_flight_entries_are_never_evicted() {
        let gate = Gate::new();
        let (a, a_hits) = serve(gated(gate.clone())).await;
        let d = discovery(Limits { cache_cap: 2, ..Limits::default() });
        let first = tokio::spawn({
            let d = d.clone();
            async move { d.fetch_cached(a).await }
        });
        wait_until(&a_hits, 1).await;
        for _ in 0..3 {
            let (other, _) = serve(single()).await;
            assert_eq!(d.fetch_cached(other).await, loaded());
        }
        let second = tokio::spawn({
            let d = d.clone();
            async move { d.fetch_cached(a).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.release();
        assert_eq!(first.await.unwrap(), loaded());
        assert_eq!(second.await.unwrap(), loaded());
        assert_eq!(a_hits.load(SeqCst), 1);
    }

    #[tokio::test]
    async fn full_cache_of_in_flight_entries_is_busy() {
        let gate = Gate::new();
        let (a, a_hits) = serve(gated(gate.clone())).await;
        let (b, b_hits) = serve(single()).await;
        let d = discovery(Limits { cache_cap: 1, ..Limits::default() });
        let waiter = tokio::spawn({
            let d = d.clone();
            async move { d.fetch_cached(a).await }
        });
        wait_until(&a_hits, 1).await;
        assert_eq!(d.fetch_cached(b).await, unreachable(Unreachable::Busy));
        assert_eq!(b_hits.load(SeqCst), 0);
        gate.release();
        assert_eq!(waiter.await.unwrap(), loaded());
    }

    #[tokio::test]
    async fn cancelled_initiator_does_not_strand_the_entry() {
        let gate = Gate::new();
        let (a, hits) = serve(gated(gate.clone())).await;
        let d = discovery(Limits::default());
        let initiator = tokio::spawn({
            let d = d.clone();
            async move { d.fetch_cached(a).await }
        });
        wait_until(&hits, 1).await;
        initiator.abort();
        gate.release();
        assert_eq!(d.fetch_cached(a).await, loaded());
        assert_eq!(hits.load(SeqCst), 1);
    }

    #[tokio::test]
    async fn all_waiters_cancelled_still_completes() {
        let gate = Gate::new();
        let (a, hits) = serve(gated(gate.clone())).await;
        let d = discovery(Limits::default());
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let d = d.clone();
                tokio::spawn(async move { d.fetch_cached(a).await })
            })
            .collect();
        wait_until(&hits, 1).await;
        waiters.iter().for_each(|w| w.abort());
        gate.release();
        assert_eq!(d.fetch_cached(a).await, loaded());
        assert_eq!(hits.load(SeqCst), 1);
    }

    /// A gated endpoint that records how many requests it handles at once.
    async fn counting_endpoint(gate: Gate) -> (SocketAddr, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (now, max) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (n, m) = (now.clone(), max.clone());
        let router = Router::new().route(
            "/v1/models",
            get(move || {
                let (gate, n, m) = (gate.clone(), n.clone(), m.clone());
                async move {
                    m.fetch_max(n.fetch_add(1, SeqCst) + 1, SeqCst);
                    gate.wait().await;
                    n.fetch_sub(1, SeqCst);
                    SINGLE
                }
            }),
        );
        let (addr, hits) = serve(router).await;
        (addr, hits, max)
    }

    #[tokio::test]
    async fn cancelled_lookups_never_exceed_one_fetch_per_endpoint() {
        let gate = Gate::new();
        let mut endpoints = Vec::new();
        for _ in 0..3 {
            endpoints.push(counting_endpoint(gate.clone()).await);
        }
        let d = discovery(Limits::default());
        for _round in 0..2 {
            let waiters: Vec<_> = endpoints
                .iter()
                .flat_map(|(addr, ..)| std::iter::repeat_n(*addr, 10))
                .map(|addr| {
                    let d = d.clone();
                    tokio::spawn(async move { d.fetch_cached(addr).await })
                })
                .collect();
            for (_, hits, _) in &endpoints {
                wait_until(hits, 1).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            waiters.iter().for_each(|w| w.abort());
        }
        let total: usize = endpoints.iter().map(|(_, _, max)| max.load(SeqCst)).sum();
        assert!(total <= 3, "{total} concurrent requests");
        assert!(endpoints.iter().all(|(_, _, max)| max.load(SeqCst) == 1));
        gate.release();
        for (addr, hits, _) in &endpoints {
            assert_eq!(d.fetch_cached(*addr).await, loaded());
            assert_eq!(hits.load(SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn cancellation_with_a_full_cache_is_not_permanently_busy() {
        let (a, a_hits) = serve(gated(Gate::new())).await;
        let (b, _) = serve(single()).await;
        let d = discovery(Limits { cache_cap: 1, fetch_timeout: Duration::from_millis(200), ..Limits::default() });
        let waiter = tokio::spawn({
            let d = d.clone();
            async move { d.fetch_cached(a).await }
        });
        wait_until(&a_hits, 1).await;
        waiter.abort();
        assert_eq!(d.fetch_cached(b).await, unreachable(Unreachable::Busy));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(d.fetch_cached(b).await, loaded());
    }

    #[tokio::test]
    async fn a_panicking_fetch_is_bad_response() {
        let joined = tokio::spawn(async { panic!("boom") }).await;
        assert_eq!(outcome(joined), unreachable(Unreachable::BadResponse));
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            std::io::Write::write(&mut *self.0.lock().unwrap(), buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Runs one ignored test of this module in a child process, with `env`.
    fn run_child(test: &str, env: &[(&str, &str)], remove: &[&str]) {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", test, "--ignored", "--test-threads=1"]);
        env.iter().for_each(|(k, v)| {
            cmd.env(k, v);
        });
        remove.iter().for_each(|k| {
            cmd.env_remove(k);
        });
        let out = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
        assert!(stdout.contains("1 passed"), "{stdout}");
    }

    /// In its own process: tracing's per-callsite interest cache is global,
    /// and tests on other threads race with a thread-local subscriber.
    #[test]
    fn logs_carry_no_endpoint_text() {
        run_child("models::tests::logs_child", &[], &[]);
    }

    #[test]
    #[ignore = "run by logs_carry_no_endpoint_text"]
    fn logs_child() {
        let log = Captured::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (a, b) = rt.block_on(async {
            let failing = Router::new()
                .route("/v1/models", get(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "MARKER-7f3a") }));
            let invalid = Router::new().route("/v1/models", get(|| async { r#"{"data": MARKER-7f3a"# }));
            let (a, _) = serve(failing).await;
            let (b, _) = serve(invalid).await;
            assert_eq!(fetch_once(a).await, unreachable(Unreachable::BadResponse));
            assert_eq!(fetch_once(b).await, unreachable(Unreachable::BadResponse));
            (a, b)
        });
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("bad-response"), "{text}");
        assert!(text.contains(&a.to_string()) && text.contains(&b.to_string()), "{text}");
        assert!(!text.contains("MARKER-7f3a"), "{text}");
    }

    /// `std::env::set_var` is `unsafe` under edition 2024 and the crate
    /// forbids `unsafe_code`, so the proxy variables go to a child process.
    #[test]
    fn proxy_env_is_ignored() {
        let proxy = "http://127.0.0.1:9";
        let env = [("HTTP_PROXY", proxy), ("http_proxy", proxy), ("ALL_PROXY", proxy), ("all_proxy", proxy)];
        run_child("models::tests::proxy_env_child", &env, &["NO_PROXY", "no_proxy"]);
    }

    #[tokio::test]
    #[ignore = "run by proxy_env_is_ignored"]
    async fn proxy_env_child() {
        let (addr, _) = serve(single()).await;
        assert_eq!(fetch_once(addr).await, loaded());
    }
}
