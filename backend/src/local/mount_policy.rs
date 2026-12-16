//! The mount policy for sandbox and template creation ("policy B").
//!
//! When the operator configures mount roots, every bind mount the browser
//! submits in `CreateSandbox` or `CreateSandboxTemplate` must name a folder
//! inside a root, mount it under `/sandbox/`, and only use the fields the
//! WebUI understands. The check reads the request after it was parsed into a
//! proto message and serialized again with proto field names, so
//! `driverConfig` and `driver_config` are the same field. It looks only at the
//! exact `driver_config` field of each method; a map key that happens to be
//! called `driver_config` elsewhere is never read.
//!
//! This is a request-admission policy of the WebUI, not a filesystem boundary
//! of the gateway: templates already stored on the gateway are not checked
//! again, and other gateway clients are not affected.

use std::path::Path;

use axum::http::StatusCode;
use serde_json::{Map, Value};

use super::host_dirs::HostDirs;
use crate::error::ApiError;

/// The compute drivers whose `driver_config` takes a `mounts` list.
pub const MOUNT_DRIVERS: [&str; 3] = ["vm", "docker", "podman"];

/// The fields a mount entry may have.
const MOUNT_FIELDS: [&str; 4] = ["type", "source", "target", "read_only"];

/// Where every mount target must live.
const SANDBOX_DIR: &str = "/sandbox";

/// The most mounts the WebUI accepts per driver. A WebUI policy limit, not an
/// upstream one.
pub fn limit(driver: &str) -> usize {
    if driver == "vm" { 3 } else { 10 }
}

/// The JSON pointer to the driver config of a checked method's request.
fn driver_config_pointer(method: &str) -> Option<&'static str> {
    match method {
        "CreateSandbox" => Some("/spec/template/driver_config"),
        "CreateSandboxTemplate" => Some("/template/spec/driver_config"),
        _ => None,
    }
}

/// Whether `check_request` has anything to check for `method`.
pub fn applies(dirs: &HostDirs, method: &str) -> bool {
    dirs.is_enabled() && driver_config_pointer(method).is_some()
}

/// Checks every mount in a `CreateSandbox` or `CreateSandboxTemplate` request
/// against the configured roots. `normalized` is the request as
/// `reflect::to_json` renders it. Any other method, or no configured roots,
/// passes unchecked. Mounts are refused outright when the gateway is not
/// local, since its driver does not see this machine's folders.
pub fn check_request(dirs: &HostDirs, method: &str, gateway_local: bool, normalized: &Value) -> Result<(), ApiError> {
    if !dirs.is_enabled() {
        return Ok(());
    }
    let Some(pointer) = driver_config_pointer(method) else { return Ok(()) };
    let Some(config) = normalized.pointer(pointer) else { return Ok(()) };
    let config = config.as_object().ok_or_else(|| invalid("driver_config must be an object"))?;

    // Shape first, for every driver, so the answer doesn't depend on order.
    let mut drivers: Vec<(&str, &[Value])> = Vec::new();
    for (driver, block) in config {
        let block = block.as_object().ok_or_else(|| invalid(format!("driver_config.{driver} must be an object")))?;
        match block.get("mounts") {
            None => {}
            Some(Value::Array(mounts)) => drivers.push((driver, mounts)),
            Some(_) => return Err(invalid(format!("driver_config.{driver}.mounts must be a list"))),
        }
    }
    if drivers.iter().any(|(_, mounts)| !mounts.is_empty()) && !gateway_local {
        return Err(not_allowed("gateway is not local"));
    }
    for (driver, mounts) in drivers {
        check_mounts(dirs, driver, mounts)?;
    }
    Ok(())
}

/// Checks one driver's mount list.
fn check_mounts(dirs: &HostDirs, driver: &str, mounts: &[Value]) -> Result<(), ApiError> {
    let max = limit(driver);
    if mounts.len() > max {
        return Err(not_allowed(format!("at most {max} mounts are allowed for driver {driver}")));
    }
    let mut targets: Vec<&str> = Vec::with_capacity(mounts.len());
    for mount in mounts {
        let mount = mount.as_object().ok_or_else(|| invalid("each mount must be an object"))?;
        let target = check_mount(dirs, mount)?;
        for other in &targets {
            if *other == target {
                return Err(not_allowed(format!("target {target} is used twice")));
            }
            if is_inside(target, other) || is_inside(other, target) {
                return Err(not_allowed(format!("targets {other} and {target} are nested")));
            }
        }
        targets.push(target);
    }
    Ok(())
}

/// Checks one mount entry and returns its target without a trailing `/`.
fn check_mount<'a>(dirs: &HostDirs, mount: &'a Map<String, Value>) -> Result<&'a str, ApiError> {
    if let Some(field) = mount.keys().find(|k| !MOUNT_FIELDS.contains(&k.as_str())) {
        return Err(invalid(format!("field {field:?} is not supported")));
    }
    match mount.get("type") {
        Some(Value::String(t)) if t == "bind" => {}
        Some(Value::String(t)) => return Err(not_allowed(format!("type {t:?} is not allowed; only bind mounts are"))),
        _ => return Err(invalid("type must be \"bind\"")),
    }
    if let Some(read_only) = mount.get("read_only")
        && !read_only.is_boolean()
    {
        return Err(invalid("read_only must be true or false"));
    }
    let Some(Value::String(source)) = mount.get("source") else { return Err(invalid("source must be a path")) };
    let Some(Value::String(target)) = mount.get("target") else { return Err(invalid("target must be a path")) };
    let target = check_target(target)?;
    dirs.check(Path::new(source)).map_err(|e| {
        let prefix = if e.status == StatusCode::FORBIDDEN { "mount not allowed" } else { "invalid mount" };
        ApiError { message: format!("{prefix}: {}", e.message), ..e }
    })?;
    Ok(target)
}

/// A target must be a clean absolute path strictly below `/sandbox/`. One
/// trailing `/` is accepted and dropped.
fn check_target(target: &str) -> Result<&str, ApiError> {
    if target.bytes().any(|b| b.is_ascii_control()) {
        return Err(invalid("target contains control characters"));
    }
    let trimmed = target.strip_suffix('/').unwrap_or(target);
    let Some(rest) = trimmed.strip_prefix(SANDBOX_DIR).and_then(|r| r.strip_prefix('/')) else {
        return Err(not_allowed(format!("target {target} must be inside {SANDBOX_DIR}/")));
    };
    if rest.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return Err(not_allowed(format!("target {target} must not contain empty, . or .. segments")));
    }
    Ok(trimmed)
}

/// Whether clean path `inner` lies strictly inside clean path `outer`.
fn is_inside(inner: &str, outer: &str) -> bool {
    inner.strip_prefix(outer).is_some_and(|rest| rest.starts_with('/'))
}

fn not_allowed(reason: impl std::fmt::Display) -> ApiError {
    ApiError::forbidden(format!("mount not allowed: {reason}"))
}

fn invalid(reason: impl std::fmt::Display) -> ApiError {
    ApiError::bad_request(format!("invalid mount: {reason}"))
}

#[cfg(all(test, unix))]
mod tests {
    use std::{fs, path::PathBuf};

    use serde_json::json;

    use super::*;

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
        dirs: HostDirs,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("root");
        let outside = base.join("outside");
        for d in ["a", "b", "c", "d"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::create_dir(&outside).unwrap();
        let dirs = HostDirs::new(std::slice::from_ref(&root)).unwrap();
        Fixture { _tmp: tmp, root, outside, dirs }
    }

    fn s(p: &Path) -> String {
        p.to_str().unwrap().to_owned()
    }

    fn bind(source: &Path, target: &str) -> Value {
        json!({"type": "bind", "source": s(source), "target": target})
    }

    /// A normalized `CreateSandbox` request with these mounts for `driver`.
    fn sandbox(driver: &str, mounts: Vec<Value>) -> Value {
        json!({"spec": {"template": {"driver_config": {driver: {"mounts": mounts}}}}})
    }

    fn check(f: &Fixture, req: &Value) -> Result<(), ApiError> {
        check_request(&f.dirs, "CreateSandbox", true, req)
    }

    fn status(r: Result<(), ApiError>) -> StatusCode {
        match r {
            Ok(()) => panic!("expected an error"),
            Err(e) => e.status,
        }
    }

    #[test]
    fn inside_root_bind_is_allowed() {
        let f = fixture();
        let mut m = bind(&f.root.join("a"), "/sandbox/a");
        m["read_only"] = json!(true);
        check(&f, &sandbox("docker", vec![m, bind(&f.root, "/sandbox/root")])).unwrap();
    }

    #[test]
    fn outside_source_is_rejected() {
        let f = fixture();
        let Err(e) = check(&f, &sandbox("docker", vec![bind(&f.outside, "/sandbox/x")])) else {
            panic!("expected an error")
        };
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        assert!(e.message.starts_with("mount not allowed: "), "{}", e.message);
        assert!(e.message.contains(crate::local::host_dirs::OUTSIDE_ROOTS), "{}", e.message);
    }

    #[test]
    fn non_canonical_source_is_rejected() {
        let f = fixture();
        let src = f.root.join("a/../b");
        assert_eq!(status(check(&f, &sandbox("docker", vec![bind(&src, "/sandbox/x")]))), StatusCode::FORBIDDEN);
    }

    #[test]
    fn non_bind_type_is_rejected() {
        let f = fixture();
        let mut m = bind(&f.root.join("a"), "/sandbox/a");
        m["type"] = json!("volume");
        assert_eq!(status(check(&f, &sandbox("docker", vec![m]))), StatusCode::FORBIDDEN);
    }

    #[test]
    fn missing_type_is_rejected() {
        let f = fixture();
        let m = json!({"source": s(&f.root.join("a")), "target": "/sandbox/a"});
        assert_eq!(status(check(&f, &sandbox("docker", vec![m]))), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn missing_source_or_target_is_rejected() {
        let f = fixture();
        let m = json!({"type": "bind", "target": "/sandbox/a"});
        assert_eq!(status(check(&f, &sandbox("docker", vec![m]))), StatusCode::BAD_REQUEST);
        let m = json!({"type": "bind", "source": s(&f.root.join("a"))});
        assert_eq!(status(check(&f, &sandbox("docker", vec![m]))), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn target_rules() {
        let f = fixture();
        for target in [
            "/tmp/x",
            "/sandbox",
            "/sandboxes/x",
            "sandbox/x",
            "/sandbox/a/../b",
            "/sandbox/./a",
            "/sandbox//a",
            "/sandbox/a//",
            "/sandbox/a\nb",
            "/sandbox/a\u{7f}",
        ] {
            let r = check(&f, &sandbox("docker", vec![bind(&f.root.join("a"), target)]));
            assert!(r.is_err(), "{target:?} was accepted");
        }
        check(&f, &sandbox("docker", vec![bind(&f.root.join("a"), "/sandbox/a/")])).unwrap();
        check(&f, &sandbox("docker", vec![bind(&f.root.join("a"), "/sandbox/a/b.c/d")])).unwrap();
    }

    #[test]
    fn sandbox_slash_target_rejected() {
        let f = fixture();
        assert_eq!(
            status(check(&f, &sandbox("docker", vec![bind(&f.root.join("a"), "/sandbox/")]))),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn duplicate_targets_with_trailing_slash_rejected() {
        let f = fixture();
        let mounts = vec![bind(&f.root.join("a"), "/sandbox/a"), bind(&f.root.join("b"), "/sandbox/a/")];
        assert_eq!(status(check(&f, &sandbox("docker", mounts))), StatusCode::FORBIDDEN);
    }

    #[test]
    fn nested_targets_rejected() {
        let f = fixture();
        let mounts = vec![bind(&f.root.join("a"), "/sandbox/a/b"), bind(&f.root.join("b"), "/sandbox/a")];
        assert_eq!(status(check(&f, &sandbox("docker", mounts))), StatusCode::FORBIDDEN);
        // A shared prefix is not nesting.
        let mounts = vec![bind(&f.root.join("a"), "/sandbox/a"), bind(&f.root.join("b"), "/sandbox/ab")];
        check(&f, &sandbox("docker", mounts)).unwrap();
    }

    #[test]
    fn targets_are_unique_per_driver_only() {
        let f = fixture();
        let req = json!({"spec": {"template": {"driver_config": {
            "docker": {"mounts": [bind(&f.root.join("a"), "/sandbox/a")]},
            "podman": {"mounts": [bind(&f.root.join("a"), "/sandbox/a")]},
        }}}});
        check(&f, &req).unwrap();
    }

    #[test]
    fn read_only_must_be_bool() {
        let f = fixture();
        let mut m = bind(&f.root.join("a"), "/sandbox/a");
        m["read_only"] = json!("yes");
        assert_eq!(status(check(&f, &sandbox("docker", vec![m]))), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn unknown_mount_field_rejected() {
        let f = fixture();
        let mut m = bind(&f.root.join("a"), "/sandbox/a");
        m["selinux_label"] = json!("Z");
        assert_eq!(status(check(&f, &sandbox("docker", vec![m]))), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn vm_limit_is_three() {
        let f = fixture();
        let mounts: Vec<_> =
            ["a", "b", "c", "d"].iter().map(|d| bind(&f.root.join(d), &format!("/sandbox/{d}"))).collect();
        assert_eq!(status(check(&f, &sandbox("vm", mounts.clone()))), StatusCode::FORBIDDEN);
        check(&f, &sandbox("vm", mounts[..3].to_vec())).unwrap();
        check(&f, &sandbox("docker", mounts)).unwrap();
        assert_eq!(limit("vm"), 3);
        assert_eq!(limit("docker"), 10);
        assert_eq!(limit("podman"), 10);
    }

    #[test]
    fn other_drivers_limit_is_ten() {
        let f = fixture();
        let mounts: Vec<_> = (0..11).map(|i| bind(&f.root.join("a"), &format!("/sandbox/m{i}"))).collect();
        assert_eq!(status(check(&f, &sandbox("podman", mounts.clone()))), StatusCode::FORBIDDEN);
        check(&f, &sandbox("podman", mounts[..10].to_vec())).unwrap();
    }

    #[test]
    fn malformed_driver_config_rejected() {
        let f = fixture();
        let req = json!({"spec": {"template": {"driver_config": {"docker": "bind"}}}});
        assert_eq!(status(check(&f, &req)), StatusCode::BAD_REQUEST);
        let req = json!({"spec": {"template": {"driver_config": {"docker": {"mounts": {"type": "bind"}}}}}});
        assert_eq!(status(check(&f, &req)), StatusCode::BAD_REQUEST);
        let req = sandbox("docker", vec![json!("/sandbox/a")]);
        assert_eq!(status(check(&f, &req)), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn driver_config_without_mounts_passes() {
        let f = fixture();
        let req = json!({"spec": {"template": {"driver_config": {"docker": {"network": "none"}}}}});
        check(&f, &req).unwrap();
        check(&f, &json!({"spec": {"template": {"image": "x"}}})).unwrap();
        check(&f, &json!({})).unwrap();
    }

    #[test]
    fn no_roots_passes_through() {
        let f = fixture();
        let dirs = HostDirs::new(&[]).unwrap();
        let req = sandbox("docker", vec![bind(&f.outside, "/tmp/x")]);
        check_request(&dirs, "CreateSandbox", true, &req).unwrap();
        check_request(&dirs, "CreateSandbox", false, &req).unwrap();
        assert!(!applies(&dirs, "CreateSandbox"));
    }

    #[test]
    fn env_key_named_driver_config_is_ignored() {
        let f = fixture();
        let req = json!({"spec": {"environment": {"driver_config": "production"}, "template": {"image": "x"}}});
        check(&f, &req).unwrap();
    }

    #[test]
    fn remote_gateway_mount_rejected() {
        let f = fixture();
        let req = sandbox("docker", vec![bind(&f.root.join("a"), "/sandbox/a")]);
        let Err(e) = check_request(&f.dirs, "CreateSandbox", false, &req) else { panic!("expected an error") };
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        assert_eq!(e.message, "mount not allowed: gateway is not local");
        let req = json!({"spec": {"template": {"image": "x", "driver_config": {"docker": {"network": "none"}}}}});
        check_request(&f.dirs, "CreateSandbox", false, &req).unwrap();
        check_request(&f.dirs, "CreateSandbox", false, &sandbox("docker", vec![])).unwrap();
    }

    #[test]
    fn template_path_is_checked() {
        let f = fixture();
        let req =
            json!({"template": {"spec": {"driver_config": {"docker": {"mounts": [bind(&f.outside, "/sandbox/x")]}}}}});
        assert_eq!(status(check_request(&f.dirs, "CreateSandboxTemplate", true, &req)), StatusCode::FORBIDDEN);
        // The sandbox path is not read for templates, nor the template path for sandboxes.
        check_request(&f.dirs, "CreateSandbox", true, &req).unwrap();
        let req = sandbox("docker", vec![bind(&f.outside, "/sandbox/x")]);
        check_request(&f.dirs, "CreateSandboxTemplate", true, &req).unwrap();
    }

    #[test]
    fn other_methods_ignored() {
        let f = fixture();
        let req = sandbox("docker", vec![bind(&f.outside, "/tmp/x")]);
        check_request(&f.dirs, "DeleteSandbox", true, &req).unwrap();
        assert!(!applies(&f.dirs, "DeleteSandbox"));
        assert!(applies(&f.dirs, "CreateSandbox"));
        assert!(applies(&f.dirs, "CreateSandboxTemplate"));
    }
}
