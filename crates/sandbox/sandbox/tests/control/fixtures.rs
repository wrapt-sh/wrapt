#![allow(dead_code)]
use wrapt_threads_api::{internal::*, *};

#[allow(deprecated)] // the legacy binding fields stay until the contract step (threads-ux-v2 D4)
pub fn binding() -> ThreadBinding {
    ThreadBinding {
        schema: 1,
        thread: "TH-12".into(),
        thread_id: Some(uuid::Uuid::from_u128(
            0x0190_a1b2_0000_7000_8000_0000_0000_00aa,
        )),
        sandbox: "th-12".into(),
        generation: 1,
        resume: false,
        owner: BindingOwner {
            id: uuid::Uuid::nil(),
            handle: "@example".into(),
            display_name: "Example Developer".into(),
            git_email: "developer@wrapt.example".into(),
        },
        agent: ThreadAgent::Claude,
        model: "example-model".into(),
        autonomy: Autonomy::Autonomous,
        effort: None,
        fast: false,
        driver: DriverMode::Chat,
        kind: ThreadKind::default(),
        skills: vec![],
        library_skills: Vec::new(),
        harnesses: Vec::new(),
        session_id: None,
        size: SandboxSize::S4x16,
        image_channel: ImageChannel::Stable,
        data_sources: vec![],
        open_web: true,
        repos: vec![RepoSpec {
            repo: "example/project".into(),
            branch: "example-branch".into(),
            base_branch: "main".into(),
            created_branch: true,
            start_from: None,
        }],
        context_md: "Fictional thread".into(),
        account: None,
        seat: None,
    }
}

pub fn command() -> SandboxCommand {
    SandboxCommand {
        runner: None,
        instance_members: None,
        sandbox: "th-12".into(),
        thread: "TH-12".into(),
        generation: 1,
        desired: SandboxDesiredState::Running,
        state: SandboxState::Pending,
        attempt: 1,
        size: SandboxSize::S4x16,
        image_channel: ImageChannel::Stable,
        workspace_ref: None,
        snapshot_ref: None,
        machine: None,
        repos: binding().repos,
        binding: Some(binding()),
    }
}

pub fn machine_info() -> MachineInfo {
    MachineInfo {
        id: "harness-m-th-12-g1-claim-a1".into(),
        address: Some("10.210.0.2".parse().unwrap()),
        image: Some("wrapt-thread:stable".into()),
        limits: Some(MachineLimits {
            cpus: 4,
            memory_mib: 6144,
        }),
        zone: Some("local".into()),
        started_at: None,
        wrapt: None,
        capabilities: Vec::new(),
    }
}
