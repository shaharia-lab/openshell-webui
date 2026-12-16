//! OpenShell-managed containers on the local Docker engine, with live stats.

use std::{collections::HashMap, path::Path, time::Duration};

use serde::{Deserialize, Serialize};

use super::command::{self, RunFailure};

const MANAGED_FILTER: &str = "label=openshell.ai/managed-by=openshell";

/// Shown for a `DOCKER_HOST` that is not a plain socket or network address.
const HOST_NOT_SHOWN: &str = "(set to a value the WebUI does not show)";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub sandbox: String,
    /// The sandbox's workspace (`openshell.ai/sandbox-namespace` label).
    pub workspace: String,
    pub role: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cpu: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mem: String,
    #[serde(rename = "memPerc", skip_serializing_if = "String::is_empty")]
    pub mem_perc: String,
    #[serde(rename = "netIO", skip_serializing_if = "String::is_empty")]
    pub net_io: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub pids: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PsLine {
    #[serde(rename = "ID")]
    id: String,
    names: String,
    image: String,
    state: String,
    status: String,
    labels: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StatsLine {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "CPUPerc")]
    cpu_perc: String,
    mem_usage: String,
    mem_perc: String,
    #[serde(rename = "NetIO")]
    net_io: String,
    #[serde(rename = "PIDs")]
    pids: String,
}

/// The local Docker CLI, pointed at the same engine as the local gateway.
#[derive(Debug, Clone)]
pub struct Docker {
    /// The CLI to run: `docker` from `PATH`, or a test script.
    bin: String,
    /// `DOCKER_HOST` for the CLI when the WebUI's own environment has none.
    host: Option<String>,
}

impl Docker {
    /// Returns `None` when the docker CLI is not installed. Without a
    /// `DOCKER_HOST` in the environment, uses the one from the gateway's
    /// `gateway.env` in the CLI config directory.
    pub fn detect(config_dir: &Path) -> Option<Self> {
        if !command::exists("docker") {
            return None;
        }
        let host = match std::env::var("DOCKER_HOST") {
            Ok(h) if !h.is_empty() => None,
            _ => std::fs::read_to_string(config_dir.join("gateway.env")).ok().and_then(|env| docker_host(&env)),
        };
        Some(Self::with_bin("docker", host))
    }

    /// Runs `bin` as the docker CLI, with `host` as its `DOCKER_HOST`.
    pub fn with_bin(bin: impl Into<String>, host: Option<String>) -> Self {
        Self { bin: bin.into(), host }
    }

    fn env(&self) -> Vec<(&str, &str)> {
        self.host.as_deref().map(|h| vec![("DOCKER_HOST", h)]).unwrap_or_default()
    }

    async fn run(&self, args: &[&str]) -> Result<String, String> {
        command::output_with_env(&self.bin, args, &self.env()).await
    }

    /// The engine's version from `docker info`. Stderr is never kept.
    pub async fn server_version(&self, timeout: Duration) -> Result<String, RunFailure> {
        let out = command::run(&self.bin, &["info", "--format", "{{.ServerVersion}}"], &self.env(), timeout).await?;
        Ok(out.trim().to_owned())
    }

    /// The `DOCKER_HOST` the CLI uses, as `plain_address` shows it, or a
    /// fixed text when it has another form.
    pub fn display_host(&self) -> Option<String> {
        self.display_host_from(std::env::var("DOCKER_HOST").ok())
    }

    fn display_host_from(&self, env: Option<String>) -> Option<String> {
        let host = self.host.clone().or_else(|| env.filter(|h| !h.is_empty()))?;
        Some(plain_address(&host).unwrap_or_else(|| HOST_NOT_SHOWN.to_owned()))
    }

    /// Lists managed containers and adds stats for the running ones.
    pub async fn containers(&self) -> Result<Vec<Container>, String> {
        let ps = self.run(&["ps", "-a", "--filter", MANAGED_FILTER, "--format", "{{json .}}"]).await?;
        let mut list = parse_ps(&ps);
        let running: Vec<&str> = list.iter().filter(|c| c.state == "running").map(|c| c.id.as_str()).collect();
        if !running.is_empty() {
            let mut args = vec!["stats", "--no-stream", "--format", "{{json .}}"];
            args.extend(running);
            if let Ok(stats) = self.run(&args).await {
                apply_stats(&mut list, &stats);
            }
        }
        Ok(list)
    }
}

/// A Docker address rebuilt from the parts that hold no credentials: scheme
/// and path of a socket, or scheme, host and port of a network address.
/// `None` for anything else.
fn plain_address(host: &str) -> Option<String> {
    let (scheme, rest) = host.split_once("://")?;
    match scheme {
        // Not parsed as a URL: that would turn `//./pipe/x` into `//pipe/x`.
        "unix" | "npipe" => {
            let path = rest.split(['?', '#']).next().filter(|p| p.starts_with('/'))?;
            Some(format!("{scheme}://{path}"))
        }
        "tcp" | "ssh" => {
            let u = url::Url::parse(host).ok()?;
            let name = u.host_str().filter(|h| !h.is_empty())?;
            // An unescaped `/`, `?` or `#` in the user info ends the host
            // early: `name` would then be the user name, and the `@` is left over.
            if u[url::Position::AfterPort..].contains('@') {
                return None;
            }
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            Some(format!("{scheme}://{name}{port}"))
        }
        _ => None,
    }
}

fn docker_host(env_file: &str) -> Option<String> {
    env_file
        .lines()
        .find_map(|l| l.trim().strip_prefix("DOCKER_HOST="))
        .map(|v| v.trim_matches(['"', '\'']).to_owned())
        .filter(|v| !v.is_empty())
}

fn parse_ps(out: &str) -> Vec<Container> {
    out.lines()
        .filter_map(|l| serde_json::from_str::<PsLine>(l).ok())
        .map(|p| {
            let labels = parse_labels(&p.labels);
            Container {
                sandbox: labels.get("openshell.ai/sandbox-name").cloned().unwrap_or_default(),
                workspace: labels.get("openshell.ai/sandbox-namespace").cloned().unwrap_or_default(),
                role: labels.get("openshell.ai/isolation-role").cloned().unwrap_or_default(),
                id: p.id,
                name: p.names,
                image: p.image,
                state: p.state,
                status: p.status,
                ..Container::default()
            }
        })
        .collect()
}

fn apply_stats(list: &mut [Container], out: &str) {
    let stats: HashMap<String, StatsLine> =
        out.lines().filter_map(|l| serde_json::from_str::<StatsLine>(l).ok()).map(|s| (s.id.clone(), s)).collect();
    for c in list.iter_mut() {
        // `docker stats` prints short IDs; `docker ps` may too.
        if let Some(s) =
            stats.iter().find(|(id, _)| c.id.starts_with(id.as_str()) || id.starts_with(&c.id)).map(|(_, s)| s)
        {
            c.cpu.clone_from(&s.cpu_perc);
            c.mem.clone_from(&s.mem_usage);
            c.mem_perc.clone_from(&s.mem_perc);
            c.net_io.clone_from(&s.net_io);
            c.pids.clone_from(&s.pids);
        }
    }
}

fn parse_labels(s: &str) -> HashMap<String, String> {
    s.split(',').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_docker_host_from_gateway_env() {
        assert_eq!(
            docker_host("A=1\nDOCKER_HOST=\"unix:///run/docker.sock\"\n"),
            Some("unix:///run/docker.sock".into())
        );
        assert_eq!(docker_host("A=1"), None);
    }

    #[test]
    fn parses_ps_and_stats() {
        let ps = r#"{"ID":"abc123","Names":"sb-demo","Image":"ubuntu","State":"running","Status":"Up 2h","Labels":"openshell.ai/sandbox-name=demo,openshell.ai/sandbox-namespace=team,openshell.ai/isolation-role=workload"}
{"ID":"def456","Names":"sb-old","Image":"ubuntu","State":"exited","Status":"Exited","Labels":""}
garbage"#;
        let mut list = parse_ps(ps);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].sandbox, "demo");
        assert_eq!(list[0].role, "workload");
        assert_eq!(list[0].workspace, "team");

        apply_stats(
            &mut list,
            r#"{"ID":"abc123","CPUPerc":"1.5%","MemUsage":"10MiB / 1GiB","MemPerc":"1%","NetIO":"1kB / 2kB","PIDs":"7"}"#,
        );
        assert_eq!(list[0].cpu, "1.5%");
        assert_eq!(list[0].pids, "7");
        assert!(list[1].cpu.is_empty());
        let json = serde_json::to_value(&list[0]).unwrap();
        assert_eq!(json["memPerc"], "1%");
        assert!(serde_json::to_value(&list[1]).unwrap().get("cpu").is_none());
    }
}

#[cfg(all(test, unix))]
mod run_tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::local::command::RunFailure;

    fn script(dir: &tempfile::TempDir, body: &str) -> String {
        let path = dir.path().join("docker");
        command::write_script(&path, &format!("#!/bin/sh\n{body}\n"), 0o755);
        path.to_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn docker_info_reports_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let d = Docker::with_bin(script(&dir, r#"echo " 27.3.1 ""#), None);
        assert_eq!(d.server_version(Duration::from_secs(5)).await.unwrap(), "27.3.1");
    }

    #[tokio::test]
    async fn docker_info_failure_drops_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let d = Docker::with_bin(script(&dir, r#"echo "tcp://u:SENTINEL@h" >&2; exit 3"#), None);
        let err = d.server_version(Duration::from_secs(5)).await.unwrap_err();
        assert_eq!(err, RunFailure::Exited(Some(3)));
        assert!(!format!("{err:?}").contains("SENTINEL"));
    }

    #[tokio::test]
    async fn docker_info_times_out_and_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let d = Docker::with_bin(script(&dir, "exec sleep 30"), None);
        let t = Instant::now();
        assert_eq!(d.server_version(Duration::from_millis(200)).await.unwrap_err(), RunFailure::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn docker_host_is_passed_to_the_cli() {
        let dir = tempfile::tempdir().unwrap();
        let d = Docker::with_bin(script(&dir, r#"echo "$DOCKER_HOST""#), Some("unix:///tmp/fake.sock".into()));
        assert_eq!(d.server_version(Duration::from_secs(5)).await.unwrap(), "unix:///tmp/fake.sock");
    }

    #[tokio::test]
    async fn missing_binary_is_not_started() {
        let d = Docker::with_bin("/nonexistent/docker", None);
        assert_eq!(d.server_version(Duration::from_secs(5)).await.unwrap_err(), RunFailure::NotStarted);
    }

    fn shown(host: &str) -> String {
        Docker::with_bin("docker", Some(host.into())).display_host_from(None).unwrap()
    }

    #[test]
    fn display_host_source() {
        let d = Docker::with_bin("docker", None);
        assert_eq!(d.display_host_from(None), None);
        assert_eq!(d.display_host_from(Some(String::new())), None, "empty env is unset");
        assert_eq!(d.display_host_from(Some("tcp://h:2376".into())), Some("tcp://h:2376".into()));
        // The CLI gets `host` as its DOCKER_HOST, over the inherited one.
        let d = Docker::with_bin("docker", Some("unix:///run/docker.sock".into()));
        assert_eq!(d.display_host_from(Some("tcp://h:2376".into())), Some("unix:///run/docker.sock".into()));
    }

    #[test]
    fn display_host_keeps_plain_addresses() {
        for host in [
            "unix:///var/run/docker.sock",
            "unix:///home/a@b/docker.sock",
            "npipe:////./pipe/docker_engine",
            "tcp://host:2375",
            "tcp://[::1]:2375",
            "ssh://box",
        ] {
            assert_eq!(shown(host), host);
        }
    }

    #[test]
    fn display_host_keeps_only_scheme_host_port_and_socket_path() {
        assert_eq!(shown("ssh://me:pw@box"), "ssh://box");
        assert_eq!(shown("tcp://u:p@h:2376/path?q=1#f"), "tcp://h:2376");
        assert_eq!(shown("ssh://me@box:22?q=1"), "ssh://box:22");
        assert_eq!(shown("tcp://h:2376#f"), "tcp://h:2376");
        assert_eq!(shown("unix:///run/docker.sock?q=1#f"), "unix:///run/docker.sock");
        assert_eq!(shown("unix:///run/docker.sock#f"), "unix:///run/docker.sock");
        assert_eq!(shown("npipe:////./pipe/docker_engine?q=1"), "npipe:////./pipe/docker_engine");
    }

    #[test]
    fn display_host_never_returns_other_values() {
        for host in [
            "not a url",
            "weird u@h",
            "SECRET",
            "host:2375",
            "http://u:p@h/",
            "fd://SECRET",
            "data:SECRET",
            "tcp:SECRET",
            "tcp://",
            "tcp://h:SECRET",
            "unix:SECRET",
            "unix://u:p@/run/docker.sock",
            "unix://u:p@h/run/docker.sock",
            // An unescaped `/`, `?` or `#` in the password ends the host early,
            // so the parsed "host" is the user name.
            "tcp://SECRET/pw@h:2375",
            "tcp://SECRET:1/pw@h:2375",
            "ssh://SECRET?pw@h",
            "ssh://SECRET#pw@h",
        ] {
            assert_eq!(shown(host), HOST_NOT_SHOWN, "{host}");
        }
    }
}
