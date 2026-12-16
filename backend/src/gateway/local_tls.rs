//! The client TLS bundle a locally installed gateway package provisions, as
//! CLI `openshell gateway add --local` finds it (`package_managed_tls_dirs`
//! and `import_local_package_mtls_bundle` at OpenShell `6fbfad10`).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// The directories to look in, in order. `env` reads one environment variable.
pub fn dirs_from(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    if let Some(dir) = env("OPENSHELL_LOCAL_TLS_DIR") {
        return vec![PathBuf::from(dir)];
    }
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/opt/homebrew/var/openshell/tls"));
        dirs.push(PathBuf::from("/usr/local/var/openshell/tls"));
    }
    let state =
        env("XDG_STATE_HOME").map(PathBuf::from).or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".local/state")));
    if let Some(state) = state {
        dirs.push(state.join("openshell/tls"));
    }
    dirs
}

/// [`dirs_from`] on the process environment.
pub fn dirs_from_env() -> Vec<PathBuf> {
    dirs_from(|k| std::env::var_os(k))
}

/// A client TLS bundle. Its `Debug` output never contains the bytes.
pub struct TlsBundle {
    pub ca: Vec<u8>,
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

impl std::fmt::Debug for TlsBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsBundle").finish_non_exhaustive()
    }
}

/// The bundle of the first dir where `ca.crt`, `client/tls.crt` and
/// `client/tls.key` are all regular, non-empty files; `None` if none is.
pub fn find_bundle(dirs: &[PathBuf]) -> std::io::Result<Option<TlsBundle>> {
    for dir in dirs {
        let paths = [dir.join("ca.crt"), dir.join("client/tls.crt"), dir.join("client/tls.key")];
        if !paths.iter().all(|p| is_non_empty_file(p)) {
            continue;
        }
        let [ca, cert, key] = paths;
        return Ok(Some(TlsBundle { ca: std::fs::read(ca)?, cert: std::fs::read(cert)?, key: std::fs::read(key)? }));
    }
    Ok(None)
}

/// A regular, non-empty file (following links, as the CLI's `is_file`).
fn is_non_empty_file(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0)
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, fs};

    use super::*;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let m: HashMap<String, OsString> = vars.iter().map(|(k, v)| ((*k).to_owned(), OsString::from(v))).collect();
        move |k| m.get(k).cloned()
    }

    fn write_bundle(dir: &Path, key: Option<&[u8]>) {
        fs::create_dir_all(dir.join("client")).unwrap();
        fs::write(dir.join("ca.crt"), b"fake-ca-not-real").unwrap();
        fs::write(dir.join("client/tls.crt"), b"fake-cert-not-real").unwrap();
        if let Some(k) = key {
            fs::write(dir.join("client/tls.key"), k).unwrap();
        }
    }

    #[test]
    fn explicit_dir_wins() {
        let dirs = dirs_from(env(&[("OPENSHELL_LOCAL_TLS_DIR", "/x"), ("XDG_STATE_HOME", "/s"), ("HOME", "/h")]));
        assert_eq!(dirs, [PathBuf::from("/x")]);
    }

    #[test]
    fn xdg_state_then_home() {
        let dirs = dirs_from(env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")]));
        assert_eq!(dirs.last().unwrap(), &PathBuf::from("/s/openshell/tls"));
        assert!(!dirs.contains(&PathBuf::from("/h/.local/state/openshell/tls")));
        let dirs = dirs_from(env(&[("HOME", "/h")]));
        assert_eq!(dirs.last().unwrap(), &PathBuf::from("/h/.local/state/openshell/tls"));
        if cfg!(target_os = "macos") {
            assert_eq!(dirs[0], PathBuf::from("/opt/homebrew/var/openshell/tls"));
        } else {
            assert_eq!(dirs.len(), 1);
        }
        assert!(dirs_from(env(&[])).len() <= 2);
    }

    #[test]
    fn find_bundle_skips_incomplete_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let (d1, d2) = (tmp.path().join("one"), tmp.path().join("two"));
        write_bundle(&d1, None);
        write_bundle(&d2, Some(b"fake-key-not-real"));
        let b = find_bundle(&[tmp.path().join("missing"), d1, d2]).unwrap().unwrap();
        assert_eq!(b.ca, b"fake-ca-not-real");
        assert_eq!(b.cert, b"fake-cert-not-real");
        assert_eq!(b.key, b"fake-key-not-real");
        assert!(!format!("{b:?}").contains("fake"));
    }

    #[test]
    fn find_bundle_none_when_key_missing_or_empty() {
        let tmp = tempfile::tempdir().unwrap();
        write_bundle(tmp.path(), Some(b""));
        assert!(find_bundle(&[tmp.path().to_path_buf()]).unwrap().is_none());
        fs::remove_file(tmp.path().join("client/tls.key")).unwrap();
        fs::create_dir(tmp.path().join("client/tls.key")).unwrap();
        assert!(find_bundle(&[tmp.path().to_path_buf()]).unwrap().is_none(), "a directory is not a file");
        assert!(find_bundle(&[]).unwrap().is_none());
    }
}
