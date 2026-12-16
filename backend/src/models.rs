//! Model discovery for the Providers page: which models a local inference
//! endpoint serves, read from its `/v1/models`, for allowlisted loopback
//! endpoints only.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;

use crate::proto::{
    api::ProviderProfile,
    openshell::sandbox::v1::{NetworkAccessPreset, NetworkEndpoint},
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
    #[allow(dead_code)] // read by the fetch and lookup added below
    limits: Limits,
}

impl ModelDiscovery {
    pub fn new(allow: Vec<SocketAddr>) -> Self {
        Self::with_limits(allow, Limits::default())
    }

    #[doc(hidden)]
    pub fn with_limits(allow: Vec<SocketAddr>, limits: Limits) -> Self {
        Self { allow, limits }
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

fn segments_match(glob: &[&str], path: &[&str]) -> bool {
    match glob.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments_match(rest, &path[skip..])),
        Some((seg, rest)) => {
            path.split_first().is_some_and(|(p, path_rest)| segment_matches(seg, p) && segments_match(rest, path_rest))
        }
    }
}

/// `*` matches any run of characters within one segment.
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
}
