//! Host folders the operator lets the browser pick as sandbox bind mounts.
//!
//! The operator configures one or more roots at startup. `list` shows the
//! subdirectories of a folder inside a root, and `check` accepts a folder only
//! when it is inside a root and already canonical, so a symlink or `..`
//! component can never move a mount outside the roots.
//!
//! Paths are walked from the root one component at a time without following
//! symlinks, so no answer depends on anything outside the roots: a path
//! outside them, a `..` and a symlink each get one fixed error, whether or not
//! their destination exists.

use std::{
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::Context;
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::ApiError;

/// Configured roots, canonicalized. Empty means the picker is disabled.
#[derive(Clone, Debug)]
pub struct HostDirs {
    roots: Vec<PathBuf>,
    listings: Arc<Semaphore>,
}

#[derive(Serialize)]
pub struct Root {
    pub path: String,
    pub label: String,
}

#[derive(Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub readable: bool,
    pub symlink: bool,
    pub hidden: bool,
}

#[derive(Serialize)]
pub struct Listing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
    pub truncated: bool,
}

/// The most directories one listing returns; the rest are dropped and the
/// listing is marked truncated.
const MAX_ENTRIES: usize = 2000;

/// The most directory entries (files included) one listing reads, so a folder
/// of millions of files costs a bounded amount of work.
const MAX_SCANNED: usize = 20_000;

/// The most listings that run at once; more wait their turn rather than tie
/// up blocking threads.
const MAX_CONCURRENT_LISTINGS: usize = 4;

/// The one answer for any path outside the roots, whether or not it exists.
pub const OUTSIDE_ROOTS: &str = "path is outside the allowed mount roots";

/// The one answer for a path through a symlink, wherever it points.
pub const SYMLINK: &str = "path goes through a symlink; pick the folder it points to instead";

impl HostDirs {
    /// Canonicalizes and deduplicates `roots`. A root that is missing or not
    /// a directory fails startup rather than being skipped. No roots means
    /// the picker is disabled.
    pub fn new(roots: &[PathBuf]) -> anyhow::Result<HostDirs> {
        let mut out: Vec<PathBuf> = Vec::new();
        for root in roots {
            let canon = std::fs::canonicalize(root).with_context(|| format!("mount root {}", root.display()))?;
            if !std::fs::metadata(&canon).with_context(|| format!("mount root {}", root.display()))?.is_dir() {
                anyhow::bail!("mount root {} is not a directory", root.display());
            }
            if !out.contains(&canon) {
                out.push(canon);
            }
        }
        Ok(HostDirs { roots: out, listings: Arc::new(Semaphore::new(MAX_CONCURRENT_LISTINGS)) })
    }

    /// Waits for a listing slot. Hold the permit until the listing finishes,
    /// including inside the blocking task, so cancelled requests still count.
    pub async fn listing_permit(&self) -> OwnedSemaphorePermit {
        self.listings.clone().acquire_owned().await.expect("the listing semaphore is never closed")
    }

    pub fn is_enabled(&self) -> bool {
        !self.roots.is_empty()
    }

    pub fn roots(&self) -> Vec<Root> {
        let home = std::env::home_dir().map(|h| std::fs::canonicalize(&h).unwrap_or(h));
        self.roots
            .iter()
            .map(|r| Root { path: r.to_string_lossy().into_owned(), label: label(r, home.as_deref()) })
            .collect()
    }

    /// The subdirectories and symlinks of `path`, which must be a directory
    /// inside a root. Symlinks are listed without following them, so the
    /// listing says nothing about where they point.
    pub fn list(&self, path: &Path) -> Result<Listing, ApiError> {
        self.list_capped(path, MAX_ENTRIES, MAX_SCANNED)
    }

    fn list_capped(&self, path: &Path, max_entries: usize, max_scanned: usize) -> Result<Listing, ApiError> {
        let dir = self.resolve(path)?;
        let read = std::fs::read_dir(&dir).map_err(|e| io_error(e, path))?;
        let mut entries = Vec::new();
        let mut truncated = false;
        for (scanned, entry) in read.enumerate() {
            if scanned == max_scanned {
                truncated = true;
                break;
            }
            let Ok(entry) = entry else { continue };
            // `file_type` does not follow symlinks.
            let Ok(file_type) = entry.file_type() else { continue };
            let symlink = file_type.is_symlink();
            if !symlink && !file_type.is_dir() {
                continue;
            }
            // A name that is not UTF-8 cannot round-trip through JSON.
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
            if entries.len() == max_entries {
                truncated = true;
                break;
            }
            let child = entry.path();
            entries.push(DirEntry {
                hidden: name.starts_with('.'),
                readable: !symlink && std::fs::read_dir(&child).is_ok(),
                path: child.to_string_lossy().into_owned(),
                name,
                symlink,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let parent =
            if self.roots.contains(&dir) { None } else { dir.parent().map(|p| p.to_string_lossy().into_owned()) };
        Ok(Listing { path: dir.to_string_lossy().into_owned(), parent, entries, truncated })
    }

    /// Accepts `path` as a mount source only when it is already canonical (no
    /// symlink component, no `..`, nothing to rewrite), inside a root, and a
    /// directory. Returns the path unchanged.
    pub fn check(&self, path: &Path) -> Result<PathBuf, ApiError> {
        let canon = self.resolve(path)?;
        if canon.as_os_str() != path.as_os_str() {
            return Err(ApiError::forbidden(format!(
                "{} is not a canonical path (symlinks and .. are not allowed)",
                path.display()
            )));
        }
        Ok(canon)
    }

    /// Checks that `path` names a directory inside a root and returns it in
    /// canonical form.
    ///
    /// Containment is decided from the spelling alone: `path` must start with
    /// a root and contain no `..`. Only then is the filesystem touched, one
    /// component at a time from the root with `symlink_metadata`, stopping at
    /// the first symlink. Nothing outside the roots is ever looked up, so no
    /// answer depends on whether something outside them exists.
    fn resolve(&self, path: &Path) -> Result<PathBuf, ApiError> {
        if !path.is_absolute() {
            return Err(ApiError::bad_request("the path must be absolute"));
        }
        if path.as_os_str().as_encoded_bytes().iter().any(u8::is_ascii_control) {
            return Err(ApiError::bad_request("the path contains control characters"));
        }
        if !self.is_enabled() {
            return Err(ApiError::forbidden("no host folders are configured for mounts"));
        }
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(ApiError::forbidden(OUTSIDE_ROOTS));
        }
        // `components` drops `.`, repeated and trailing slashes.
        let wanted: PathBuf = path.components().collect();
        let Some(root) = self.roots.iter().find(|r| wanted.starts_with(r)) else {
            return Err(ApiError::forbidden(OUTSIDE_ROOTS));
        };
        // The root itself must still be the directory configured at startup,
        // not something swapped in since.
        match std::fs::symlink_metadata(root) {
            Ok(m) if m.is_dir() => {}
            _ => return Err(ApiError::forbidden(OUTSIDE_ROOTS)),
        }
        let rest = wanted.strip_prefix(root).expect("starts_with was checked");
        let mut dir = root.clone();
        for part in rest.components() {
            dir.push(part);
            let meta = std::fs::symlink_metadata(&dir).map_err(|e| io_error(e, path))?;
            if meta.file_type().is_symlink() {
                return Err(ApiError::forbidden(SYMLINK));
            }
            if !meta.is_dir() {
                return Err(ApiError::bad_request(format!("{} is not a directory", path.display())));
            }
        }
        // Belt and braces against a root's parent being swapped for a
        // symlink: the walked path must still be its own canonical form.
        match std::fs::canonicalize(&dir) {
            Ok(canon) if canon == dir => Ok(dir),
            _ => Err(ApiError::forbidden(OUTSIDE_ROOTS)),
        }
    }
}

fn io_error(e: std::io::Error, path: &Path) -> ApiError {
    match e.kind() {
        ErrorKind::PermissionDenied => ApiError::forbidden(format!("{}: {e}", path.display())),
        ErrorKind::NotFound => ApiError::bad_request(format!("{} does not exist", path.display())),
        ErrorKind::NotADirectory => ApiError::bad_request(format!("{} is not a directory", path.display())),
        _ => ApiError::bad_request(format!("{}: {e}", path.display())),
    }
}

/// `root` for display, with the home directory shown as `~`.
fn label(root: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| root.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => root.display().to_string(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, os::unix::fs::symlink};

    use axum::http::StatusCode;

    use super::*;

    /// A temp dir holding `root/` (the configured root) and `outside/`, with
    /// canonical paths so expected values compare exactly.
    struct Fixture {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        root: PathBuf,
        outside: PathBuf,
        dirs: HostDirs,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        let dirs = HostDirs::new(std::slice::from_ref(&root)).unwrap();
        Fixture { _tmp: tmp, base, root, outside, dirs }
    }

    fn status<T>(r: Result<T, ApiError>) -> StatusCode {
        match r {
            Ok(_) => panic!("expected an error"),
            Err(e) => e.status,
        }
    }

    fn names(l: &Listing) -> Vec<&str> {
        l.entries.iter().map(|e| e.name.as_str()).collect()
    }

    fn s(p: &Path) -> String {
        p.to_str().unwrap().to_owned()
    }

    #[test]
    fn lists_only_subdirectories_sorted() {
        let f = fixture();
        fs::create_dir(f.root.join("b")).unwrap();
        fs::create_dir(f.root.join("a")).unwrap();
        fs::write(f.root.join("file.txt"), "x").unwrap();
        let l = f.dirs.list(&f.root).unwrap();
        assert_eq!(names(&l), ["a", "b"]);
        assert_eq!(l.entries[0].path, s(&f.root.join("a")));
        assert!(l.entries[0].readable);
        assert!(!l.entries[0].symlink);
        assert!(!l.entries[0].hidden);
        assert!(!l.truncated);
    }

    #[test]
    fn root_listing_has_no_parent() {
        let f = fixture();
        let l = f.dirs.list(&f.root).unwrap();
        assert_eq!(l.path, s(&f.root));
        assert_eq!(l.parent, None);
    }

    #[test]
    fn child_listing_parent_is_root() {
        let f = fixture();
        fs::create_dir(f.root.join("a")).unwrap();
        let l = f.dirs.list(&f.root.join("a")).unwrap();
        assert_eq!(l.path, s(&f.root.join("a")));
        assert_eq!(l.parent, Some(s(&f.root)));
    }

    #[test]
    fn dotdot_is_resolved_and_rejected() {
        let f = fixture();
        fs::create_dir(f.root.join("a")).unwrap();
        outside(f.dirs.list(&f.root.join("a/../../")));
    }

    #[test]
    fn symlink_escaping_root_is_rejected() {
        let f = fixture();
        symlink(&f.outside, f.root.join("link")).unwrap();
        let l = f.dirs.list(&f.root).unwrap();
        assert_eq!(names(&l), ["link"]);
        assert!(l.entries[0].symlink);
        assert_eq!(l.entries[0].path, s(&f.root.join("link")));
        assert!(!l.entries[0].readable);
        symlinked(f.dirs.list(&f.root.join("link")));
        symlinked(f.dirs.check(&f.root.join("link")));
    }

    fn symlinked(r: Result<impl Sized, ApiError>) {
        match r {
            Ok(_) => panic!("expected an error"),
            Err(e) => {
                assert_eq!(e.status, StatusCode::FORBIDDEN);
                assert_eq!(e.message, SYMLINK);
            }
        }
    }

    /// Links to an existing outside folder, a missing outside path, an outside
    /// file and a folder inside the root: none is followed, so all four look
    /// the same in a listing and get the same answer when opened.
    #[test]
    fn symlinks_reveal_nothing_about_their_destination() {
        let f = fixture();
        fs::create_dir(f.root.join("a")).unwrap();
        fs::write(f.outside.join("file.txt"), "x").unwrap();
        symlink(&f.outside, f.root.join("l1")).unwrap();
        symlink(f.outside.join("missing"), f.root.join("l2")).unwrap();
        symlink(f.outside.join("file.txt"), f.root.join("l3")).unwrap();
        symlink(f.root.join("a"), f.root.join("l4")).unwrap();
        let l = f.dirs.list(&f.root).unwrap();
        assert_eq!(names(&l), ["a", "l1", "l2", "l3", "l4"]);
        for e in &l.entries[1..] {
            assert!(e.symlink && !e.readable, "{}", e.name);
        }
        for link in ["l1", "l2", "l3", "l4"] {
            for p in [f.root.join(link), f.root.join(link).join("missing"), f.root.join(link).join("sub")] {
                symlinked(f.dirs.list(&p));
                symlinked(f.dirs.check(&p));
            }
        }
    }

    #[test]
    fn symlink_inside_root_not_selectable() {
        let f = fixture();
        fs::create_dir(f.root.join("a")).unwrap();
        symlink(f.root.join("a"), f.root.join("inner_link")).unwrap();
        let st = status(f.dirs.check(&f.root.join("inner_link")));
        assert!(st == StatusCode::FORBIDDEN || st == StatusCode::BAD_REQUEST, "{st}");
        assert!(f.dirs.list(&f.root.join("a")).is_ok());
    }

    #[test]
    fn sibling_with_shared_prefix_is_outside() {
        let tmp = tempfile::tempdir().unwrap();
        let t = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir(t.join("WS")).unwrap();
        fs::create_dir(t.join("WS2")).unwrap();
        let dirs = HostDirs::new(&[t.join("WS")]).unwrap();
        outside(dirs.list(&t.join("WS2")));
        outside(dirs.check(&t.join("WS2")));
    }

    #[test]
    fn hidden_flagged() {
        let f = fixture();
        fs::create_dir(f.root.join(".cache")).unwrap();
        fs::create_dir(f.root.join("src")).unwrap();
        let l = f.dirs.list(&f.root).unwrap();
        assert_eq!(names(&l), [".cache", "src"]);
        assert!(l.entries[0].hidden);
        assert!(!l.entries[1].hidden);
    }

    #[test]
    fn unreadable_dir_is_permission_denied() {
        let f = fixture();
        let a = f.root.join("a");
        fs::create_dir(&a).unwrap();
        fs::set_permissions(&a, fs::Permissions::from_mode(0o300)).unwrap();
        // Root (or CAP_DAC_OVERRIDE) reads it anyway; nothing to assert then.
        if fs::read_dir(&a).is_err() {
            let l = f.dirs.list(&f.root).unwrap();
            assert!(!l.entries[0].readable);
            assert_eq!(status(f.dirs.list(&a)), StatusCode::FORBIDDEN);
        }
        fs::set_permissions(&a, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn outside(r: Result<impl Sized, ApiError>) {
        match r {
            Ok(_) => panic!("expected an error"),
            Err(e) => {
                assert_eq!(e.status, StatusCode::FORBIDDEN);
                assert_eq!(e.message, OUTSIDE_ROOTS);
            }
        }
    }

    #[test]
    fn outside_paths_get_one_answer() {
        let f = fixture();
        fs::create_dir(f.outside.join("locked")).unwrap();
        fs::create_dir(f.outside.join("locked/inner")).unwrap();
        fs::set_permissions(f.outside.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        symlink(&f.outside, f.root.join("link")).unwrap();
        let probes = [
            f.outside.clone(),
            f.outside.join("missing"),
            f.outside.join("locked/inner"),
            f.base.join("file.txt"),
            f.root.join("../outside/missing"),
            f.root.join("../outside"),
        ];
        fs::write(f.base.join("file.txt"), "x").unwrap();
        for p in &probes {
            outside(f.dirs.list(p));
            outside(f.dirs.check(p));
        }
        fs::set_permissions(f.outside.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn permission_denied_inside_root_carries_os_message() {
        let f = fixture();
        let a = f.root.join("a");
        fs::create_dir_all(a.join("inner")).unwrap();
        fs::set_permissions(&a, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&a).is_err() {
            let Err(e) = f.dirs.list(&a.join("inner")) else { panic!("expected an error") };
            assert_eq!(e.status, StatusCode::FORBIDDEN);
            let os = std::io::Error::from_raw_os_error(13).to_string();
            assert_eq!(e.message, format!("{}: {os}", a.join("inner").display()));
        }
        fs::set_permissions(&a, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn missing_path_is_bad_request() {
        let f = fixture();
        assert_eq!(status(f.dirs.list(&f.root.join("missing"))), StatusCode::BAD_REQUEST);
        assert_eq!(status(f.dirs.check(&f.root.join("missing"))), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn file_is_bad_request() {
        let f = fixture();
        fs::write(f.root.join("file.txt"), "x").unwrap();
        assert_eq!(status(f.dirs.list(&f.root.join("file.txt"))), StatusCode::BAD_REQUEST);
        assert_eq!(status(f.dirs.check(&f.root.join("file.txt"))), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn relative_path_is_bad_request() {
        let f = fixture();
        assert_eq!(status(f.dirs.list(Path::new("root"))), StatusCode::BAD_REQUEST);
        assert_eq!(status(f.dirs.check(Path::new("root"))), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn truncates_at_cap() {
        let f = fixture();
        for i in 0..2001 {
            fs::create_dir(f.root.join(format!("d{i:04}"))).unwrap();
        }
        let l = f.dirs.list(&f.root).unwrap();
        assert_eq!(l.entries.len(), 2000);
        assert!(l.truncated);
        assert!(l.entries.windows(2).all(|w| w[0].name < w[1].name));
    }

    #[test]
    fn scanning_stops_in_file_heavy_folders() {
        let f = fixture();
        for i in 0..50 {
            fs::write(f.root.join(format!("f{i:02}")), "x").unwrap();
        }
        fs::create_dir(f.root.join("dir")).unwrap();
        let l = f.dirs.list_capped(&f.root, MAX_ENTRIES, 10).unwrap();
        assert!(l.truncated);
        assert!(l.entries.len() <= 1);
        let l = f.dirs.list_capped(&f.root, MAX_ENTRIES, 1000).unwrap();
        assert!(!l.truncated);
        assert_eq!(names(&l), ["dir"]);
    }

    #[tokio::test]
    async fn listings_are_limited_in_number() {
        let f = fixture();
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT_LISTINGS {
            held.push(f.dirs.listing_permit().await);
        }
        let more = f.dirs.listing_permit();
        tokio::pin!(more);
        assert!(futures::poll!(more.as_mut()).is_pending());
        held.pop();
        let _permit = more.await;
    }

    #[test]
    fn no_configured_roots_passes_through() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = HostDirs::new(&[]).unwrap();
        assert!(!dirs.is_enabled());
        assert!(dirs.roots().is_empty());
        assert_eq!(status(dirs.list(tmp.path())), StatusCode::FORBIDDEN);
        assert_eq!(status(dirs.check(tmp.path())), StatusCode::FORBIDDEN);
    }

    #[test]
    fn invalid_configured_root_fails_startup() {
        let f = fixture();
        let missing = f.base.join("missing");
        let err = HostDirs::new(&[f.root.clone(), missing.clone()]).unwrap_err();
        assert!(format!("{err:#}").contains(missing.to_str().unwrap()), "{err:#}");
    }

    #[test]
    fn all_configured_roots_invalid_fails_startup() {
        let f = fixture();
        let file = f.base.join("file.txt");
        fs::write(&file, "x").unwrap();
        let err = HostDirs::new(std::slice::from_ref(&file)).unwrap_err();
        assert!(format!("{err:#}").contains(file.to_str().unwrap()), "{err:#}");
    }

    #[test]
    fn roots_are_canonical_and_deduplicated() {
        let f = fixture();
        let dirs = HostDirs::new(&[f.root.clone(), f.root.join("."), f.outside.join("../root")]).unwrap();
        assert!(dirs.is_enabled());
        let roots = dirs.roots();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path, s(&f.root));
    }

    #[test]
    fn check_accepts_canonical() {
        let f = fixture();
        fs::create_dir(f.root.join("a")).unwrap();
        assert_eq!(f.dirs.check(&f.root.join("a")).unwrap(), f.root.join("a"));
        assert_eq!(f.dirs.check(&f.root).unwrap(), f.root);
    }

    #[test]
    fn check_rejects_non_canonical() {
        let f = fixture();
        fs::create_dir(f.root.join("a")).unwrap();
        assert_eq!(status(f.dirs.check(&f.root.join("a/../a"))), StatusCode::FORBIDDEN);
        // A trailing slash is not the canonical spelling either.
        assert_eq!(status(f.dirs.check(Path::new(&format!("{}/a/", f.root.display())))), StatusCode::FORBIDDEN);
    }

    #[test]
    fn intermediate_symlink_is_rejected() {
        let f = fixture();
        fs::create_dir_all(f.root.join("a/sub")).unwrap();
        symlink(f.root.join("a"), f.root.join("link")).unwrap();
        assert!(f.dirs.check(&f.root.join("link/sub")).is_err());
    }

    #[test]
    fn control_characters_rejected() {
        let f = fixture();
        let p = f.root.join("bad\nname");
        fs::create_dir(&p).unwrap();
        assert_eq!(status(f.dirs.check(&p)), StatusCode::BAD_REQUEST);
        assert_eq!(status(f.dirs.list(&p)), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn root_replaced_after_start_is_rejected() {
        let f = fixture();
        fs::rename(&f.root, f.base.join("moved")).unwrap();
        symlink(&f.outside, &f.root).unwrap();
        outside(f.dirs.list(&f.root));
        outside(f.dirs.check(&f.root));
    }

    #[test]
    fn label_shows_home_as_tilde() {
        assert_eq!(label(Path::new("/home/u/WS"), Some(Path::new("/home/u"))), "~/WS");
        assert_eq!(label(Path::new("/home/u"), Some(Path::new("/home/u"))), "~");
        assert_eq!(label(Path::new("/home/u2"), Some(Path::new("/home/u"))), "/home/u2");
        assert_eq!(label(Path::new("/srv"), None), "/srv");
    }
}
