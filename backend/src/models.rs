//! Model discovery for the Providers page: which models a local inference
//! endpoint serves, read from its `/v1/models`, for allowlisted loopback
//! endpoints only.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;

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

#[cfg(test)]
mod tests {
    use clap::Parser;
    use serde_json::json;

    use super::*;
    use crate::config::Config;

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
}
