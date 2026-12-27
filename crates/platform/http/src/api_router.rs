//! `ApiRouter`: an `OpenApiRouter` that also registers item custom methods (plan D11).
//!
//! A `routes!(…)` tuple whose path ends in `/{param}:<action>` keeps that public path in the
//! OpenAPI document and is registered with axum at the internal path
//! `/{param}/__wrapt_action__/<action>`; the [`RouteTable`] records both, and
//! [`layers::apply`](crate::layers::apply) rewrites the public request path to the internal one
//! before routing.

use std::convert::Infallible;

use axum::Router;
use axum::extract::Request;
use axum::response::IntoResponse;
use axum::routing::Route;
use tower::{Layer, Service};
use utoipa::openapi::path::PathItem;
use utoipa::openapi::{Components, OpenApi};
use utoipa_axum::router::{OpenApiRouter, UtoipaMethodRouter};

use crate::rewrite::ACTION_SEGMENT;
use crate::router::{ActionRoute, RouteTable, join_nested};

/// A route registration the router refused; `split` returns the first.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouterError {
    /// Two operations claim the same method and path template.
    #[error(
        "duplicate route `{method} {path}`: operation `{first}` and operation `{second}` both claim it"
    )]
    DuplicatePath {
        /// The HTTP method.
        method: &'static str,
        /// The public path template.
        path: String,
        /// The `operationId` of the first registration, or a placeholder.
        first: String,
        /// The `operationId` of the second registration, or a placeholder.
        second: String,
    },
    /// Two operations share an `operationId`.
    #[error("duplicate operationId `{id}`: used by `{first}` and by `{second}`")]
    DuplicateOperationId {
        /// The shared `operationId`.
        id: String,
        /// `METHOD path` of the first operation.
        first: String,
        /// `METHOD path` of the second operation.
        second: String,
    },
    /// Two different types register the same OpenAPI component name, so one of the two would
    /// silently document the other's shape.
    #[error(
        "duplicate schema name `{name}`: two different types register it; used by [{first}] and by [{second}]; give one a unique name"
    )]
    DuplicateSchema {
        /// The shared component name.
        name: String,
        /// The operations that reference the schema registered first.
        first: String,
        /// The operations that reference the schema registered second.
        second: String,
    },
    /// A path template axum cannot route and the dispatcher does not understand.
    #[error("invalid route path `{path}`: {reason}")]
    InvalidPath {
        /// The offending template.
        path: String,
        /// What is wrong with it.
        reason: &'static str,
    },
}

/// The parts of a finished [`ApiRouter`].
pub struct ApiParts<S = ()> {
    /// The axum router; action routes sit at their internal paths.
    pub router: Router<S>,
    /// The OpenAPI paths and schemas collected from the handlers (public paths).
    pub openapi: OpenApi,
    /// The action routes, for [`layers::apply`](crate::layers::apply).
    pub routes: RouteTable,
}

impl<S> std::fmt::Debug for ApiParts<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiParts")
            .field(
                "paths",
                &self.openapi.paths.paths.keys().collect::<Vec<_>>(),
            )
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

/// One registered operation, for duplicate detection.
#[derive(Debug, Clone)]
struct Operation {
    method: &'static str,
    path: String,
    id: Option<String>,
}

impl Operation {
    fn label(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    fn id_or_placeholder(&self) -> String {
        self.id
            .clone()
            .unwrap_or_else(|| "(no operationId)".to_owned())
    }
}

/// An `OpenApiRouter` that knows item custom methods (`/{key}:archive`).
///
/// It takes the same `routes!(…)` tuples. Registrations that cannot work (a duplicate route or
/// `operationId`, a path axum would panic on) are remembered and returned by [`Self::split`], so
/// they are startup errors, not panics.
pub struct ApiRouter<S = ()> {
    inner: OpenApiRouter<S>,
    routes: RouteTable,
    operations: Vec<Operation>,
    errors: Vec<RouterError>,
}

impl<S> std::fmt::Debug for ApiRouter<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiRouter")
            .field("operations", &self.operations)
            .field("errors", &self.errors)
            .finish_non_exhaustive()
    }
}

impl<S> Default for ApiRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<S> ApiRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    /// An empty router.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: OpenApiRouter::new(),
            routes: RouteTable::new(),
            operations: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// Registers the handlers of a `routes!(…)` tuple: their paths in the document and their
    /// method router in axum (action paths at their internal path).
    #[must_use]
    pub fn routes(mut self, (schemas, paths, method_router): UtoipaMethodRouter<S>) -> Self {
        let mut planned = Vec::new();
        let mut operations = Vec::new();
        for (path, item) in paths.paths {
            let path = if path.is_empty() {
                "/".to_owned()
            } else {
                path
            };
            match classify(&path) {
                Ok(kind) => {
                    operations.extend(operations_of(&path, &item));
                    planned.push((path, kind, item));
                }
                Err(error) => {
                    self.errors.push(error);
                    return self;
                }
            }
        }
        // The tuple's own operations clash with each other as well as with the registered ones.
        if let Some(error) =
            conflict(&self.operations, &operations).or_else(|| conflict_within(&operations))
        {
            self.errors.push(error);
            return self;
        }
        let described = operations
            .iter()
            .map(Operation::label)
            .collect::<Vec<_>>()
            .join(", ");
        let incoming = schemas.iter().map(|(name, schema)| (name, schema));
        if let Some(error) = batch_conflict(&schemas, &described)
            .or_else(|| schema_conflict(self.inner.get_openapi(), incoming, |_| described.clone()))
        {
            self.errors.push(error);
            return self;
        }
        for (path, kind, item) in planned {
            let axum_path = match &kind {
                Kind::Plain => path.clone(),
                Kind::Action(action) => {
                    let internal = internal_path(&path, action);
                    self.routes.add(ActionRoute {
                        public: path.clone(),
                        internal: internal.clone(),
                        action: action.clone(),
                    });
                    internal
                }
            };
            self.inner = self.inner.route(&axum_path, method_router.clone());
            let openapi = self.inner.get_openapi_mut();
            if let Some(existing) = openapi.paths.paths.get_mut(&path) {
                existing.merge_operations(item);
            } else {
                openapi.paths.paths.insert(path, item);
            }
        }
        self.inner
            .get_openapi_mut()
            .components
            .get_or_insert_with(Components::new)
            .schemas
            .extend(schemas);
        self.operations.extend(operations);
        self
    }

    /// Nests `router` under `path`: routes, document paths and the route table all get the
    /// prefix.
    #[must_use]
    pub fn nest(mut self, path: &str, router: Self) -> Self {
        let Self {
            inner,
            routes,
            operations,
            errors,
        } = router;
        let operations: Vec<Operation> = operations
            .into_iter()
            .map(|op| Operation {
                path: join_nested(path, &op.path),
                ..op
            })
            .collect();
        self.errors.extend(errors);
        if let Some(error) = conflict(&self.operations, &operations) {
            self.errors.push(error);
            return self;
        }
        if let Some(error) = components_conflict(self.inner.get_openapi(), inner.get_openapi()) {
            self.errors.push(error);
            return self;
        }
        self.inner = self.inner.nest(path, inner);
        self.routes.merge(routes.prefixed(path));
        self.operations.extend(operations);
        self
    }

    /// Merges `router` into this one.
    #[must_use]
    pub fn merge(mut self, router: Self) -> Self {
        let Self {
            inner,
            routes,
            operations,
            errors,
        } = router;
        self.errors.extend(errors);
        if let Some(error) = conflict(&self.operations, &operations) {
            self.errors.push(error);
            return self;
        }
        if let Some(error) = components_conflict(self.inner.get_openapi(), inner.get_openapi()) {
            self.errors.push(error);
            return self;
        }
        self.inner = self.inner.merge(inner);
        self.routes.merge(routes);
        self.operations.extend(operations);
        self
    }

    /// Applies a layer to every route registered so far (axum's `Router::layer`).
    #[must_use]
    pub fn layer<L>(mut self, layer: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        self.inner = self.inner.layer(layer);
        self
    }

    /// Supplies the state (axum's `Router::with_state`).
    #[must_use]
    pub fn with_state<S2>(self, state: S) -> ApiRouter<S2>
    where
        S2: Clone + Send + Sync + 'static,
    {
        ApiRouter {
            inner: self.inner.with_state(state),
            routes: self.routes,
            operations: self.operations,
            errors: self.errors,
        }
    }

    /// Finishes the router.
    ///
    /// # Errors
    ///
    /// The first registration problem: a duplicate method and path, a duplicate `operationId`, or
    /// a path template the dispatcher cannot route.
    pub fn split(self) -> Result<ApiParts<S>, RouterError> {
        if let Some(error) = self.errors.into_iter().next() {
            return Err(error);
        }
        let (router, openapi) = self.inner.split_for_parts();
        Ok(ApiParts {
            router,
            openapi,
            routes: self.routes,
        })
    }
}

/// How a path template is registered.
enum Kind {
    Plain,
    /// `/{param}:<action>`.
    Action(String),
}

/// `[a-z][A-Za-z0-9]*`.
fn is_action_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase()) && chars.all(|c| c.is_ascii_alphanumeric())
}

fn invalid(path: &str, reason: &'static str) -> RouterError {
    RouterError::InvalidPath {
        path: path.to_owned(),
        reason,
    }
}

/// Finds item custom methods and rejects templates axum would panic on.
fn classify(path: &str) -> Result<Kind, RouterError> {
    let mut segments = path.split('/').peekable();
    let mut kind = Kind::Plain;
    while let Some(segment) = segments.next() {
        if segment.contains(ACTION_SEGMENT) {
            return Err(invalid(path, "the segment `__wrapt_action__` is reserved"));
        }
        if !segment.contains(['{', '}']) {
            continue;
        }
        let is_last = segments.peek().is_none();
        match segment.rfind('}') {
            Some(end)
                if end + 1 == segment.len()
                    && segment.starts_with('{')
                    && segment.find('}') == Some(end) => {}
            Some(end) if segment.starts_with('{') && segment[..end].find('}').is_none() => {
                let suffix = &segment[end + 1..];
                let Some(action) = suffix.strip_prefix(':') else {
                    return Err(invalid(
                        path,
                        "a parameter segment may only be followed by `:<action>`",
                    ));
                };
                if !is_last {
                    return Err(invalid(path, "an action must be the last path segment"));
                }
                if !is_action_name(action) {
                    return Err(invalid(path, "an action name is `[a-z][A-Za-z0-9]*`"));
                }
                kind = Kind::Action(action.to_owned());
            }
            _ => {
                return Err(invalid(
                    path,
                    "a parameter must be a whole path segment, or `{param}:<action>` at the end",
                ));
            }
        }
    }
    Ok(kind)
}

/// `/w/{key}:stop` becomes `/w/{key}/__wrapt_action__/stop`.
fn internal_path(public: &str, action: &str) -> String {
    let head = public
        .strip_suffix(action)
        .and_then(|p| p.strip_suffix(':'))
        .unwrap_or(public);
    format!("{head}/{ACTION_SEGMENT}/{action}")
}

fn operations_of(path: &str, item: &PathItem) -> Vec<Operation> {
    [
        ("GET", &item.get),
        ("PUT", &item.put),
        ("POST", &item.post),
        ("DELETE", &item.delete),
        ("OPTIONS", &item.options),
        ("HEAD", &item.head),
        ("PATCH", &item.patch),
        ("TRACE", &item.trace),
    ]
    .into_iter()
    .filter_map(|(method, operation)| {
        operation.as_ref().map(|operation| Operation {
            method,
            path: path.to_owned(),
            id: operation.operation_id.clone(),
        })
    })
    .collect()
}

/// `METHOD path` of every operation of `doc` that references component schema `name`.
fn referencing(doc: &OpenApi, name: &str) -> Vec<String> {
    let needle = format!("\"#/components/schemas/{name}\"");
    let mut found = Vec::new();
    for (path, item) in &doc.paths.paths {
        let Ok(serde_json::Value::Object(methods)) = serde_json::to_value(item) else {
            continue;
        };
        for (method, operation) in methods {
            if operation.to_string().contains(&needle) {
                found.push(format!("{} {path}", method.to_uppercase()));
            }
        }
    }
    found.truncate(3);
    found
}

fn describe(found: &[String]) -> String {
    if found.is_empty() {
        "no operation references it directly".to_owned()
    } else {
        found.join(", ")
    }
}

/// A schema as JSON without its documentation text: two types that differ only in doc comments
/// document the same wire shape, so they are not a clash.
fn shape(schema: &utoipa::openapi::RefOr<utoipa::openapi::Schema>) -> Option<serde_json::Value> {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for key in ["description", "title", "example", "examples"] {
                    if map.get(key).is_some_and(|v| !v.is_object()) {
                        map.remove(key);
                    }
                }
                map.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(schema).ok()?;
    strip(&mut value);
    Some(value)
}

/// Whether two schemas document the same wire shape. Nearly every pair is equal as it stands, and
/// this runs for every shared schema at each start, so only a difference is rendered to JSON.
fn same_shape(
    a: &utoipa::openapi::RefOr<utoipa::openapi::Schema>,
    b: &utoipa::openapi::RefOr<utoipa::openapi::Schema>,
) -> bool {
    a == b || shape(a) == shape(b)
}

/// The first component name registered by two different schemas: `incoming` against what `doc`
/// has collected. `new_users` names the operations behind an incoming name.
fn schema_conflict<'a>(
    doc: &OpenApi,
    incoming: impl Iterator<
        Item = (
            &'a String,
            &'a utoipa::openapi::RefOr<utoipa::openapi::Schema>,
        ),
    >,
    new_users: impl Fn(&str) -> String,
) -> Option<RouterError> {
    let existing = &doc.components.as_ref()?.schemas;
    for (name, schema) in incoming {
        let Some(old) = existing.get(name) else {
            continue;
        };
        if !same_shape(old, schema) {
            return Some(RouterError::DuplicateSchema {
                name: name.clone(),
                first: describe(&referencing(doc, name)),
                second: new_users(name),
            });
        }
    }
    None
}

/// The first name that two different schemas of one `routes!` tuple share.
fn batch_conflict(
    schemas: &[(String, utoipa::openapi::RefOr<utoipa::openapi::Schema>)],
    described: &str,
) -> Option<RouterError> {
    let mut seen = std::collections::BTreeMap::new();
    for (name, schema) in schemas {
        if let Some(earlier) = seen.insert(name, schema)
            && !same_shape(earlier, schema)
        {
            return Some(RouterError::DuplicateSchema {
                name: name.clone(),
                first: described.to_owned(),
                second: described.to_owned(),
            });
        }
    }
    None
}

/// [`schema_conflict`] between the components of two documents about to be combined.
fn components_conflict(doc: &OpenApi, other: &OpenApi) -> Option<RouterError> {
    let incoming = &other.components.as_ref()?.schemas;
    schema_conflict(doc, incoming.iter(), |name| {
        describe(&referencing(other, name))
    })
}

/// The first clash among `operations` themselves (one `routes!` tuple).
fn conflict_within(operations: &[Operation]) -> Option<RouterError> {
    operations
        .iter()
        .enumerate()
        .find_map(|(i, later)| conflict(&operations[..i], std::slice::from_ref(later)))
}

/// The first clash between `new` and what is registered.
fn conflict(existing: &[Operation], new: &[Operation]) -> Option<RouterError> {
    for added in new {
        for old in existing {
            if old.method == added.method && old.path == added.path {
                return Some(RouterError::DuplicatePath {
                    method: added.method,
                    path: added.path.clone(),
                    first: old.id_or_placeholder(),
                    second: added.id_or_placeholder(),
                });
            }
            if let (Some(a), Some(b)) = (&old.id, &added.id)
                && a == b
            {
                return Some(RouterError::DuplicateOperationId {
                    id: a.clone(),
                    first: old.label(),
                    second: added.label(),
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("/w", true)]
    #[case("/w/{key}", true)]
    #[case("/w:query", true)]
    #[case("/w/{key}:stop", true)]
    #[case("/w/{key}:stopNow2", true)]
    #[case("/a/{x}/b/{y}:go", true)]
    #[case("/w/{key}:Stop", false)]
    #[case("/w/{key}:9x", false)]
    #[case("/w/{key}:a_b", false)]
    #[case("/w/{key}:", false)]
    #[case("/w/{key}x", false)]
    #[case("/w/x{key}", false)]
    #[case("/w/{key}:stop/parts", false)]
    #[case("/w/{a}{b}", false)]
    #[case("/w/{key}/__wrapt_action__/stop", false)]
    fn paths(#[case] path: &str, #[case] ok: bool) {
        assert_eq!(classify(path).is_ok(), ok, "{path}");
    }

    #[test]
    fn internal_paths() {
        assert_eq!(
            internal_path("/w/{key}:stop", "stop"),
            "/w/{key}/__wrapt_action__/stop"
        );
    }

    fn doc_with(schema: &str, shape: &str, operation: &str) -> OpenApi {
        serde_json::from_value(serde_json::json!({
            "openapi": "3.1.0",
            "info": {"title": "t", "version": "1"},
            "paths": {operation: {"post": {"requestBody": {"content": {"application/json": {
                "schema": {"$ref": format!("#/components/schemas/{schema}")}}}},
                "responses": {}}}},
            "components": {"schemas": {schema: {"$ref": format!("#/components/schemas/{shape}")}}},
        }))
        .unwrap()
    }

    #[test]
    fn a_schema_name_with_two_shapes_is_refused_and_names_both_owners() {
        let a = doc_with("StopBody", "StopExperiment", "/ab/{key}:stop");
        let b = doc_with("StopBody", "StopCampaign", "/campaigns/{key}:stop");
        let error = components_conflict(&a, &b).expect("a clash");
        let message = error.to_string();
        assert!(message.contains("`StopBody`"), "{message}");
        assert!(message.contains("/ab/{key}:stop"), "{message}");
        assert!(message.contains("/campaigns/{key}:stop"), "{message}");
    }

    #[test]
    fn the_same_schema_registered_twice_is_not_a_clash() {
        let a = doc_with("StopBody", "StopCampaign", "/a/{key}:stop");
        let b = doc_with("StopBody", "StopCampaign", "/b/{key}:stop");
        assert!(components_conflict(&a, &b).is_none());
    }
}
