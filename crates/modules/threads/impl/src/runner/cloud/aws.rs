//! AWS through a CloudFormation quick-create link (OV4d). Wrapt holds no AWS
//! keys and calls no AWS API: it serves the template (`GET /runner/aws-runner.yaml`), renders the
//! link, records the row and the one-time pairing token in one transaction, and tracks the row
//! from the token alone: a claim of the token makes it `running`, an unclaimed expired token
//! makes it `failed` (the reconcile job).

use serde_json::json;
use sha2::{Digest, Sha256};
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::AuditOutcome;
use wrapt_threads_api::{
    AddMachineChoice, AwsLink, CreateRunnerServer, RunnerServer, ServerProvider, ThreadsError,
};

use super::repo::{Move, NewRow, ServerRow};
use super::{details, record, refusal, tag_of, why_not};
use crate::runner::pairing::INSTALLER;
use crate::runner::pairing::PairingSettings;
use crate::runner::pairing_api::{InstallerInputs, RunnerProgram};
use crate::runner::schema::valid_name;
use crate::service::{Failure, Service, invalid, unavailable};

/// The CloudFormation template, served at `/runner/aws-runner.yaml` for the operator to upload
/// to a bucket of their own.
pub const TEMPLATE: &str = include_str!("../../../assets/runner/aws-runner.yaml");

/// The instance types the template allows (its `AllowedValues`); a test keeps the two in step.
pub const INSTANCE_TYPES: &[&str] = &[
    "t3.large",
    "t3.xlarge",
    "m6i.large",
    "m6i.xlarge",
    "m6i.2xlarge",
];

/// The instance types the dialog offers: the operator's list, else the template's.
#[must_use]
pub(crate) fn instance_types(s: &PairingSettings) -> Vec<String> {
    if s.aws_instance_types.is_empty() {
        INSTANCE_TYPES.iter().map(|t| (*t).to_owned()).collect()
    } else {
        s.aws_instance_types.clone()
    }
}

/// An AWS region such as `eu-central-1`. The region is put in a host name, so only the shape of
/// the commercial regions is accepted.
#[must_use]
pub(crate) fn valid_region(region: &str) -> bool {
    let parts: Vec<&str> = region.split('-').collect();
    region.len() <= 25
        && parts.len() >= 3
        && parts[0].len() == 2
        && parts[0].bytes().all(|b| b.is_ascii_lowercase())
        && parts[0] != "cn"
        && !(parts[0] == "us" && parts[1] == "gov")
        && parts[1..parts.len() - 1]
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
        && parts
            .last()
            .is_some_and(|p| p.len() == 1 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The stack's name.
#[must_use]
pub(crate) fn stack_name(name: &str) -> String {
    format!("wrapt-runner-{name}")
}

/// The stack in the CloudFormation console (to find it, and to delete it).
#[must_use]
pub(crate) fn stack_url(region: &str, name: &str) -> String {
    format!(
        "https://{region}.console.aws.amazon.com/cloudformation/home?region={region}#/stacks?filteringText={}&filteringStatus=active&viewNested=true",
        encode(&stack_name(name))
    )
}

/// A URL component: everything but the unreserved characters is percent-encoded.
#[must_use]
pub(crate) fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The SHA-256 of the installer Wrapt serves: the template checks the download against it.
#[must_use]
pub(crate) fn installer_sha256() -> String {
    hex(&Sha256::digest(INSTALLER.as_bytes()))
}

/// What a link for a server that waits for Wrapt adds (OV4d2 D7).
pub(crate) struct WraptDials<'a> {
    /// The operator's copy of the installer (`[threads.cloud] aws_installer_url`).
    pub(crate) installer_url: &'a str,
    /// Wrapt's public link key line.
    pub(crate) wrapt_key: &'a str,
}

/// What the quick-create link is made from.
pub(crate) struct LinkInputs<'a> {
    /// Wrapt without a stable address (OV4d2): the server waits for Wrapt, so `CoreUrl` and
    /// `WraptUrl` are not set.
    pub(crate) wrapt_dials: Option<WraptDials<'a>>,
    pub(crate) template_url: &'a str,
    pub(crate) region: &'a str,
    pub(crate) name: &'a str,
    pub(crate) instance_type: &'a str,
    pub(crate) token: &'a str,
    pub(crate) installer: &'a InstallerInputs,
    /// The program's address and checksum: the template knows no release.
    pub(crate) program: (&'a str, &'a str),
}

/// The quick-create link: the region's console, the operator's S3 copy of the template, the stack
/// name and every parameter, all URL-encoded. The token is a plain parameter (AWS ignores
/// `NoEcho` in a link), so the link is shown once and kept nowhere.
#[must_use]
pub(crate) fn quick_create_link(i: &LinkInputs<'_>) -> String {
    let mut params: Vec<(&str, &str)> = Vec::new();
    match &i.wrapt_dials {
        None => {
            params.push(("WraptUrl", i.installer.public_origin.as_str()));
            params.push(("CoreUrl", i.installer.core_url.as_str()));
        }
        Some(dials) => {
            params.push(("WraptDials", "true"));
            params.push(("InstallerUrl", dials.installer_url));
            params.push(("WraptKey", dials.wrapt_key));
        }
    }
    let installer_sha256 = installer_sha256();
    params.extend([
        ("PairingToken", i.token),
        ("InstallerSha256", installer_sha256.as_str()),
        ("RunnerBinaryUrl", i.program.0),
        ("RunnerBinarySha256", i.program.1),
        ("ThreadImage", i.installer.thread_image.as_str()),
        ("InstanceType", i.instance_type),
        ("RunnerName", i.name),
    ]);
    let mut link = format!(
        "https://{region}.console.aws.amazon.com/cloudformation/home?region={region}#/stacks/create/review?templateURL={}&stackName={}",
        encode(i.template_url),
        encode(&stack_name(i.name)),
        region = i.region,
    );
    for (key, value) in params {
        link.push_str("&param_");
        link.push_str(key);
        link.push('=');
        link.push_str(&encode(value));
    }
    link
}

/// Creates an AWS server: checks the request, then in one transaction issues the token and
/// records the row (`requested`, `provider_ref` = the stack name). The answer carries the link.
///
/// # Errors
/// `CloudUnavailable`, `StableAddressNeeded` or `PairingUnavailable` for a missing setting,
/// `Invalid` for a name, region or instance type, `Conflict` for a name that is taken.
pub(crate) async fn create(
    service: &Service,
    cx: &Ctx,
    input: CreateRunnerServer,
) -> Result<RunnerServer, ThreadsError> {
    let deps = &service.deps;
    if let Some(why) = why_not(deps, AddMachineChoice::Aws) {
        return Err(refusal(why));
    }
    let settings = deps.pairing.settings();
    if !valid_name(&input.name) {
        return Err(invalid(
            "/name",
            "Use lowercase letters, digits and dashes, starting with a letter, up to 40 characters.",
        ));
    }
    if !valid_region(&input.region) {
        return Err(invalid(
            "/region",
            "Choose an AWS region such as eu-central-1.",
        ));
    }
    let Some(instance_type) = input.instance_type.clone() else {
        return Err(invalid("/instance_type", "Choose an instance type."));
    };
    if !instance_types(settings).contains(&instance_type) {
        return Err(invalid(
            "/instance_type",
            "Choose one of the instance types offered.",
        ));
    }
    let Some(template_url) = settings.aws_template_url.clone() else {
        return Err(ThreadsError::CloudUnavailable(
            "Not set up on this server: the server's operator adds the AWS template.".to_owned(),
        ));
    };
    // The same name rules as OV4b's token, before anything is recorded.
    service.pairing_target(cx, Some(&input.name), None).await?;
    // Wrapt without a stable address dials the server (OV4d2): a join token and a link that
    // makes the server wait for Wrapt.
    let laptop = super::laptop::on_a_laptop(deps);
    let inputs = super::laptop::inputs(settings)?;
    let RunnerProgram::File { url, sha256 } = &inputs.program else {
        return Err(ThreadsError::Unavailable);
    };
    let wrapt_key = if laptop {
        Some(super::laptop::key_line(deps).await?)
    } else {
        None
    };
    let installer_url = settings.aws_installer_url.clone();
    let id = uuid::Uuid::now_v7();
    let by = cx.principal().user_id.as_uuid();
    let now = cx.now();
    let row = NewRow {
        id,
        provider: ServerProvider::Aws,
        name: input.name.clone(),
        region: input.region.clone(),
        size: instance_type.clone(),
        price_hourly: None,
        connection_id: None,
        connection_scope: None,
        token_id: uuid::Uuid::nil(),
        tag: tag_of(id),
        by,
        firewall_port: None,
        burst: input.burst,
    };
    let (token, stored) = {
        let service = service.clone();
        let stack = stack_name(&input.name);
        service
            .clone()
            .run(cx, move |tx| {
                let (service, mut row, stack) = (service.clone(), row.clone(), stack.clone());
                Box::pin(async move {
                    let (token_id, token) =
                        super::laptop::issue(tx, &service.deps, laptop, now, &row.name, row.by)
                            .await?;
                    row.token_id = token_id;
                    super::repo::insert(tx, &row, now).await?;
                    let mv = Move {
                        provider_ref: Some(&stack),
                        ..Move::default()
                    };
                    super::repo::set_state(tx, row.id, &["requested"], "requested", &mv, now)
                        .await?;
                    let stored = super::repo::get(tx, row.id, false)
                        .await?
                        .ok_or_else(|| unavailable("server row"))?;
                    record(
                        &service,
                        tx,
                        &stored,
                        Some(("threads.runner_server_created", AuditOutcome::Success)),
                        details(&stored, &json!({"stack": stack, "burst": stored.burst})),
                        "server_created",
                    )
                    .await?;
                    Ok::<_, Failure>((token, stored))
                })
            })
            .await?
    };
    let link = quick_create_link(&LinkInputs {
        template_url: &template_url,
        region: &input.region,
        name: &input.name,
        instance_type: &instance_type,
        token: &token,
        installer: &inputs,
        program: (url, sha256),
        wrapt_dials: match (&wrapt_key, &installer_url) {
            (Some(key), Some(url)) => Some(WraptDials {
                installer_url: url,
                wrapt_key: key,
            }),
            _ => None,
        },
    });
    drop(token);
    let mut view = service
        .server_views(cx, vec![stored])
        .await?
        .pop()
        .ok_or(ThreadsError::Unavailable)?;
    view.aws_link = Some(AwsLink(link));
    Ok(view)
}

/// A claim of the server's own token: the machine exists, so the row is `running`. Called in the
/// claim's transaction, with the server row already locked.
///
/// # Errors
/// Database errors.
pub(crate) async fn claimed(
    service: &Service,
    tx: &mut Tx,
    server: &ServerRow,
    now: Timestamp,
) -> Result<(), Failure> {
    if server.provider() != Some(ServerProvider::Aws) {
        return Ok(());
    }
    let mv = Move {
        error: Some(""),
        ..Move::default()
    };
    if super::repo::set_state(tx, server.id, &["requested"], "running", &mv, now).await? {
        record(
            service,
            tx,
            server,
            None,
            serde_json::Value::Null,
            "server_running",
        )
        .await?;
    }
    Ok(())
}
