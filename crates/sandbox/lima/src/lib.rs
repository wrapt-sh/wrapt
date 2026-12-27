//! Setup of a Lima VM for Docker threads (OV4i, ADR-0117 section 3, ADR-0092).
//!
//! One implementation of every step, shared by `wrapt runner lima setup` and the server's
//! "Lima on this computer" job. Every external tool (`limactl`, the `docker` command-line tool
//! for the image build) goes through [`Tools`], so tests drive it with fake binaries. Nothing
//! here deletes, stops or removes anything. Third-party crates only (ADR-0002).

mod error;
mod image;
mod plane;
mod tools;
mod vm;

pub use error::LimaError;
pub use image::{
    BUILD_MIN_FREE_GIB, CANARY_TAG, STABLE_TAG, THREAD_IMAGE_REPOSITORY, build_image,
    image_present, promote_image, pull_image, vm_free_kib,
};
pub use plane::{
    MIRROR_CONTAINER, MIRROR_IMAGE, MIRROR_VOLUME, PLANE_BRIDGE, PLANE_NETWORK, PlaneOutcome,
    ensure_plane,
};
pub use tools::{OUTPUT_CAP, Ran, Tools};
pub use vm::{
    Existing, GUARD, Sizes, TEMPLATE, THREADS_VM_LABEL, TemplateWrite, VmOutcome, apply_guard,
    check_mounts, check_version, ensure_vm, require_sysbox, socket, start_vm, sysbox_available,
    valid_ports, valid_vm_name, version_ok, write_template,
};
