//! Runs local CLIs (docker, journalctl, brew) with a timeout.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::process::Command;

const TIMEOUT: Duration = Duration::from_secs(20);

/// Runs `bin args...` and returns stdout. On failure the error carries stderr.
pub async fn output(bin: &str, args: &[&str]) -> Result<String, String> {
    output_with_env(bin, args, &[]).await
}

/// Like [`output`], with extra environment variables for the child.
pub async fn output_with_env(bin: &str, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let run = Command::new(bin).args(args).envs(env.iter().copied()).kill_on_drop(true).output();
    let out = tokio::time::timeout(TIMEOUT, run)
        .await
        .map_err(|_| format!("{bin} timed out"))?
        .map_err(|e| format!("{bin}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if err.is_empty() { format!("{bin} exited with {}", out.status) } else { err })
    }
}

/// Why [`run`] produced no output. Carries no stderr: a CLI's error text can
/// hold hosts, user names and paths, so callers map this to a fixed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunFailure {
    /// The binary could not be started (missing, not executable).
    NotStarted,
    /// It did not finish within the timeout and was killed.
    TimedOut,
    /// It exited unsuccessfully; `None` when killed by a signal.
    Exited(Option<i32>),
}

/// Runs `bin args...` with extra environment variables and returns stdout.
/// The child is killed when `timeout` passes. Stderr is discarded.
pub async fn run(bin: &str, args: &[&str], env: &[(&str, &str)], timeout: Duration) -> Result<String, RunFailure> {
    let child = Command::new(bin)
        .args(args)
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(timeout, child)
        .await
        .map_err(|_| RunFailure::TimedOut)?
        .map_err(|_| RunFailure::NotStarted)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(RunFailure::Exited(out.status.code()))
    }
}

/// The first `PATH` entry holding an executable regular file named `bin`.
/// Runs no shell. Relative `PATH` entries are skipped. Symlinks are followed
/// to check the target but the returned path is the link itself, so a package
/// manager upgrade does not invalidate a path someone saved.
pub fn which(bin: &str) -> Option<PathBuf> {
    which_in(&std::env::var_os("PATH")?, bin)
}

fn which_in(paths: &OsStr, bin: &str) -> Option<PathBuf> {
    std::env::split_paths(paths).filter(|dir| dir.is_absolute()).map(|dir| dir.join(bin)).find(|p| is_executable(p))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// Whether `bin` resolves on `PATH`.
pub fn exists(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file()))
}

/// Writes a test script with `mode`. A child `sh` writes it, so this process
/// never holds a write handle that a test thread's fork could inherit; running
/// the script would otherwise fail at random with "Text file busy".
#[cfg(all(test, unix))]
pub(crate) fn write_script(path: &Path, body: &str, mode: u32) {
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"printf '%s' "$1" > "$2" && chmod "$3" "$2""#)
        .arg("sh")
        .arg(body)
        .arg(path)
        .arg(format!("{mode:o}"))
        .status()
        .unwrap();
    assert!(status.success(), "could not write {}", path.display());
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;

    use super::*;

    fn write_exec(path: &Path, body: &str, mode: u32) {
        write_script(path, body, mode);
    }

    #[test]
    fn which_needs_an_absolute_executable_file() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        write_exec(&a.path().join("tool"), "#!/bin/sh\n", 0o644);
        std::fs::create_dir(b.path().join("tool")).unwrap();
        write_exec(&c.path().join("tool"), "#!/bin/sh\n", 0o755);

        let only = |dirs: &[&Path]| std::env::join_paths(dirs).unwrap();
        assert_eq!(which_in(&only(&[a.path()]), "tool"), None, "not executable");
        assert_eq!(which_in(&only(&[b.path()]), "tool"), None, "a directory");
        assert_eq!(which_in(&only(&[a.path(), b.path(), c.path()]), "tool"), Some(c.path().join("tool")));
        // A relative entry such as "." is skipped even when it holds the binary.
        assert_eq!(which_in(&only(&[Path::new(".")]), "Cargo.toml"), None);
    }

    #[tokio::test]
    async fn run_returns_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("ok");
        write_exec(&bin, "#!/bin/sh\necho \"$GREETING\"\n", 0o755);
        let out = run(bin.to_str().unwrap(), &[], &[("GREETING", "hi")], Duration::from_secs(5)).await;
        assert_eq!(out.unwrap(), "hi\n");
    }
}
