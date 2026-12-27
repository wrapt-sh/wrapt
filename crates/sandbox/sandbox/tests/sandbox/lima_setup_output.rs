#![allow(clippy::unwrap_used, clippy::expect_used)]

//! What the Lima setup leaves in the VM is what the Docker provider needs to start a machine.
//! Every name comes from `wrapt-lima`'s constants, never a literal.
//! The fake daemon holds exactly the setup's output: the template's daemon label, the plane
//! network, the mirror container and the stable thread image.

use wrapt_lima::{
    MIRROR_CONTAINER, MIRROR_IMAGE, PLANE_NETWORK, STABLE_TAG, TEMPLATE, THREAD_IMAGE_REPOSITORY,
    THREADS_VM_LABEL,
};
use wrapt_sandbox::{
    local::{LocalConfig, LocalProvider, docker::*},
    provider::*,
    testing::fake_docker::FakeDocker,
};

fn stable_image() -> String {
    format!("{THREAD_IMAGE_REPOSITORY}:{STABLE_TAG}")
}

/// A daemon as the setup leaves it. `image` and `mirror` switch the two parts off.
async fn vm(label: &str, image: bool, mirror: bool) -> FakeDocker {
    let docker = FakeDocker::default();
    // Start from nothing: the fake's defaults already carry images and a mirror.
    for tag in ["stable", "canary"] {
        docker
            .remove_image(&format!("{THREAD_IMAGE_REPOSITORY}:{tag}"))
            .await;
    }
    docker
        .remove_container(MIRROR_CONTAINER, true)
        .await
        .unwrap();
    let mut info = docker.info().await.unwrap();
    info.labels = vec![label.to_string()];
    docker.set_info(info).await;
    if image {
        docker
            .publish_image(&stable_image(), "sha256:setup-stable")
            .await;
    }
    if mirror {
        docker
            .create_network(NetworkSpec {
                name: PLANE_NETWORK.into(),
                internal: false,
                options: Default::default(),
                labels: Default::default(),
            })
            .await
            .unwrap();
        docker
            .publish_image(MIRROR_IMAGE, "sha256:setup-mirror")
            .await;
        docker
            .create_container(ContainerSpec {
                name: MIRROR_CONTAINER.into(),
                image: MIRROR_IMAGE.into(),
                hostname: None,
                labels: Default::default(),
                privileged: false,
                runtime: None,
                cgroupns_private: false,
                tmpfs: Default::default(),
                mounts: vec![],
                network: NetworkAttachment::Named(PLANE_NETWORK.into()),
                memory_bytes: None,
                memory_swap_bytes: None,
                nano_cpus: None,
                cap_add: vec![],
                entrypoint: None,
                cmd: None,
                stop_timeout_secs: None,
                env: vec![],
            })
            .await
            .unwrap();
        docker.start_container(MIRROR_CONTAINER).await.unwrap();
    }
    docker
}

fn claim() -> ClaimRequest {
    ClaimRequest {
        token: "setup-output".parse().unwrap(),
        sandbox: "fictional-thread".parse().unwrap(),
        launch: LaunchSettings {
            size: Size::EightX32,
            channel: ImageChannel::Stable,
            thread: Some("TH-73".parse().unwrap()),
        },
        zone: None,
    }
}

async fn start(docker: FakeDocker) -> Result<Machine, SandboxError> {
    LocalProvider::connect(LocalConfig::default(), docker)
        .await?
        .claim(&claim())
        .await
}

#[test]
fn lima_setup_output_template_sets_the_daemon_label() {
    assert!(TEMPLATE.contains(THREADS_VM_LABEL), "{THREADS_VM_LABEL}");
}

#[tokio::test]
async fn lima_setup_output_lets_the_local_provider_start_a_machine() {
    let machine = start(vm(THREADS_VM_LABEL, true, true).await).await.unwrap();
    assert_eq!(machine.image.reference, stable_image());
}

#[tokio::test]
async fn lima_setup_output_without_the_thread_image_is_image_missing() {
    let err = start(vm(THREADS_VM_LABEL, false, true).await)
        .await
        .unwrap_err();
    assert!(matches!(err, SandboxError::ImageMissing(_)), "{err:?}");
}

#[tokio::test]
async fn lima_setup_output_without_the_mirror_is_plane_unavailable() {
    let err = start(vm(THREADS_VM_LABEL, true, false).await)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, SandboxError::PlaneUnavailable(name) if name == MIRROR_CONTAINER),
        "{err:?}"
    );
}
