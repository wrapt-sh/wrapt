//! Templates (plan BD1b task 7, PRD-11 BRD-FR-60 to 63): the built-in templates (portable board
//! JSON in `templates/*.json`, embedded), company templates (boards with `is_template`), the
//! picker's list, "Save as template" and instantiation with fresh ids.
//!
//! A company template is a separate board holding a copy of the document, so saving leaves the
//! source board untouched. Whoever can see a template can use it; only its owner and admins
//! (owners of every `org` board) edit or remove it, which `Service::authorize` and the
//! collaboration authority enforce for `is_template` boards.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::{Action, ModuleTerm, Visible, visibility_predicate_in_project};
use wrapt_boards_api::{
    BoardItem, BoardJson, BoardRecord, BoardRole, BoardTemplate, BoardTemplateSavedV1,
    BoardVisibility, BoardsError, MAX_DESCRIPTION, MAX_TITLE, MODULE, PreviewShape, Reuse,
    ReuseHooks, SaveAsTemplate, SaveFrameAsTemplate, Stamp, TemplateKind, TemplatePreview,
    TemplateShape, item_id_from_bytes, reuse_items,
};
use wrapt_core::actor::Actor;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::fragment;

use crate::boards::{Spec, check_title, to_board};
use crate::docs::ItemOp;
use crate::events::TEMPLATE_SAVED;
use crate::repo::{self, Which, parse_key};
use crate::roles::{Access, Need, effective_role};
use crate::service::{Failure, Service, me, require_module, unavailable};

/// A built-in template: its picker metadata and its portable board.
#[derive(Debug, Clone)]
pub struct BuiltinTemplate {
    /// The id `CreateBoard.template` takes.
    pub id: String,
    /// The name.
    pub title: String,
    /// What it is for.
    pub description: String,
    /// The picker category.
    pub category: String,
    /// The items, as shipped.
    pub board: BoardJson,
}

const FILES: [&str; 10] = [
    include_str!("../templates/blank.json"),
    include_str!("../templates/retro.json"),
    include_str!("../templates/kanban.json"),
    include_str!("../templates/storymap.json"),
    include_str!("../templates/flow.json"),
    include_str!("../templates/brainstorm.json"),
    include_str!("../templates/swot.json"),
    include_str!("../templates/journey.json"),
    include_str!("../templates/prioritisation.json"),
    include_str!("../templates/sprint.json"),
];

fn parse(text: &str) -> Option<BuiltinTemplate> {
    let board: BoardJson = serde_json::from_str(text).ok()?;
    let meta = board.extra.get("template")?;
    let field = |key: &str| meta.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(BuiltinTemplate {
        id: field("id")?,
        title: field("title")?,
        description: field("description")?,
        category: field("category")?,
        board,
    })
}

/// The built-in templates, Blank first.
#[must_use]
pub fn builtin_templates() -> &'static [BuiltinTemplate] {
    static ALL: OnceLock<Vec<BuiltinTemplate>> = OnceLock::new();
    ALL.get_or_init(|| {
        FILES
            .iter()
            .filter_map(|text| {
                let parsed = parse(text);
                if parsed.is_none() {
                    tracing::error!("a built-in board template cannot be read");
                }
                parsed
            })
            .collect()
    })
}

/// The items of a frame template: the frame (made a root), its children and the connectors that
/// touch them, with fresh ids. A connector end on an item outside the frame becomes a free end at
/// its captured point; a connector with no end inside, or an outside end without a captured
/// point, is dropped.
fn frame_subtree(
    items: &[BoardItem],
    frame_id: &str,
    stamp: &Stamp,
) -> Result<Vec<BoardItem>, wrapt_boards_api::ItemError> {
    let inside: BTreeSet<&str> = items
        .iter()
        .filter(|i| i.id == frame_id || i.p.as_deref() == Some(frame_id))
        .map(|i| i.id.as_str())
        .collect();
    let mut chosen: Vec<BoardItem> = items
        .iter()
        .filter(|i| inside.contains(i.id.as_str()) && i.t != "connector")
        .cloned()
        .collect();
    chosen.sort_by_key(|i| i.id != frame_id);
    for item in items.iter().filter(|i| i.t == "connector") {
        let Some(c) = item.c.as_ref() else { continue };
        let attached_in =
            |e: &wrapt_boards_api::Endpoint| e.i.as_deref().is_some_and(|i| inside.contains(i));
        let usable =
            |e: &wrapt_boards_api::Endpoint| e.i.is_none() || attached_in(e) || e.pt.is_some();
        if (attached_in(&c.a) || attached_in(&c.b)) && usable(&c.a) && usable(&c.b) {
            chosen.push(item.clone());
        }
    }
    if let Some(frame) = chosen.first_mut() {
        frame.p = None;
    }
    reuse_items(&chosen, Reuse::Template, &mut RandomIds, stamp)
}

/// The most shapes a preview draws.
const PREVIEW_SHAPES: usize = 40;

fn preview_of(items: &[BoardItem]) -> Option<TemplatePreview> {
    let boxes = crate::projection::world_boxes(items);
    let mut drawn: Vec<(&BoardItem, [f64; 4])> = items
        .iter()
        .filter(|i| i.t != "connector")
        .filter_map(|i| boxes.get(i.id.as_str()).map(|b| (i, *b)))
        .collect();
    if drawn.is_empty() {
        return None;
    }
    let min =
        |pick: fn(&[f64; 4]) -> f64| drawn.iter().map(|(_, b)| pick(b)).fold(f64::MAX, f64::min);
    let max =
        |pick: fn(&[f64; 4]) -> f64| drawn.iter().map(|(_, b)| pick(b)).fold(f64::MIN, f64::max);
    let (x, y) = (min(|b| b[0]), min(|b| b[1]));
    let (right, bottom) = (max(|b| b[0] + b[2]), max(|b| b[1] + b[3]));
    drawn.sort_by_key(|(i, _)| i.t != "frame");
    let shapes = drawn
        .into_iter()
        .take(PREVIEW_SHAPES)
        .map(|(item, b)| PreviewShape {
            t: item.t.clone(),
            x: b[0],
            y: b[1],
            w: b[2],
            h: b[3],
            color: ["fill", "c"]
                .iter()
                .find_map(|k| item.s.get(*k).and_then(Value::as_str))
                .map(str::to_owned),
        })
        .collect();
    Some(TemplatePreview {
        x,
        y,
        width: right - x,
        height: bottom - y,
        shapes,
    })
}

fn invalid_template(message: &str) -> Failure {
    Failure::Error(BoardsError::Invalid(vec![FieldError::new(
        "/template",
        "unknown_template",
        message,
    )]))
}

/// The actor as `by` of an item: `user:<uuid>` or `agent:<thread ref>`.
pub(crate) fn actor_id(actor: &Actor) -> String {
    match actor {
        Actor::Agent { agent, .. } => format!("agent:{}", agent.reference),
        other => format!("user:{}", other.user_id().as_uuid()),
    }
}

/// Fresh random item ids; paste ranks are not used by template use.
struct RandomIds;

impl ReuseHooks for RandomIds {
    fn new_id(&mut self) -> String {
        let bytes = *Uuid::new_v4().as_bytes();
        let mut nine = [0_u8; 9];
        nine.copy_from_slice(&bytes[..9]);
        item_id_from_bytes(nine)
    }
    fn rank_z(&mut self, old: &str) -> String {
        old.to_owned()
    }
    fn rank_pr(&mut self, old: &str) -> String {
        old.to_owned()
    }
}

/// A template ready to be used: where it came from and its items with new ids.
pub(crate) struct Instance {
    /// What `source.ref` records: the built-in id or the template board's key.
    pub(crate) reference: String,
    /// The template's own title (the new board's default).
    pub(crate) title: String,
    /// The items with fresh ids and rewritten references.
    pub(crate) items: Vec<BoardItem>,
    /// The template board's data class: the new board carries it, so its contents stay protected.
    pub(crate) data_class: Option<String>,
}

impl Service {
    /// Reads template `id` (a built-in id or a company template board's key) and prepares its
    /// items for a new board of `cx`'s caller.
    pub(crate) async fn instantiate(&self, cx: &Ctx, id: &str) -> Result<Instance, Failure> {
        let (reference, title, items, data_class) =
            if let Some(builtin) = builtin_templates().iter().find(|t| t.id == id) {
                (
                    builtin.id.clone(),
                    builtin.title.clone(),
                    builtin.board.items.clone(),
                    None,
                )
            } else {
                let Some(which @ Which::Number(_)) = parse_key(id) else {
                    return Err(invalid_template("There is no such template."));
                };
                let mut tx = self.begin_write(cx).await?;
                let loaded = match self
                    .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
                    .await
                {
                    Ok(loaded) => loaded,
                    Err(Failure::Error(BoardsError::NotFound | BoardsError::Forbidden)) => {
                        return Err(invalid_template("There is no such template."));
                    }
                    Err(other) => return Err(other),
                };
                tx.rollback().await?;
                let row = loaded.row;
                if !row.is_template
                    || row.template_kind != TemplateShape::Board.as_str()
                    || row.deleted_at.is_some()
                    || row.archived_at.is_some()
                {
                    return Err(invalid_template("There is no such template."));
                }
                let items = self.deps.docs.load_items(row.id).await?;
                (row.key(), row.title.clone(), items, row.data_class.clone())
            };
        let stamp = Stamp {
            by: actor_id(cx.actor()),
            ts: cx.now().as_jiff().as_millisecond(),
        };
        let items = reuse_items(&items, Reuse::Template, &mut RandomIds, &stamp).map_err(|e| {
            tracing::error!(error = %e, template = id, "a template cannot be instantiated");
            unavailable(e)
        })?;
        Ok(Instance {
            reference,
            title,
            items,
            data_class,
        })
    }

    /// A board's items prepared for creation without a template (the demo dataset): fresh
    /// ids and stamps, as for a template.
    pub(crate) fn prepared_instance(
        cx: &Ctx,
        reference: &str,
        title: &str,
        items: &[BoardItem],
    ) -> Result<Instance, Failure> {
        let stamp = Stamp {
            by: actor_id(cx.actor()),
            ts: cx.now().as_jiff().as_millisecond(),
        };
        let items =
            reuse_items(items, Reuse::Template, &mut RandomIds, &stamp).map_err(unavailable)?;
        Ok(Instance {
            reference: reference.to_owned(),
            title: title.to_owned(),
            items,
            data_class: None,
        })
    }

    /// The picker's list: built-ins, then the company templates the caller can see.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn templates_list(&self, cx: &Ctx) -> Result<Vec<BoardTemplate>, Failure> {
        self.templates_of(cx, TemplateShape::Board).await
    }

    /// The templates of one shape: for boards, the built-ins then the company templates the
    /// caller can see; for frames, only the company ones.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn templates_of(
        &self,
        cx: &Ctx,
        shape: TemplateShape,
    ) -> Result<Vec<BoardTemplate>, Failure> {
        self.enabled(cx)?;
        let principal = cx.principal();
        if !wrapt_authz::module_readable(principal, MODULE) {
            return Err(BoardsError::NotFound.into());
        }
        let builtins: &[BuiltinTemplate] = if shape == TemplateShape::Board {
            builtin_templates()
        } else {
            &[]
        };
        let mut out: Vec<BoardTemplate> = builtins
            .iter()
            .map(|t| BoardTemplate {
                id: t.id.clone(),
                kind: TemplateKind::Builtin,
                title: t.title.clone(),
                description: t.description.clone(),
                category: t.category.clone(),
                item_count: i32::try_from(t.board.items.len()).unwrap_or(i32::MAX),
                preview: preview_of(&t.board.items),
                reference: None,
                thumbnail_file_id: None,
                owner_id: None,
                editable: false,
                shape: TemplateShape::Board,
            })
            .collect();
        let mut q = QueryBuilder::<Postgres>::new("SELECT ");
        q.push(repo::COLS).push(" FROM boards.board b WHERE ");
        fragment::push(
            &mut q,
            &visibility_predicate_in_project(
                principal,
                "b",
                Visible::Content,
                ModuleTerm::Fixed(MODULE),
                crate::scope::PROJECT_TERM,
            )
            .map_err(crate::service::denied)?,
        );
        q.push(
            " AND b.is_template AND b.deleted_at IS NULL AND b.archived_at IS NULL
              AND b.template_kind = ",
        );
        q.push_bind(shape.as_str());
        q.push(" ORDER BY lower(b.template_category), lower(b.title), b.id");
        let mut tx = self.begin(cx).await?;
        let rows = q.build().fetch_all(&mut *tx).await?;
        let boards: Vec<repo::BoardRow> =
            rows.iter().map(repo::board_row).collect::<Result<_, _>>()?;
        let ids: Vec<Uuid> = boards.iter().map(|b| b.id).collect();
        let member_rows = repo::rows_for(&mut tx, &ids, &principal.principal_ids).await?;
        tx.rollback().await?;
        for row in boards {
            let rows: Vec<(Uuid, BoardRole)> = member_rows
                .iter()
                .filter(|(b, _, _)| *b == row.id)
                .map(|(_, p, r)| (*p, *r))
                .collect();
            let role = effective_role(
                principal,
                &Access {
                    owner: row.owner_id,
                    visibility: row.authz_visibility(),
                    org_role: row.org_role,
                    members: &rows,
                },
            );
            // The preview is drawn from the template board's items, like a built-in's.
            let preview = if row.item_count > 0 {
                preview_of(&self.deps.docs.load_items(row.id).await?)
            } else {
                None
            };
            out.push(BoardTemplate {
                id: row.key(),
                kind: TemplateKind::Company,
                title: row.title.clone(),
                description: row.description.clone(),
                category: row.template_category.clone().unwrap_or_default(),
                item_count: row.item_count,
                preview,
                reference: Some(row.key()),
                thumbnail_file_id: row.thumbnail_file_id,
                owner_id: Some(crate::service::user(row.owner_id)),
                editable: role == Some(BoardRole::Owner),
                shape,
            });
        }
        Ok(out)
    }

    /// Saves a copy of a board as a company template (the board's owner; agents never).
    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn save_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveAsTemplate,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        self.publish_template(cx, key, input, None, Need::Own, client_key)
            .await
    }

    /// Saves one frame of a board, with its children and the connectors inside it, as a company
    /// frame template (any editor of the board; agents never).
    #[tracing::instrument(skip_all, fields(board = %key))]
    pub(crate) async fn save_frame_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveFrameAsTemplate,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        let SaveFrameAsTemplate {
            frame_id,
            title,
            category,
            description,
        } = input;
        self.publish_template(
            cx,
            key,
            SaveAsTemplate {
                title,
                category,
                description,
            },
            Some(&frame_id),
            Need::Write,
            client_key,
        )
        .await
    }

    /// A company template's items as portable board JSON. Whoever can read the template can read
    /// its content; everyone else (and anything that is not a live template) gets `NotFound`.
    #[tracing::instrument(skip_all, fields(template = %key))]
    pub(crate) async fn template_content(&self, cx: &Ctx, key: &str) -> Result<BoardJson, Failure> {
        self.enabled(cx)?;
        let Some(which @ Which::Number(_)) = parse_key(key) else {
            return Err(BoardsError::NotFound.into());
        };
        let mut tx = self.begin(cx).await?;
        let loaded = match self
            .authorize(&mut tx, cx, which, Action::Read, Need::Read, false)
            .await
        {
            Ok(loaded) => loaded,
            Err(Failure::Error(BoardsError::Forbidden)) => {
                return Err(BoardsError::NotFound.into());
            }
            Err(other) => return Err(other),
        };
        tx.rollback().await?;
        let row = loaded.row;
        if !row.is_template || row.deleted_at.is_some() || row.archived_at.is_some() {
            return Err(BoardsError::NotFound.into());
        }
        Ok(BoardJson::new(self.deps.docs.load_items(row.id).await?))
    }

    async fn publish_template(
        &self,
        cx: &Ctx,
        key: &str,
        input: SaveAsTemplate,
        frame_id: Option<&str>,
        need: Need,
        client_key: Option<&str>,
    ) -> Result<BoardRecord, Failure> {
        self.enabled(cx)?;
        require_module(cx.principal(), Action::Write).map_err(|e| match e {
            BoardsError::NotFound => BoardsError::Forbidden,
            other => other,
        })?;
        let which = parse_key(key).ok_or(BoardsError::NotFound)?;
        let title = input.title.as_deref().map(check_title).transpose()?;
        let category = match input.category.as_deref().map(str::trim) {
            None | Some("") => "Company",
            Some(c) if c.chars().count() > 64 => {
                return Err(BoardsError::Invalid(vec![FieldError::new(
                    "/category",
                    "too_long",
                    "The category must be at most 64 characters.",
                )])
                .into());
            }
            Some(c) => c,
        };
        if let Some(d) = input.description.as_deref()
            && d.chars().count() > MAX_DESCRIPTION
        {
            return Err(BoardsError::Invalid(vec![FieldError::new(
                "/description",
                "too_long",
                "The description must be at most 10,000 characters.",
            )])
            .into());
        }
        let hint = self.archived_hint(cx, which, Action::Share).await;
        let mut tx = self.begin_write(cx).await?;
        // Publishing a whole board to the company is the owner's call; a frame may be saved by
        // any editor.
        let loaded = self
            .authorize_known(&mut tx, cx, which, Action::Share, need, false, hint)
            .await?;
        let first = loaded.row;
        if first.deleted_at.is_some() {
            return Err(BoardsError::NotFound.into());
        }
        tx.rollback().await?;
        // The document is read through the collaboration leader, which uses a connection of its
        // own: no transaction of this request is open while it is read. The caller's right is
        // judged again in the transaction that writes the template.
        let mut items = self.deps.docs.load_items(first.id).await?;
        let mut frame_title: Option<String> = None;
        if let Some(frame_id) = frame_id {
            let frame = items
                .iter()
                .find(|i| i.id == frame_id)
                .ok_or(BoardsError::NotFound)?;
            if frame.t != "frame" {
                return Err(BoardsError::Invalid(vec![FieldError::new(
                    "/frame_id",
                    "not_a_frame",
                    "The item is not a frame.",
                )])
                .into());
            }
            frame_title = frame
                .d
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty() && t.chars().count() <= MAX_TITLE)
                .map(str::to_owned);
            let stamp = Stamp {
                by: actor_id(cx.actor()),
                ts: cx.now().as_jiff().as_millisecond(),
            };
            items = frame_subtree(&items, frame_id, &stamp).map_err(|e| {
                tracing::error!(error = %e, "a frame cannot be copied into a template");
                unavailable(e)
            })?;
        }
        let kind = if frame_id.is_some() {
            TemplateShape::Frame
        } else {
            TemplateShape::Board
        };
        let mut tx = self.begin_write(cx).await?;
        let source = self
            .authorize_known(&mut tx, cx, which, Action::Share, need, false, hint)
            .await?
            .row;
        if source.deleted_at.is_some() {
            return Err(BoardsError::NotFound.into());
        }
        let row = self
            .insert_new(
                &mut tx,
                cx,
                &Spec {
                    title: title.unwrap_or_else(|| frame_title.as_deref().unwrap_or(&source.title)),
                    description: input.description.as_deref().unwrap_or(&source.description),
                    visibility: BoardVisibility::Org,
                    org_role: BoardRole::Viewer,
                    agent_policy: wrapt_boards_api::AgentPolicy::Direct,
                    data_class: source.data_class.as_deref(),
                    source: Some(json!({"kind": "copy", "ref": source.key()})),
                    item_count: i32::try_from(items.len()).unwrap_or(i32::MAX),
                    members: Vec::new(),
                    template: Some(("company", category, kind.as_str())),
                    // A company template is a board of the project it was saved in.
                    project_id: crate::scope::effective(source.project_id),
                },
                client_key,
            )
            .await?;
        tx.commit().await?;
        if !items.is_empty() {
            let ops = items
                .into_iter()
                .map(|i| ItemOp::Add(Box::new(i)))
                .collect();
            if let Err(error) = self.deps.docs.apply_ops_as_caller(row.id, ops, cx).await {
                tracing::error!(%error, "copying a board into a template failed; removing it");
                if let Err(purge) = self.purge_ids(&[row.id], &[], true).await {
                    tracing::error!(error = ?purge, "removing the failed template failed");
                }
                return Err(error.into());
            }
        }
        self.project_after(row.id).await;
        let mut tx = self.begin_write(cx).await?;
        let saved = repo::find(&mut tx, Which::Id(row.id), true)
            .await?
            .ok_or_else(|| unavailable("a template vanished after it was saved"))?;
        let payload = BoardTemplateSavedV1 {
            source_ref: source.key(),
            category: category.to_owned(),
            scope: "company".to_owned(),
            item_count: saved.item_count,
        };
        self.emit(&mut tx, TEMPLATE_SAVED, &saved, &payload, client_key)
            .await?;
        tx.commit().await?;
        Ok(to_board(&saved, Some(BoardRole::Owner), me(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ten_templates_ship_and_parse() {
        let ids: Vec<&str> = builtin_templates().iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "blank",
                "retro",
                "kanban",
                "storymap",
                "flow",
                "brainstorm",
                "swot",
                "journey",
                "prioritisation",
                "sprint",
            ]
        );
    }

    #[test]
    fn the_planning_templates_name_their_frames_in_the_title_field() {
        for id in ["swot", "journey", "prioritisation", "sprint"] {
            let template = builtin_templates()
                .iter()
                .find(|t| t.id == id)
                .unwrap_or_else(|| panic!("{id}: missing"));
            let frames: Vec<_> = template
                .board
                .items
                .iter()
                .filter(|i| i.t == "frame")
                .collect();
            assert!(!frames.is_empty(), "{id}: has frames");
            for frame in frames {
                let title = frame.d.get("title").and_then(Value::as_str).unwrap_or("");
                assert!(
                    !title.trim().is_empty(),
                    "{id}: frame {} has no d.title",
                    frame.id
                );
            }
        }
    }
}
