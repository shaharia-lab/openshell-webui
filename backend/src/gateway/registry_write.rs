//! Writes the OpenShell CLI gateway registry. The only code that changes
//! `$XDG_CONFIG_HOME/openshell`.
//!
//! Every mutation goes through a [`RegistryTxn`], which holds the
//! registry-wide lock (shared or exclusive) and the gateway's own lock until
//! it is dropped. Writes are atomic (temp file + rename in the same directory)
//! and refuse to go through a symbolic link anywhere from the config root down.
//! Races with other local processes that swap in a link between the check and
//! the write are not prevented (documented in `security.md`).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::http::StatusCode;

use super::registry::is_gateway_name;
use crate::error::ApiError;

/// A file inside a gateway's directory that the WebUI may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayFile {
    Metadata,
    OidcToken,
    LoginPromptMarker,
    MtlsCa,
    MtlsCert,
    MtlsKey,
}

impl GatewayFile {
    pub const ALL: [GatewayFile; 6] = [
        GatewayFile::Metadata,
        GatewayFile::OidcToken,
        GatewayFile::LoginPromptMarker,
        GatewayFile::MtlsCa,
        GatewayFile::MtlsCert,
        GatewayFile::MtlsKey,
    ];

    /// The path relative to the gateway directory, as the CLI lays it out.
    pub fn relative_path(self) -> &'static str {
        match self {
            GatewayFile::Metadata => "metadata.json",
            GatewayFile::OidcToken => "oidc_token.json",
            GatewayFile::LoginPromptMarker => "oidc_login_prompt_required",
            GatewayFile::MtlsCa => "mtls/ca.crt",
            GatewayFile::MtlsCert => "mtls/tls.crt",
            GatewayFile::MtlsKey => "mtls/tls.key",
        }
    }

    /// The file mode: 0600 for secrets and the login marker, else 0644.
    fn mode(self) -> u32 {
        match self {
            GatewayFile::OidcToken | GatewayFile::LoginPromptMarker | GatewayFile::MtlsKey => 0o600,
            GatewayFile::Metadata | GatewayFile::MtlsCa | GatewayFile::MtlsCert => 0o644,
        }
    }

    fn in_mtls(self) -> bool {
        matches!(self, GatewayFile::MtlsCa | GatewayFile::MtlsCert | GatewayFile::MtlsKey)
    }
}

/// Why a registry write was refused. Texts never contain a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryWriteError {
    NotWritable,
    NotFound,
    Exists,
    LeftoverCredentials,
    Symlink,
    InvalidName,
    Io,
    NotExclusive,
}

impl RegistryWriteError {
    pub fn text(self) -> &'static str {
        match self {
            RegistryWriteError::NotWritable => "the OpenShell CLI configuration is not writable by the WebUI",
            RegistryWriteError::InvalidName => "invalid gateway name",
            RegistryWriteError::Exists => "a gateway with this name already exists",
            RegistryWriteError::LeftoverCredentials => {
                "files of an earlier gateway with this name are left in its directory in the OpenShell CLI configuration \
                 and may hold its sign-in tokens; delete oidc_token.json, oidc_login_prompt_required, edge_token and \
                 cf_token there, then add the gateway again"
            }
            RegistryWriteError::NotFound => "gateway is not registered",
            RegistryWriteError::Symlink => {
                "refusing to write through a symbolic link in the OpenShell CLI configuration"
            }
            RegistryWriteError::Io => "could not update the OpenShell CLI configuration",
            RegistryWriteError::NotExclusive => "internal error: registry transaction is not exclusive",
        }
    }

    pub fn status(self) -> StatusCode {
        match self {
            RegistryWriteError::NotWritable => StatusCode::FORBIDDEN,
            RegistryWriteError::InvalidName => StatusCode::BAD_REQUEST,
            RegistryWriteError::Exists | RegistryWriteError::LeftoverCredentials | RegistryWriteError::Symlink => {
                StatusCode::CONFLICT
            }
            RegistryWriteError::NotFound => StatusCode::NOT_FOUND,
            RegistryWriteError::Io | RegistryWriteError::NotExclusive => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl std::fmt::Display for RegistryWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

impl From<RegistryWriteError> for ApiError {
    fn from(e: RegistryWriteError) -> Self {
        ApiError::new(e.status(), e.text())
    }
}

type WResult<T> = Result<T, RegistryWriteError>;

/// Upper bound on the `metadata.json` bytes hashed by [`RegistryWriter::fingerprint`].
const MAX_METADATA_BYTES: u64 = 64 * 1024;
const ACTIVE_GATEWAY: &str = "active_gateway";
const GATEWAYS: &str = "gateways";

/// What the CLI's `gateway remove` deletes in the gateway directory besides
/// `metadata.json`: the OIDC token, its login marker, and the edge token with
/// its legacy name.
const CLI_CREDENTIALS: [&str; 4] = ["oidc_token.json", "oidc_login_prompt_required", "edge_token", "cf_token"];

/// The removal unregistered the gateway but could not delete everything else.
pub const REMOVE_INCOMPLETE: &str = "the gateway was removed, but some of its files could not be deleted and may still hold sign-in tokens; delete them in the gateway's directory in the OpenShell CLI configuration";

/// An I/O failure: logs the path and the error kind, never file contents.
fn io_err(path: &Path, e: &std::io::Error) -> RegistryWriteError {
    tracing::warn!(path = %path.display(), kind = ?e.kind(), "OpenShell CLI registry update failed");
    RegistryWriteError::Io
}

/// Refuses when any of `paths` (outermost first) is a symbolic link. Paths
/// that do not exist are fine (the ones below them cannot exist either).
fn check_no_symlinks(paths: &[PathBuf]) -> WResult<()> {
    for p in paths {
        match std::fs::symlink_metadata(p) {
            Ok(md) if md.file_type().is_symlink() => return Err(RegistryWriteError::Symlink),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(io_err(p, &e)),
        }
    }
    Ok(())
}

/// Creates `dir` with mode 0700; an existing directory is fine.
fn create_dir_0700(dir: &Path) -> WResult<()> {
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    match b.create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match std::fs::symlink_metadata(dir) {
            Ok(md) if md.file_type().is_symlink() => Err(RegistryWriteError::Symlink),
            Ok(md) if md.is_dir() => Ok(()),
            Ok(_) => Err(io_err(dir, &e)),
            Err(e) => Err(io_err(dir, &e)),
        },
        Err(e) => Err(io_err(dir, &e)),
    }
}

/// A temp-file name next to `target`.
fn temp_path(target: &Path) -> PathBuf {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    target.with_file_name(format!(".{name}.tmp-{}", &crate::state::random_token()[..16]))
}

/// Writes `bytes` to `target` atomically with `mode`: a new temp file in the
/// same directory (mode set before any byte), `sync_all`, then `rename`.
fn atomic_write(target: &Path, bytes: &[u8], mode: u32) -> WResult<()> {
    use std::io::Write;
    let tmp = temp_path(target);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let mut file = opts.open(&tmp).map_err(|e| io_err(&tmp, &e))?;
    let result = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, target)
    })();
    drop(file);
    result.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_err(target, &e)
    })
}

/// Removes a file; an absent one is success.
fn remove_file(path: &Path) -> WResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(path, &e)),
    }
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|md| md.file_type().is_file())
}

struct Shared {
    root: PathBuf,
    registry: Arc<tokio::sync::RwLock<()>>,
    gateways: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// The registry writer. Cheap to clone; clones share the locks.
#[derive(Clone)]
pub struct RegistryWriter {
    shared: Arc<Shared>,
}

impl RegistryWriter {
    pub fn new(config_dir: PathBuf) -> Self {
        Self {
            shared: Arc::new(Shared {
                root: config_dir,
                registry: Arc::default(),
                gateways: std::sync::Mutex::default(),
            }),
        }
    }

    fn root(&self) -> &Path {
        &self.shared.root
    }

    fn gateways_dir(&self) -> PathBuf {
        self.root().join(GATEWAYS)
    }

    fn gateway_dir(&self, name: &str) -> PathBuf {
        self.gateways_dir().join(name)
    }

    /// The chain of paths from the config root down to `rel` inside `name`'s
    /// directory (or down to the gateway directory when `rel` is `None`).
    fn chain(&self, name: &str, file: Option<GatewayFile>) -> Vec<PathBuf> {
        let dir = self.gateway_dir(name);
        let mut v = vec![self.root().to_path_buf(), self.gateways_dir(), dir.clone()];
        if let Some(f) = file {
            if f.in_mtls() {
                v.push(dir.join("mtls"));
            }
            v.push(dir.join(f.relative_path()));
        }
        v
    }

    /// The writable probe: refuses symlinked root or `gateways/`, creates
    /// `gateways/` (0700) only under an existing root, then creates and
    /// removes a temp file in it.
    fn probe(&self) -> WResult<()> {
        check_no_symlinks(&[self.root().to_path_buf(), self.gateways_dir()])?;
        if !self.root().is_dir() {
            return Err(RegistryWriteError::NotWritable);
        }
        let gws = self.gateways_dir();
        create_dir_0700(&gws).map_err(|e| match e {
            RegistryWriteError::Symlink => e,
            _ => RegistryWriteError::NotWritable,
        })?;
        let tmp = gws.join(format!(".webui-probe-{}", &crate::state::random_token()[..16]));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => {
                drop(f);
                let _ = std::fs::remove_file(&tmp);
                Ok(())
            }
            Err(_) => Err(RegistryWriteError::NotWritable),
        }
    }

    /// True when the WebUI can write the registry. Runs the symlink check and
    /// the probe on every call.
    pub fn is_writable(&self) -> bool {
        self.probe().is_ok()
    }

    /// True when `file` of gateway `name` is a regular file and nothing on
    /// its path is a symbolic link.
    pub fn exists(&self, name: &str, file: GatewayFile) -> bool {
        if !is_gateway_name(name) {
            return false;
        }
        let chain = self.chain(name, Some(file));
        check_no_symlinks(&chain).is_ok() && chain.last().is_some_and(|p| is_regular_file(p))
    }

    /// The registration identity: lowercase hex SHA-256 of the `metadata.json`
    /// bytes. `None` when it is missing, not a regular file, reached through a
    /// symbolic link, larger than 64 KiB, or unreadable.
    pub fn fingerprint(&self, name: &str) -> Option<String> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        if !self.exists(name, GatewayFile::Metadata) {
            return None;
        }
        let path = self.gateway_dir(name).join(GatewayFile::Metadata.relative_path());
        let mut bytes = Vec::new();
        std::fs::File::open(&path).ok()?.take(MAX_METADATA_BYTES + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_METADATA_BYTES {
            return None;
        }
        Some(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
    }

    fn gateway_lock(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.shared.gateways.lock().expect("registry lock map poisoned");
        // Forget locks nobody holds or waits for, so the map stays small.
        map.retain(|_, m| Arc::strong_count(m) > 1);
        map.entry(name.to_owned()).or_default().clone()
    }

    /// A transaction on `name` that shares the registry with other gateways'
    /// transactions: for writes inside one existing gateway directory.
    pub async fn transaction(&self, name: &str) -> RegistryTxn {
        let registry = RegistryGuard::Shared(self.shared.registry.clone().read_owned().await);
        let gateway = self.gateway_lock(name).lock_owned().await;
        RegistryTxn { writer: self.clone(), name: name.to_owned(), _gateway: gateway, registry }
    }

    /// A transaction on `name` that holds the whole registry: for creating
    /// and removing gateways and changing `active_gateway`.
    pub async fn transaction_exclusive(&self, name: &str) -> RegistryTxn {
        let registry = RegistryGuard::Exclusive(self.shared.registry.clone().write_owned().await);
        let gateway = self.gateway_lock(name).lock_owned().await;
        RegistryTxn { writer: self.clone(), name: name.to_owned(), _gateway: gateway, registry }
    }
}

enum RegistryGuard {
    Shared(#[allow(dead_code)] tokio::sync::OwnedRwLockReadGuard<()>),
    Exclusive(#[allow(dead_code)] tokio::sync::OwnedRwLockWriteGuard<()>),
}

/// A guard over one gateway's files; see the module docs. Locks are released
/// when it is dropped.
pub struct RegistryTxn {
    writer: RegistryWriter,
    name: String,
    _gateway: tokio::sync::OwnedMutexGuard<()>,
    registry: RegistryGuard,
}

impl RegistryTxn {
    pub fn name(&self) -> &str {
        &self.name
    }

    fn valid_name(&self) -> WResult<()> {
        if is_gateway_name(&self.name) { Ok(()) } else { Err(RegistryWriteError::InvalidName) }
    }

    fn exclusive(&self) -> WResult<()> {
        match self.registry {
            RegistryGuard::Exclusive(_) => Ok(()),
            RegistryGuard::Shared(_) => Err(RegistryWriteError::NotExclusive),
        }
    }

    fn dir(&self) -> PathBuf {
        self.writer.gateway_dir(&self.name)
    }

    fn try_write(&self, file: GatewayFile, bytes: &[u8]) -> WResult<()> {
        self.valid_name()?;
        check_no_symlinks(&self.writer.chain(&self.name, Some(file)))?;
        self.writer.probe()?;
        let dir = self.dir();
        if !dir.is_dir() {
            return Err(RegistryWriteError::NotFound);
        }
        if file.in_mtls() {
            create_dir_0700(&dir.join("mtls"))?;
        }
        atomic_write(&dir.join(file.relative_path()), bytes, file.mode())
    }

    /// Writes one file atomically. Never creates the gateway directory
    /// (`NotFound`); creates `mtls/` for the mTLS files.
    pub fn write(&self, file: GatewayFile, bytes: &[u8]) -> Result<(), ApiError> {
        Ok(self.try_write(file, bytes)?)
    }

    fn try_remove(&self, file: GatewayFile) -> WResult<()> {
        self.valid_name()?;
        check_no_symlinks(&self.writer.chain(&self.name, Some(file)))?;
        self.writer.probe()?;
        remove_file(&self.dir().join(file.relative_path()))
    }

    /// Removes one file; an absent file is success.
    pub fn remove(&self, file: GatewayFile) -> Result<(), ApiError> {
        Ok(self.try_remove(file)?)
    }

    pub fn exists(&self, file: GatewayFile) -> bool {
        self.writer.exists(&self.name, file)
    }

    pub fn fingerprint(&self) -> Option<String> {
        self.writer.fingerprint(&self.name)
    }

    fn try_create_gateway(&self) -> WResult<()> {
        self.valid_name()?;
        self.exclusive()?;
        check_no_symlinks(&self.writer.chain(&self.name, None))?;
        self.writer.probe()?;
        let dir = self.dir();
        let meta = dir.join(GatewayFile::Metadata.relative_path());
        if std::fs::symlink_metadata(&meta).is_ok() {
            return Err(RegistryWriteError::Exists);
        }
        // The new registration would sign in with the old one's token.
        for p in CLI_CREDENTIALS.map(|f| dir.join(f)) {
            match std::fs::symlink_metadata(&p) {
                Ok(_) => return Err(RegistryWriteError::LeftoverCredentials),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io_err(&p, &e)),
            }
        }
        create_dir_0700(&dir)
    }

    /// Creates the gateway directory (0700) if missing. `Exists` only when
    /// `metadata.json` exists; `LeftoverCredentials` when it does not but a
    /// file in [`CLI_CREDENTIALS`] does. Exclusive transactions only.
    pub fn create_gateway(&self) -> Result<(), ApiError> {
        Ok(self.try_create_gateway()?)
    }

    fn active_path(&self) -> PathBuf {
        self.writer.root().join(ACTIVE_GATEWAY)
    }

    fn try_remove_gateway(&self) -> WResult<()> {
        self.valid_name()?;
        self.exclusive()?;
        let mut chain = self.writer.chain(&self.name, None);
        check_no_symlinks(&chain)?;
        chain.truncate(1);
        chain.push(self.active_path());
        check_no_symlinks(&chain)?;
        self.writer.probe()?;
        let dir = self.dir();
        match std::fs::symlink_metadata(&dir) {
            Ok(md) if md.is_dir() => {}
            Ok(_) => return Err(RegistryWriteError::NotFound),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(RegistryWriteError::NotFound),
            Err(e) => return Err(io_err(&dir, &e)),
        }
        std::fs::remove_dir_all(&dir).map_err(|e| io_err(&dir, &e))?;
        let active = self.active_path();
        let names_it = std::fs::read_to_string(&active).is_ok_and(|s| s.trim() == self.name);
        if names_it {
            remove_file(&active)?;
        }
        Ok(())
    }

    /// Deletes the gateway directory and clears `active_gateway` when it names
    /// this gateway. A missing directory is `NotFound`. Exclusive only.
    pub fn remove_gateway(&self) -> Result<(), ApiError> {
        Ok(self.try_remove_gateway()?)
    }

    /// False when the gateway is unregistered but another file stayed behind.
    fn try_unregister_gateway(&self) -> WResult<bool> {
        self.valid_name()?;
        self.exclusive()?;
        let dir = self.dir();
        let metadata = dir.join(GatewayFile::Metadata.relative_path());
        let credentials = CLI_CREDENTIALS.map(|f| dir.join(f));
        let active = self.active_path();
        // Refuse before the first deletion.
        check_no_symlinks(&self.writer.chain(&self.name, Some(GatewayFile::Metadata)))?;
        for p in credentials.iter().chain([&active]) {
            check_no_symlinks(std::slice::from_ref(p))?;
        }
        self.writer.probe()?;
        // The metadata first: if it stays, the gateway is still registered
        // with its tokens; once it is gone, a leftover is never a listed
        // gateway without its token.
        remove_file(&metadata)?;
        let mut complete = true;
        if std::fs::read_to_string(&active).is_ok_and(|s| s.trim() == self.name) {
            complete &= remove_file(&active).is_ok();
        }
        for p in &credentials {
            complete &= remove_file(p).is_ok();
        }
        // Fails when `mtls/` or a file the WebUI does not know is left.
        let _ = std::fs::remove_dir(&dir);
        Ok(complete)
    }

    /// Deletes exactly what `openshell gateway remove` deletes: the metadata,
    /// the stored tokens, and `active_gateway` when it names this gateway.
    /// `mtls/` and every other file stay; the directory goes only when empty.
    /// An error other than [`REMOVE_INCOMPLETE`] means nothing was deleted.
    /// Exclusive only.
    pub fn unregister_gateway(&self) -> Result<(), ApiError> {
        if self.try_unregister_gateway()? {
            Ok(())
        } else {
            Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, REMOVE_INCOMPLETE))
        }
    }

    fn try_write_active(&self, name: Option<&str>) -> WResult<()> {
        self.valid_name()?;
        if name.is_some_and(|n| !is_gateway_name(n)) {
            return Err(RegistryWriteError::InvalidName);
        }
        self.exclusive()?;
        check_no_symlinks(&[self.writer.root().to_path_buf(), self.active_path()])?;
        self.writer.probe()?;
        match name {
            Some(n) => atomic_write(&self.active_path(), n.as_bytes(), 0o644),
            None => remove_file(&self.active_path()),
        }
    }

    /// Sets (or with `None` clears) the root `active_gateway` file, as the
    /// CLI writes it (the bare name). Exclusive transactions only.
    pub fn write_active(&self, name: Option<&str>) -> Result<(), ApiError> {
        Ok(self.try_write_active(name)?)
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use sha2::{Digest, Sha256};

    use super::*;

    const META: &[u8] = br#"{"name":"gw-1","gateway_endpoint":"https://127.0.0.1:17670"}"#;

    fn setup() -> (tempfile::TempDir, RegistryWriter) {
        let tmp = tempfile::tempdir().unwrap();
        let w = RegistryWriter::new(tmp.path().to_path_buf());
        (tmp, w)
    }

    /// A registry with `gw-1` registered (metadata written).
    async fn with_gw1() -> (tempfile::TempDir, RegistryWriter) {
        let (tmp, w) = setup();
        let t = w.transaction_exclusive("gw-1").await;
        t.create_gateway().unwrap();
        t.write(GatewayFile::Metadata, META).unwrap();
        drop(t);
        (tmp, w)
    }

    fn status(r: Result<(), ApiError>) -> StatusCode {
        r.unwrap_err().status
    }

    fn sha_hex(b: &[u8]) -> String {
        Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// True when the process can write into a 0555 directory (root).
    #[cfg(unix)]
    fn ignores_permissions(dir: &Path) -> bool {
        let probe = dir.join(".root-probe");
        let ok = fs::write(&probe, b"x").is_ok();
        let _ = fs::remove_file(probe);
        ok
    }

    #[test]
    fn writable_probe_creates_gateways_dir_only_under_an_existing_root() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = RegistryWriter::new(tmp.path().join("nope"));
        assert!(!missing.is_writable());
        assert!(!tmp.path().join("nope").exists());

        let w = RegistryWriter::new(tmp.path().to_path_buf());
        assert!(!tmp.path().join("gateways").exists());
        assert!(w.is_writable());
        assert!(tmp.path().join("gateways").is_dir());
        assert!(file_names(&tmp.path().join("gateways")).is_empty(), "the probe file is removed");
        assert!(w.is_writable());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_read_only_gateways_dir_is_not_writable() {
        use std::os::unix::fs::PermissionsExt;
        let (tmp, w) = with_gw1().await;
        let gws = tmp.path().join("gateways");
        fs::set_permissions(&gws, fs::Permissions::from_mode(0o555)).unwrap();
        if ignores_permissions(&gws) {
            fs::set_permissions(&gws, fs::Permissions::from_mode(0o700)).unwrap();
            eprintln!("skipped: running with permission overrides (root)");
            return;
        }
        assert!(!w.is_writable());
        let t = w.transaction("gw-1").await;
        assert_eq!(status(t.write(GatewayFile::OidcToken, b"{}")), StatusCode::FORBIDDEN);
        drop(t);
        fs::set_permissions(&gws, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(w.is_writable());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinks_are_refused_from_the_root_down() {
        use std::os::unix::fs::symlink;

        /// Every txn operation on `gw-1` is refused with 409 and the link
        /// target keeps its contents.
        /// `root_level`: the link is at or above `gateways/`, so the root
        /// `active_gateway` file is refused as well.
        async fn all_refused(w: &RegistryWriter, target: &Path, root_level: bool) {
            let before = snapshot(target);
            let t = w.transaction_exclusive("gw-1").await;
            for f in GatewayFile::ALL {
                assert_eq!(status(t.write(f, b"x")), StatusCode::CONFLICT, "write {f:?}");
                assert_eq!(status(t.remove(f)), StatusCode::CONFLICT, "remove {f:?}");
                assert!(!t.exists(f));
            }
            assert_eq!(status(t.create_gateway()), StatusCode::CONFLICT);
            assert_eq!(status(t.remove_gateway()), StatusCode::CONFLICT);
            if root_level {
                assert_eq!(status(t.write_active(Some("gw-1"))), StatusCode::CONFLICT);
                assert_eq!(status(t.write_active(None)), StatusCode::CONFLICT);
            }
            assert_eq!(t.fingerprint(), None);
            drop(t);
            assert_eq!(snapshot(target), before, "link target untouched");
        }

        fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
            let mut out = Vec::new();
            let mut stack = vec![dir.to_path_buf()];
            while let Some(d) = stack.pop() {
                let md = fs::symlink_metadata(&d).unwrap();
                if md.is_dir() {
                    for e in fs::read_dir(&d).unwrap() {
                        stack.push(e.unwrap().path());
                    }
                } else if md.is_file() {
                    out.push((d.clone(), fs::read(&d).unwrap()));
                } else {
                    out.push((d.clone(), Vec::new()));
                }
            }
            out.sort();
            out
        }

        // A real registry with gw-1 and an active_gateway, used as the link target.
        let (real, real_w) = with_gw1().await;
        let t = real_w.transaction_exclusive("gw-1").await;
        t.write(GatewayFile::MtlsCa, b"ca").unwrap();
        t.write(GatewayFile::OidcToken, b"tok").unwrap();
        t.write_active(Some("gw-1")).unwrap();
        drop(t);

        // 1. The config root is a symlink.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("openshell");
        symlink(real.path(), &root).unwrap();
        let w = RegistryWriter::new(root);
        assert!(!w.is_writable());
        assert!(!w.exists("gw-1", GatewayFile::Metadata));
        assert_eq!(w.fingerprint("gw-1"), None);
        all_refused(&w, real.path(), true).await;

        // 2. gateways/ is a symlink.
        let tmp = tempfile::tempdir().unwrap();
        symlink(real.path().join("gateways"), tmp.path().join("gateways")).unwrap();
        let w = RegistryWriter::new(tmp.path().to_path_buf());
        assert!(!w.is_writable());
        all_refused(&w, real.path(), true).await;

        // 3. gateways/gw-1 is a symlink.
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("gateways")).unwrap();
        symlink(real.path().join("gateways/gw-1"), tmp.path().join("gateways/gw-1")).unwrap();
        let w = RegistryWriter::new(tmp.path().to_path_buf());
        assert!(w.is_writable(), "only gw-1 is affected");
        all_refused(&w, real.path(), false).await;

        // 4. gateways/gw-1/mtls is a symlink: the mtls files are refused.
        let (tmp, w) = with_gw1().await;
        symlink(real.path().join("gateways/gw-1/mtls"), tmp.path().join("gateways/gw-1/mtls")).unwrap();
        let before = snapshot(real.path());
        let t = w.transaction("gw-1").await;
        for f in [GatewayFile::MtlsCa, GatewayFile::MtlsCert, GatewayFile::MtlsKey] {
            assert_eq!(status(t.write(f, b"x")), StatusCode::CONFLICT, "write {f:?}");
            assert_eq!(status(t.remove(f)), StatusCode::CONFLICT, "remove {f:?}");
            assert!(!t.exists(f));
        }
        t.write(GatewayFile::OidcToken, b"ok").unwrap();
        drop(t);
        assert_eq!(snapshot(real.path()), before);

        // 5. The target file is a symlink.
        let (tmp, w) = with_gw1().await;
        let token = tmp.path().join("gateways/gw-1/oidc_token.json");
        symlink(real.path().join("gateways/gw-1/oidc_token.json"), &token).unwrap();
        let t = w.transaction("gw-1").await;
        assert_eq!(status(t.write(GatewayFile::OidcToken, b"new")), StatusCode::CONFLICT);
        assert_eq!(status(t.remove(GatewayFile::OidcToken)), StatusCode::CONFLICT);
        assert!(!t.exists(GatewayFile::OidcToken));
        drop(t);
        assert_eq!(fs::read(real.path().join("gateways/gw-1/oidc_token.json")).unwrap(), b"tok");
        // A symlinked metadata.json has no fingerprint.
        let meta = tmp.path().join("gateways/gw-1/metadata.json");
        fs::remove_file(&meta).unwrap();
        symlink(real.path().join("gateways/gw-1/metadata.json"), &meta).unwrap();
        assert_eq!(w.fingerprint("gw-1"), None);

        // 6. active_gateway is a symlink.
        let (tmp, w) = with_gw1().await;
        symlink(real.path().join("active_gateway"), tmp.path().join("active_gateway")).unwrap();
        let t = w.transaction_exclusive("gw-1").await;
        assert_eq!(status(t.write_active(Some("gw-1"))), StatusCode::CONFLICT);
        assert_eq!(status(t.write_active(None)), StatusCode::CONFLICT);
        assert_eq!(status(t.remove_gateway()), StatusCode::CONFLICT);
        drop(t);
        assert!(tmp.path().join("gateways/gw-1").is_dir(), "a refused removal deletes nothing");
        assert_eq!(fs::read(real.path().join("active_gateway")).unwrap(), b"gw-1");
    }

    #[tokio::test]
    async fn create_gateway_conflicts_only_on_existing_metadata() {
        let (tmp, w) = setup();
        let t = w.transaction_exclusive("gw-1").await;
        t.create_gateway().unwrap();
        assert!(tmp.path().join("gateways/gw-1").is_dir());
        // A directory without metadata (left by a failed add) is reused.
        t.create_gateway().unwrap();
        t.write(GatewayFile::Metadata, META).unwrap();
        assert_eq!(status(t.create_gateway()), StatusCode::CONFLICT);
        assert_eq!(t.create_gateway().unwrap_err().message, RegistryWriteError::Exists.text());
    }

    #[tokio::test]
    async fn write_never_creates_the_gateway_dir() {
        let (tmp, w) = setup();
        let t = w.transaction("gw-1").await;
        assert_eq!(status(t.write(GatewayFile::OidcToken, b"{}")), StatusCode::NOT_FOUND);
        assert_eq!(status(t.write(GatewayFile::MtlsKey, b"k")), StatusCode::NOT_FOUND);
        drop(t);
        assert!(!tmp.path().join("gateways/gw-1").exists());

        let (tmp, w) = with_gw1().await;
        let t = w.transaction_exclusive("gw-1").await;
        t.remove_gateway().unwrap();
        assert_eq!(status(t.write(GatewayFile::OidcToken, b"{}")), StatusCode::NOT_FOUND);
        assert_eq!(t.write(GatewayFile::OidcToken, b"{}").unwrap_err().message, RegistryWriteError::NotFound.text());
        drop(t);
        assert!(!tmp.path().join("gateways/gw-1").exists(), "a late write does not resurrect the gateway");
    }

    #[tokio::test]
    async fn files_land_at_their_paths_atomically() {
        let (tmp, w) = with_gw1().await;
        let dir = tmp.path().join("gateways/gw-1");
        let t = w.transaction("gw-1").await;
        for (i, f) in GatewayFile::ALL.into_iter().enumerate() {
            let first = format!("first-{i}");
            t.write(f, first.as_bytes()).unwrap();
            assert_eq!(fs::read(dir.join(f.relative_path())).unwrap(), first.as_bytes(), "{f:?}");
            assert!(t.exists(f));
            assert!(w.exists("gw-1", f));
            let second = format!("second-{i}");
            t.write(f, second.as_bytes()).unwrap();
            assert_eq!(fs::read(dir.join(f.relative_path())).unwrap(), second.as_bytes(), "{f:?}");
        }
        assert_eq!(
            file_names(&dir),
            ["metadata.json", "mtls", "oidc_login_prompt_required", "oidc_token.json"],
            "no temp files are left"
        );
        assert_eq!(file_names(&dir.join("mtls")), ["ca.crt", "tls.crt", "tls.key"]);
        let paths: Vec<_> = GatewayFile::ALL.iter().map(|f| f.relative_path()).collect();
        assert_eq!(
            paths,
            [
                "metadata.json",
                "oidc_token.json",
                "oidc_login_prompt_required",
                "mtls/ca.crt",
                "mtls/tls.crt",
                "mtls/tls.key"
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn modes_follow_the_cli() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let (tmp, w) = with_gw1().await;
        let dir = tmp.path().join("gateways/gw-1");
        let t = w.transaction_exclusive("gw-1").await;
        for f in GatewayFile::ALL {
            t.write(f, b"x").unwrap();
        }
        t.write_active(Some("gw-1")).unwrap();
        drop(t);
        for f in [GatewayFile::OidcToken, GatewayFile::LoginPromptMarker, GatewayFile::MtlsKey] {
            assert_eq!(mode(&dir.join(f.relative_path())), 0o600, "{f:?}");
        }
        for f in [GatewayFile::Metadata, GatewayFile::MtlsCa, GatewayFile::MtlsCert] {
            assert_eq!(mode(&dir.join(f.relative_path())), 0o644, "{f:?}");
        }
        assert_eq!(mode(&tmp.path().join("active_gateway")), 0o644);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("mtls")), 0o700);
        assert_eq!(mode(&tmp.path().join("gateways")), 0o700);
    }

    #[tokio::test]
    async fn remove_is_idempotent_for_every_file() {
        let (tmp, w) = with_gw1().await;
        let t = w.transaction("gw-1").await;
        for f in GatewayFile::ALL {
            t.write(f, b"x").unwrap();
            t.remove(f).unwrap();
            assert!(!t.exists(f));
            assert!(!tmp.path().join("gateways/gw-1").join(f.relative_path()).exists());
            t.remove(f).unwrap();
        }
    }

    #[tokio::test]
    async fn exclusive_operations_need_an_exclusive_transaction() {
        let (tmp, w) = with_gw1().await;
        let t = w.transaction("gw-1").await;
        for r in [t.create_gateway(), t.remove_gateway(), t.write_active(Some("gw-1")), t.write_active(None)] {
            let e = r.unwrap_err();
            assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(e.message, "internal error: registry transaction is not exclusive");
        }
        drop(t);
        assert!(tmp.path().join("gateways/gw-1/metadata.json").exists());
        assert!(!tmp.path().join("active_gateway").exists());
    }

    #[tokio::test]
    async fn remove_gateway_clears_active_only_when_it_names_it() {
        let (tmp, w) = with_gw1().await;
        let t = w.transaction_exclusive("gw-2").await;
        t.create_gateway().unwrap();
        t.write(GatewayFile::Metadata, b"{}").unwrap();
        t.write_active(Some("gw-1")).unwrap();
        assert_eq!(fs::read(tmp.path().join("active_gateway")).unwrap(), b"gw-1");
        t.remove_gateway().unwrap();
        assert!(!tmp.path().join("gateways/gw-2").exists());
        assert_eq!(fs::read(tmp.path().join("active_gateway")).unwrap(), b"gw-1", "names another gateway");
        assert_eq!(status(t.remove_gateway()), StatusCode::NOT_FOUND);
        drop(t);

        let t = w.transaction_exclusive("gw-1").await;
        t.remove_gateway().unwrap();
        assert!(!tmp.path().join("gateways/gw-1").exists());
        assert!(!tmp.path().join("active_gateway").exists());
        // Clearing when nothing is active is fine.
        t.write_active(None).unwrap();
    }

    #[tokio::test]
    async fn invalid_names_are_refused_everywhere() {
        let (tmp, w) = with_gw1().await;
        let long = "a".repeat(65);
        for name in ["", ".", "..", "a/b", long.as_str(), "bad name"] {
            assert!(!w.exists(name, GatewayFile::Metadata), "{name:?}");
            assert_eq!(w.fingerprint(name), None);
            let t = w.transaction_exclusive(name).await;
            assert_eq!(t.name(), name);
            for f in GatewayFile::ALL {
                assert_eq!(status(t.write(f, b"x")), StatusCode::BAD_REQUEST, "{name:?} {f:?}");
                assert_eq!(status(t.remove(f)), StatusCode::BAD_REQUEST);
                assert!(!t.exists(f));
            }
            assert_eq!(t.fingerprint(), None);
            assert_eq!(status(t.create_gateway()), StatusCode::BAD_REQUEST);
            assert_eq!(status(t.remove_gateway()), StatusCode::BAD_REQUEST);
            assert_eq!(t.create_gateway().unwrap_err().message, "invalid gateway name");
            drop(t);
            let t = w.transaction_exclusive("gw-1").await;
            assert_eq!(status(t.write_active(Some(name))), StatusCode::BAD_REQUEST);
        }
        assert_eq!(file_names(&tmp.path().join("gateways")), ["gw-1"]);
        assert!(!tmp.path().join("active_gateway").exists());
    }

    #[tokio::test]
    async fn transactions_on_one_gateway_are_serialized() {
        let (_tmp, w) = setup();
        let a = w.transaction("gw-1").await;
        let w2 = w.clone();
        let mut second = tokio::spawn(async move { w2.transaction("gw-1").await });
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut second).await.is_err());
        let other = tokio::time::timeout(Duration::from_millis(50), w.transaction("gw-2")).await;
        assert!(other.is_ok(), "another gateway proceeds in parallel");
        drop(a);
        let t = tokio::time::timeout(Duration::from_secs(1), second).await.unwrap().unwrap();
        assert_eq!(t.name(), "gw-1");
    }

    #[tokio::test]
    async fn an_exclusive_transaction_waits_for_shared_ones() {
        let (_tmp, w) = setup();
        let shared = w.transaction("gw-1").await;
        let w2 = w.clone();
        let mut excl = tokio::spawn(async move { w2.transaction_exclusive("gw-2").await });
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut excl).await.is_err());
        drop(shared);
        let excl = tokio::time::timeout(Duration::from_secs(1), excl).await.unwrap().unwrap();
        // And a shared one waits for the exclusive one.
        let w3 = w.clone();
        let mut next = tokio::spawn(async move { w3.transaction("gw-3").await });
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut next).await.is_err());
        drop(excl);
        tokio::time::timeout(Duration::from_secs(1), next).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn fingerprint_hashes_metadata_bytes() {
        let (tmp, w) = with_gw1().await;
        let fp = w.fingerprint("gw-1").unwrap();
        assert_eq!(fp, sha_hex(META));
        assert_eq!(fp.len(), 64);
        assert!(fp.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        let t = w.transaction("gw-1").await;
        assert_eq!(t.fingerprint(), Some(fp.clone()));
        t.write(GatewayFile::Metadata, b"{\"changed\":true}").unwrap();
        assert_ne!(t.fingerprint(), Some(fp));
        assert_eq!(t.fingerprint(), Some(sha_hex(b"{\"changed\":true}")));
        let big = vec![b' '; 64 * 1024 + 1];
        t.write(GatewayFile::Metadata, &big).unwrap();
        assert_eq!(t.fingerprint(), None, "over 64 KiB");
        let exact = vec![b' '; 64 * 1024];
        t.write(GatewayFile::Metadata, &exact).unwrap();
        assert_eq!(t.fingerprint(), Some(sha_hex(&exact)));
        t.remove(GatewayFile::Metadata).unwrap();
        assert_eq!(t.fingerprint(), None, "missing");
        drop(t);
        assert_eq!(w.fingerprint("gw-2"), None);
        let _ = tmp;
    }
}
