//! Helpers for the page-sharing tests (NTS-FR-91): the module's real routes for a fixed
//! principal, and the ACL every live page must have.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::Principal;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, layers, openapi, problems};
use wrapt_notes_api::{Note, Space, SpaceKind};

use super::{Fx, user};

/// The routes of the module, answering `principal` whatever happens to its access later: the way a
/// process answers while its cached principal is older than a change (identity caches it for 30 s).
pub struct Caller {
    app: HttpApp,
}

impl Caller {
    pub async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, "Bearer tok")
            .header(header::ORIGIN, "https://wrapt.example")
            .header("x-csrf-token", "csrf-fictional");
        let body = match body {
            Some(json) => {
                let bytes = serde_json::to_vec(&json).unwrap();
                request = request
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len());
                Body::from(bytes)
            }
            None => Body::empty(),
        };
        let response = tower::ServiceExt::oneshot(self.app.clone(), request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        (status, value)
    }

    pub async fn get(&self, path: &str) -> (u16, Value) {
        self.send("GET", path, None).await
    }

    /// `GET` that must answer `200`.
    pub async fn ok(&self, path: &str) -> Value {
        let (status, body) = self.get(path).await;
        assert_eq!(status, 200, "GET {path}: {body}");
        body
    }

    pub async fn share(&self, key: &str, with: u128, role: &str) -> (u16, Value) {
        self.send(
            "POST",
            &format!("/api/v1/notes/{key}/shares"),
            Some(json!({"user_id": user(with), "role": role})),
        )
        .await
    }

    pub async fn unshare(&self, key: &str, with: u128) -> (u16, Value) {
        let path = format!("/api/v1/notes/{key}/shares/{}", user(with).as_uuid());
        self.send("DELETE", &path, None).await
    }

    pub async fn set_role(&self, key: &str, with: u128, role: &str) -> (u16, Value) {
        let path = format!("/api/v1/notes/{key}/shares/{}", user(with).as_uuid());
        self.send("PATCH", &path, Some(json!({"role": role}))).await
    }

    /// The keys of the Shared section.
    pub async fn shared(&self) -> Vec<String> {
        self.ok("/api/v1/notes/shared").await["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["key"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl Fx {
    pub fn caller_for(&self, principal: &Principal) -> Caller {
        let parts = wrapt_notes::routes(self.deps.clone()).split().unwrap();
        let doc = openapi::finish(parts.openapi);
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let auth = StaticAuthenticator::new().with_token(
            "tok",
            Authenticated {
                principal: Arc::new(principal.clone()),
                credential_id: Uuid::now_v7(),
                access_fingerprint: "fp-fictional".to_owned(),
                csrf_token: Some("csrf-fictional".to_owned()),
            },
        );
        let cx = Arc::new(HttpContext::new(
            HttpConfig::new("https://wrapt.example"),
            Arc::new(auth),
            self.deps.clock.clone(),
        ));
        Caller {
            app: layers::apply(router, &parts.routes, cx),
        }
    }

    /// The routes for `user(n)` with the access they have now.
    pub async fn caller(&self, n: u128) -> Caller {
        self.caller_for(self.cx_of(n).await.principal())
    }

    /// The private space of `user(n)`.
    pub async fn private(&self, n: u128) -> Space {
        let cx = self.cx_of(n).await;
        self.service
            .list_spaces(&cx)
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.kind == SpaceKind::Private)
            .unwrap()
    }

    /// Shares `note` as `by`, who must be allowed to.
    pub async fn share(&self, by: u128, note: &Note, with: u128, role: &str) {
        let (status, body) = self.caller(by).await.share(&note.key, with, role).await;
        assert_eq!(status, 201, "{body}");
    }

    pub async fn unshare(&self, by: u128, note: &Note, with: u128) {
        let (status, body) = self.caller(by).await.unshare(&note.key, with).await;
        assert_eq!(status, 204, "{body}");
    }

    /// Checks the ACL of every page, worked out here again from the tree and the shares: a live
    /// page has what its space gives and the shares on it and above; a page in the trash has what
    /// its space gives. The graph's copy is the same.
    pub async fn assert_acls(&self) {
        type Row = (
            Uuid,
            i64,
            Option<Uuid>,
            Uuid,
            String,
            Vec<Uuid>,
            bool,
            String,
            Option<Uuid>,
            Option<String>,
            Option<Vec<Uuid>>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT n.id, n.number, n.parent_id, n.space_id, n.visibility, n.acl_principals,
                    n.deleted_at IS NOT NULL, s.kind, s.owner_id, e.visibility, e.acl_principals
               FROM notes.note n JOIN notes.space s ON s.id = n.space_id
               LEFT JOIN graph.entity e ON e.id = n.id",
        )
        .fetch_all(self.test.admin())
        .await
        .unwrap();
        let shares: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT id, note_id FROM notes.page_share")
            .fetch_all(self.test.admin())
            .await
            .unwrap();
        let mut by_note: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
        for (id, note) in shares {
            by_note.entry(note).or_default().push(id);
        }
        let live: HashMap<Uuid, Option<Uuid>> =
            rows.iter().filter(|r| !r.6).map(|r| (r.0, r.2)).collect();
        for row in &rows {
            let (visibility, mut want) = match row.7.as_str() {
                "workspace" => ("org", BTreeSet::new()),
                "restricted" => ("restricted", BTreeSet::from([row.3])),
                _ => ("restricted", row.8.into_iter().collect()),
            };
            let mut at = (!row.6).then_some(row.0);
            while let Some(id) = at {
                want.extend(by_note.get(&id).into_iter().flatten().copied());
                at = live
                    .get(&id)
                    .copied()
                    .flatten()
                    .filter(|p| live.contains_key(p));
            }
            let want: Vec<Uuid> = want.into_iter().collect();
            assert_eq!((row.4.as_str(), &row.5), (visibility, &want), "N-{}", row.1);
            if let (Some(seen), Some(acl)) = (&row.9, &row.10) {
                assert_eq!(
                    (seen.as_str(), acl),
                    (visibility, &want),
                    "graph N-{}",
                    row.1
                );
            }
        }
    }
}
