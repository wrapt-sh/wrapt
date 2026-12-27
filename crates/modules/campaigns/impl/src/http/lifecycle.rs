//! The lifecycle actions: `POST /campaigns/{key}:<action>`.

use axum::extract::{Path, State};
use axum::response::Response;
use utoipa_axum::routes;
use wrapt_campaigns_api::{
    Campaign, CampaignsService, CloseCampaign, CorrectVerdict, LifecycleCommand, PauseCampaign,
    ReopenCampaign, StopCampaign,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, precondition};

use super::{Empty, body, ok, outcome, problem, versioned};
use crate::service::Service;

body!(PauseBody, PauseCampaign);
body!(StopCampaignBody, StopCampaign);
body!(CloseCampaignBody, CloseCampaign);
body!(ReopenBody, ReopenCampaign);
body!(CorrectBody, CorrectVerdict);

async fn run(
    s: &Service,
    cx: &Ctx,
    key: &str,
    if_match: &IfMatch,
    command: LifecycleCommand,
) -> Result<Response, ApiError> {
    let expected = precondition(if_match, None)?.expected();
    let done = s.act(cx, key, command, expected).await.map_err(problem)?;
    Ok(outcome(done, |c: Campaign| {
        ok(versioned(c.version, c.id.as_uuid(), c))
    }))
}

macro_rules! action {
    ($name:ident, $path:literal, $id:literal, $doc:literal, $command:expr) => {
        #[doc = $doc]
        #[utoipa::path(post, path = $path, operation_id = $id, tag = "campaigns",
            params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
            request_body = Empty,
            responses(
                (status = 200, description = "The campaign", body = Campaign, headers(("ETag" = String))),
                (status = 202, description = "An agent's action waits for review", body = super::Proposed),
            ))]
        async fn $name(
            State(s): State<Service>,
            cx: Ctx,
            Path(key): Path<String>,
            if_match: IfMatch,
            Json(_): Json<Empty>,
        ) -> Result<Response, ApiError> {
            run(&s, &cx, &key, &if_match, $command).await
        }
    };
}

action!(
    plan,
    "/campaigns/{key}:plan",
    "campaigns_plan",
    "Draft to planned; needs an owner, a start date and a channel.",
    LifecycleCommand::Plan
);
action!(
    launch,
    "/campaigns/{key}:launch",
    "campaigns_launch",
    "Planned to live; needs a goal, a valid slug and a tracked link or the reason it is not trackable.",
    LifecycleCommand::Launch
);
action!(
    resume,
    "/campaigns/{key}:resume",
    "campaigns_resume",
    "Paused to live.",
    LifecycleCommand::Resume
);
action!(
    complete,
    "/campaigns/{key}:complete",
    "campaigns_complete",
    "Live to completed.",
    LifecycleCommand::Complete
);
action!(
    measure,
    "/campaigns/{key}:measure",
    "campaigns_measure",
    "Stopped or completed to measuring; the owner or an administrator.",
    LifecycleCommand::Measure
);

macro_rules! action_with {
    ($name:ident, $path:literal, $id:literal, $doc:literal, $body:ident, $variant:ident) => {
        #[doc = $doc]
        #[utoipa::path(post, path = $path, operation_id = $id, tag = "campaigns",
            params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
            request_body = $body,
            responses(
                (status = 200, description = "The campaign", body = Campaign, headers(("ETag" = String))),
                (status = 202, description = "An agent's action waits for review", body = super::Proposed),
            ))]
        async fn $name(
            State(s): State<Service>,
            cx: Ctx,
            Path(key): Path<String>,
            if_match: IfMatch,
            Json(body): Json<$body>,
        ) -> Result<Response, ApiError> {
            run(&s, &cx, &key, &if_match, LifecycleCommand::$variant(body.0)).await
        }
    };
}

action_with!(
    pause,
    "/campaigns/{key}:pause",
    "campaigns_pause",
    "Live to paused, with an optional note.",
    PauseBody,
    Pause
);
action_with!(
    stop,
    "/campaigns/{key}:stop",
    "campaigns_stop",
    "Live or paused to stopped, with a reason; open tasks are kept or cancelled.",
    StopCampaignBody,
    Stop
);
action_with!(
    close,
    "/campaigns/{key}:close",
    "campaigns_close",
    "Measuring to closed with the verdict; every readout window must be taken or waived.",
    CloseCampaignBody,
    Close
);
action_with!(
    reopen,
    "/campaigns/{key}:reopen",
    "campaigns_reopen",
    "Stopped to live; administrators only, audited.",
    ReopenBody,
    Reopen
);
action_with!(
    correct_verdict,
    "/campaigns/{key}:correctVerdict",
    "campaigns_correct_verdict",
    "Corrects the learning of a closed campaign; the previous text is kept in the corrections.",
    CorrectBody,
    CorrectVerdict
);

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(plan))
        .routes(routes!(launch))
        .routes(routes!(pause))
        .routes(routes!(resume))
        .routes(routes!(stop))
        .routes(routes!(complete))
        .routes(routes!(measure))
        .routes(routes!(close))
        .routes(routes!(reopen))
        .routes(routes!(correct_verdict))
}
