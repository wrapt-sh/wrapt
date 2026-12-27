//! The `widgets` HTTP resource (ADR-0004 D16): DTOs, handlers, the service behind them, the
//! field registry and the idempotent-replay guard. Behind the `http` feature. It holds no
//! compile-checked query: the storage functions it needs are always compiled (crate root), and
//! the runtime queries here only build on `wrapt_authz`'s visibility predicate.
//!
//! [`api`] is the whole resource, mounted at `/api/v1`; [`WidgetsHttp`] is its state.

mod dto;
mod fields;
mod guard;
mod handlers;
mod service;

use std::sync::Arc;

use utoipa_axum::routes;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_graph::Graph;
use wrapt_http::ApiRouter;

pub use dto::{Widget, WidgetCreate, WidgetPatch};
pub use fields::{STATUSES, fields};
pub use guard::WidgetReplayGuard;

/// The state the widgets handlers share: the database, the link graph and the clock. Whose
/// permissions apply is the request's [`wrapt_core::principal::Principal`] (`Ctx::principal`).
#[derive(Clone)]
pub struct WidgetsHttp {
    pub(crate) db: Db,
    pub(crate) graph: Graph,
    pub(crate) clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for WidgetsHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidgetsHttp").finish_non_exhaustive()
    }
}

impl WidgetsHttp {
    /// The state for `db`, `graph` and `clock`.
    #[must_use]
    pub fn new(db: Db, graph: Graph, clock: Arc<dyn Clock>) -> Self {
        Self { db, graph, clock }
    }
}

/// The widgets API: `POST` and `GET /api/v1/widgets`, `POST /api/v1/widgets:query`,
/// `GET` and `PATCH /api/v1/widgets/{key}` and `POST /api/v1/widgets/{key}:archive`, with the
/// operation ids `widgets_create`, `widgets_list`, `widgets_query`, `widgets_get`,
/// `widgets_update` and `widgets_archive`.
#[must_use]
pub fn api() -> ApiRouter<WidgetsHttp> {
    let widgets = ApiRouter::new()
        .routes(routes!(handlers::create, handlers::list))
        .routes(routes!(handlers::query))
        .routes(routes!(handlers::get_one, handlers::update))
        .routes(routes!(handlers::archive));
    ApiRouter::new().nest("/api/v1", widgets)
}
