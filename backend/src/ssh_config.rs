//! The WebUI's `openshell sandbox ssh-config`: the CLI's `render_ssh_config`
//! text and its known-hosts pin path, as pure text. Makes no gateway call.
//!
//! Ported from OpenShell `openshell-cli/src/ssh.rs` (`render_ssh_config`),
//! `openshell-core/src/ssh_host_key.rs` (`KnownHostsPin`) and
//! `openshell-core/src/forward.rs` (`shell_escape`). The only intended
//! difference is the executable: the caller passes the `openshell` found on
//! `PATH` (not resolved through symlinks) instead of the running binary.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

/// Why no SSH config can be rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The pin path would be relative, or contains text `ssh` would expand
    /// or cut short (`"`, a newline, `${`, or `\` where it is not the
    /// separator).
    UnusablePath,
    /// The executable's path holds a newline, which ends the `ProxyCommand`
    /// line, or `\'`, which `ssh` can read as an escaped quote and then
    /// refuses the whole file.
    UnusableExe,
}

/// Shell-escapes a value for use inside a `ProxyCommand`.
pub fn shell_escape(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    let safe = value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'/' | b'-' | b'_'));
    if safe {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// `openshell-<sandbox>.<workspace>`: the `Host` alias and `HostKeyAlias`.
pub fn host_alias(sandbox: &str, workspace: &str) -> String {
    format!("openshell-{sandbox}.{workspace}")
}

/// `<config dir>/known_hosts/<gateway>/<alias>`, with the gateway name
/// flattened to one directory name.
pub fn pin_path(config_dir: &Path, gateway: &str, sandbox: &str, workspace: &str) -> Result<PathBuf, Error> {
    let config_dir = std::path::absolute(config_dir).map_err(|_| Error::UnusablePath)?;
    let alias = host_alias(sandbox, workspace);
    let gateway = gateway.replace(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-' | '_'), "_");
    let is_one_component = |name: &str| Path::new(name).file_name() == Some(name.as_ref());
    if !is_one_component(&gateway) || !is_one_component(&alias) {
        return Err(Error::UnusablePath);
    }
    let path = config_dir.join("known_hosts").join(&gateway).join(&alias);
    let expands_or_breaks = |text: &str| {
        text.contains(['"', '\n']) || text.contains("${") || (MAIN_SEPARATOR != '\\' && text.contains('\\'))
    };
    let usable =
        path.is_absolute() && path.file_name().is_some() && path.to_str().is_some_and(|t| !expands_or_breaks(t));
    if usable { Ok(path) } else { Err(Error::UnusablePath) }
}

/// The CLI's SSH config block for a sandbox of a registered gateway.
pub fn render(exe: &str, config_dir: &Path, gateway: &str, sandbox: &str, workspace: &str) -> Result<String, Error> {
    let pin = pin_path(config_dir, gateway, sandbox, workspace)?;
    if exe.contains('\n') || exe.contains("\\'") {
        return Err(Error::UnusableExe);
    }
    // `ssh` expands `%` tokens in UserKnownHostsFile and ProxyCommand.
    let ssh_path = pin.display().to_string().replace('%', "%%");
    let esc = |v: &str| shell_escape(v).replace('%', "%%");
    let proxy_cmd = format!(
        "{} ssh-proxy --gateway-name {} --name {} --workspace {} --known-hosts {}",
        esc(exe),
        esc(gateway),
        esc(sandbox),
        esc(workspace),
        shell_escape(&ssh_path),
    );
    let alias = host_alias(sandbox, workspace);
    Ok(format!(
        "Host {alias}\n    User sandbox\n    StrictHostKeyChecking yes\n    UserKnownHostsFile \"{ssh_path}\"\n    GlobalKnownHostsFile /dev/null\n    HostKeyAlias {alias}\n    HostKeyAlgorithms ssh-ed25519\n    VerifyHostKeyDNS no\n    UpdateHostKeys no\n    ControlMaster no\n    ControlPath none\n    ControlPersist no\n    LogLevel ERROR\n    ServerAliveInterval 15\n    ServerAliveCountMax 3\n    ProxyCommand {proxy_cmd}\n"
    ))
}

/// The CLI command that prints the same block on another machine.
pub fn cli_command(gateway: &str, workspace: &str, sandbox: &str) -> String {
    format!(
        "openshell -g {} --workspace {} sandbox ssh-config {}",
        shell_escape(gateway),
        shell_escape(workspace),
        shell_escape(sandbox)
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn golden_plain() {
        assert_eq!(
            render("/usr/local/bin/openshell", Path::new("/home/u/.config/openshell"), "my-gw", "demo", "beta").unwrap(),
            "Host openshell-demo.beta
    User sandbox
    StrictHostKeyChecking yes
    UserKnownHostsFile \"/home/u/.config/openshell/known_hosts/my-gw/openshell-demo.beta\"
    GlobalKnownHostsFile /dev/null
    HostKeyAlias openshell-demo.beta
    HostKeyAlgorithms ssh-ed25519
    VerifyHostKeyDNS no
    UpdateHostKeys no
    ControlMaster no
    ControlPath none
    ControlPersist no
    LogLevel ERROR
    ServerAliveInterval 15
    ServerAliveCountMax 3
    ProxyCommand /usr/local/bin/openshell ssh-proxy --gateway-name my-gw --name demo --workspace beta --known-hosts /home/u/.config/openshell/known_hosts/my-gw/openshell-demo.beta
"
        );
    }

    #[test]
    fn golden_quoting() {
        let text = render(
            "/opt/open shell/50%/openshell",
            Path::new("/home/o'brien 100%/.config/openshell"),
            "my-gw",
            "demo",
            "beta",
        )
        .unwrap();
        assert!(
            text.contains(
                "    UserKnownHostsFile \"/home/o'brien 100%%/.config/openshell/known_hosts/my-gw/openshell-demo.beta\"\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "    ProxyCommand '/opt/open shell/50%%/openshell' ssh-proxy --gateway-name my-gw --name demo --workspace beta --known-hosts '/home/o'\"'\"'brien 100%%/.config/openshell/known_hosts/my-gw/openshell-demo.beta'\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn shell_escape_matches_upstream() {
        assert_eq!(shell_escape(""), "''");
        assert_eq!(shell_escape("a.b/c-d_e"), "a.b/c-d_e");
        assert_eq!(shell_escape("a b"), "'a b'");
        assert_eq!(shell_escape("o'b"), "'o'\"'\"'b'");
    }

    #[test]
    fn unusable_config_path_is_refused() {
        for dir in ["/home/a\"b/openshell", "/home/a\nb/openshell", "/home/${HOME}/openshell", "/home/a\\b/openshell"] {
            assert_eq!(
                render("openshell", Path::new(dir), "my-gw", "demo", "beta"),
                Err(Error::UnusablePath),
                "{dir:?}"
            );
        }
    }

    #[test]
    fn unusable_exe_path_is_refused() {
        for exe in ["/opt/a\nb/openshell", "/opt/a\n    ProxyCommand evil/openshell", "/opt/a\\'b/openshell"] {
            assert_eq!(render(exe, Path::new("/c"), "my-gw", "demo", "beta"), Err(Error::UnusableExe), "{exe:?}");
        }
    }

    #[test]
    fn gateway_names_are_flattened_to_one_directory() {
        let p = pin_path(Path::new("/c"), "a b", "demo", "beta").unwrap();
        assert_eq!(p, Path::new("/c/known_hosts/a_b/openshell-demo.beta"));
        assert_eq!(pin_path(Path::new("/c"), "..", "demo", "beta"), Err(Error::UnusablePath));
    }

    #[test]
    fn cli_command_form() {
        assert_eq!(cli_command("my-gw", "beta", "demo"), "openshell -g my-gw --workspace beta sandbox ssh-config demo");
    }

    #[cfg(unix)]
    #[test]
    fn ssh_parses_the_block() {
        if crate::local::command::which("ssh").is_none() {
            eprintln!("skipped: no ssh binary on PATH");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let config_dir = tmp.path().join("o'brien config home/openshell");
        let pin = pin_path(&config_dir, "my-gw", "demo", "beta").unwrap();
        let file = tmp.path().join("ssh_config");
        std::fs::write(&file, render("/usr/bin/openshell", &config_dir, "my-gw", "demo", "beta").unwrap()).unwrap();

        // `-F` makes ssh read only this file, never ~/.ssh/config.
        let out = std::process::Command::new("ssh")
            .arg("-F")
            .arg(&file)
            .args(["-G", "openshell-demo.beta"])
            .output()
            .unwrap();
        let effective = String::from_utf8(out.stdout).unwrap();
        for line in [
            "stricthostkeychecking true".to_owned(),
            "hostkeyalias openshell-demo.beta".to_owned(),
            "globalknownhostsfile /dev/null".to_owned(),
            format!("userknownhostsfile {}", pin.display()),
        ] {
            assert!(effective.lines().any(|l| l == line), "{line}\n{effective}");
        }
        let proxy = effective.lines().find_map(|l| l.strip_prefix("proxycommand ")).unwrap();
        assert!(
            proxy.ends_with(&format!(
                " ssh-proxy --gateway-name my-gw --name demo --workspace beta --known-hosts {}",
                shell_escape(&pin.display().to_string())
            )),
            "{proxy}"
        );
    }

    /// Every other special character reaches `ssh` unchanged, so it is not
    /// refused.
    #[cfg(unix)]
    #[test]
    fn ssh_parses_unusual_exe_paths() {
        if crate::local::command::which("ssh").is_none() {
            eprintln!("skipped: no ssh binary on PATH");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ssh_config");
        for part in ["a b", "50%", "o'brien", "a\"b", "a\\b", "a\rb", "a\tb", "a\u{1}b", "a #b", "${HOME}"] {
            let exe = format!("/opt/{part}/openshell");
            let text = render(&exe, Path::new("/c"), "my-gw", "demo", "beta").unwrap();
            std::fs::write(&file, &text).unwrap();
            let out = std::process::Command::new("ssh")
                .arg("-F")
                .arg(&file)
                .args(["-G", "openshell-demo.beta"])
                .output()
                .unwrap();
            let effective = String::from_utf8(out.stdout).unwrap();
            let sent = text.lines().find_map(|l| l.strip_prefix("    ProxyCommand ")).unwrap();
            assert!(effective.contains(&format!("\nproxycommand {sent}\n")), "{exe:?}\n{effective}");
        }
    }
}
