//! Data from this machine rather than from a gateway: the local gateway's
//! logs, the Docker containers it manages, and the host folders the operator
//! allows as sandbox bind mounts.

pub mod command;
pub mod docker;
pub mod gateway_log;
pub mod host_dirs;
pub mod mount_policy;
