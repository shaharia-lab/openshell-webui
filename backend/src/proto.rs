//! Generated OpenShell gateway API types and the descriptor pool used for
//! reflection (JSON mapping, redaction, the generic call endpoint).

use std::sync::LazyLock;

use prost_reflect::DescriptorPool;

#[allow(clippy::all, clippy::pedantic, missing_docs)]
pub mod openshell {
    pub mod v1 {
        tonic::include_proto!("openshell.v1");
    }
    pub mod datamodel {
        pub mod v1 {
            tonic::include_proto!("openshell.datamodel.v1");
        }
    }
    pub mod sandbox {
        pub mod v1 {
            tonic::include_proto!("openshell.sandbox.v1");
        }
    }
    pub mod options {
        pub mod v1 {
            tonic::include_proto!("openshell.options.v1");
        }
    }
}

pub use openshell::v1 as api;

/// Gateway services reflection can resolve methods in. Being listed here does
/// not expose a method to the browser: `rpcs.rs` `ALLOWED` stays the browser
/// boundary.
pub const SERVICES: [&str; 3] =
    ["openshell.v1.OpenShell", "openshell.v1.SandboxUpdates", "openshell.v1.ServiceDiscovery"];

/// Services in the descriptor pool that reflection deliberately does not
/// resolve. When a proto refresh adds a service, decide whether to support it
/// (add it to `SERVICES`) or exclude it (add it here);
/// `every_pool_service_is_supported_or_excluded` fails until you do.
pub const EXCLUDED_SERVICES: [&str; 0] = [];

static FILE_DESCRIPTOR_SET: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/openshell_descriptor.bin"));

/// Descriptor pool with every OpenShell message, service and extension.
pub static POOL: LazyLock<DescriptorPool> =
    LazyLock::new(|| DescriptorPool::decode(FILE_DESCRIPTOR_SET).expect("embedded descriptor set is valid"));
