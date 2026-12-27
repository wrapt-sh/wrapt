//! The shell's HTTP API under `/api/v1` (plan D8): the Inbox's endpoints. Handlers stay thin:
//! extract, call the service with the caller's `Ctx`, map to a response.

mod asks;
mod comments;
mod dto;
mod inbox;
mod instance;
mod onboarding;
mod prefs;
mod push;
mod review;
mod review_dto;
mod rum;
mod views;
mod visits;

use utoipa_axum::routes;
use wrapt_http::ApiRouter;

use crate::ShellDeps;

pub use asks::ask_routes;

/// The state the handlers share.
#[derive(Clone)]
pub(crate) struct ShellHttp {
    pub(crate) deps: ShellDeps,
    pub(crate) comments: crate::comments::Store,
}

impl std::fmt::Debug for ShellHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellHttp").finish_non_exhaustive()
    }
}

/// The shell's routes under `/api/v1`, with their state applied:
///
/// * `GET /inbox/items` (`inbox_items_list`), `GET /inbox/counts` (`inbox_counts_get`),
///   `GET /inbox/items/{id}/notification` (`inbox_item_notification_get`);
/// * `POST /inbox/items/{id}:done|:snooze|:unread|:reopen|:unsnooze` (`inbox_items_done`,
///   `inbox_items_snooze`, `inbox_items_unread`, `inbox_items_reopen`, `inbox_items_unsnooze`);
/// * `POST /inbox/items:batchUpdate` (`inbox_items_batch_update`);
/// * `GET|POST /comments` (`comments_list`, `comments_create`), `PATCH|DELETE /comments/{id}`
///   (`comments_update`, `comments_delete`);
/// * `POST /comments/{id}:close|:reopen` (`comments_close`, `comments_reopen`);
/// * `GET|POST /views` (`views_list`, `views_create`), `PATCH|DELETE /views/{id}`
///   (`views_update`, `views_delete`);
/// * `GET|PATCH /me/preferences` (`preferences_get`, `preferences_update`);
/// * `GET|POST /me/visits` (`visits_list`, `visits_create`): recent items (home-launchpad HL1);
/// * `GET|PATCH /me/push-config` (`push_config_get`, `push_config_update`),
///   `POST /me/push-subscriptions` (`push_subscription_upsert`) and
///   `POST /me/push-subscriptions:remove` (`push_subscription_remove`);
/// * `GET /onboarding` (`onboarding_get`), `POST /onboarding:complete` (`onboarding_complete`),
///   `POST /onboarding/steps/{id}:tick` (`onboarding_tick_step`);
/// * `GET /admin/onboarding/steps` (`admin_onboarding_steps_list`) and
///   `PATCH /admin/onboarding/steps/{id}` (`admin_onboarding_step_update`);
/// * `GET /admin/instance` (`admin_instance_get`), `GET /admin/instance/environment`
///   (`admin_instance_environment_get`), `GET /admin/instance/steps`
///   (`admin_instance_steps_list`), `GET /admin/instance/checklist`
///   (`admin_instance_checklist_get`), `POST /admin/instance/steps/{id}:complete|:dismiss|:reopen`
///   (`admin_instance_step_complete`, `_dismiss`, `_reopen`), `GET /admin/instance/presets`
///   (`admin_instance_presets_list`), `POST /admin/instance/presets/{id}:apply`
///   (`admin_instance_preset_apply`) and `POST /admin/instance/setup:complete`
///   (`admin_instance_setup_complete`): instance setup (OS6c);
/// * `POST /rum` (`rum_create`).
#[must_use]
pub fn routes(deps: ShellDeps) -> ApiRouter {
    deps.registry.bind_review_db(&deps.db);
    let api = ApiRouter::new()
        .routes(routes!(inbox::list))
        .routes(routes!(inbox::counts))
        .routes(routes!(inbox::notification))
        .routes(routes!(inbox::done))
        .routes(routes!(inbox::snooze))
        .routes(routes!(inbox::unread))
        .routes(routes!(inbox::reopen))
        .routes(routes!(inbox::unsnooze))
        .routes(routes!(inbox::batch_update))
        .routes(routes!(comments::list, comments::create))
        .routes(routes!(comments::update, comments::delete))
        .routes(routes!(comments::close))
        .routes(routes!(comments::reopen))
        .routes(routes!(views::list, views::create))
        .routes(routes!(views::update, views::delete))
        .routes(routes!(prefs::get, prefs::update))
        .routes(routes!(visits::list, visits::create))
        .routes(routes!(push::get, push::update))
        .routes(routes!(push::upsert))
        .routes(routes!(push::remove))
        .routes(routes!(rum::create))
        .routes(routes!(onboarding::get))
        .routes(routes!(onboarding::complete))
        .routes(routes!(onboarding::tick))
        .routes(routes!(onboarding::admin_list))
        .routes(routes!(onboarding::admin_update))
        .routes(routes!(instance::get))
        .routes(routes!(instance::environment))
        .routes(routes!(instance::steps))
        .routes(routes!(instance::checklist))
        .routes(routes!(instance::complete_step))
        .routes(routes!(instance::dismiss_step))
        .routes(routes!(instance::reopen_step))
        .routes(routes!(instance::presets))
        .routes(routes!(instance::apply_preset))
        .routes(routes!(instance::complete_setup))
        .routes(routes!(review::create, review::list))
        .routes(routes!(review::get))
        .routes(routes!(review::reject))
        .routes(routes!(review::withdraw))
        .routes(routes!(review::approve))
        .routes(routes!(review::retry))
        .routes(routes!(review::revert));
    let comments = crate::comments::Store { deps: deps.clone() };
    ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(ShellHttp { deps, comments })
}
