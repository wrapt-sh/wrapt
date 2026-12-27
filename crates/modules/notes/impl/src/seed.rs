//! The development seed (plan D23): fictional spaces and pages created through the same service
//! as real callers. It is safe to run repeatedly: spaces are found by name and pages by title
//! within their space.

use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_notes_api::{CreateNote, CreateSpace, NotesError, Space, SpaceKind};

use crate::NotesDeps;

/// One page of the seed: its title, its parent's title and its Markdown body.
struct Page {
    space: &'static str,
    title: &'static str,
    parent: Option<&'static str>,
    icon: Option<&'static str>,
    markdown: &'static str,
    attach_to: &'static [&'static str],
}

const WORKSPACES: [&str; 4] = ["Product", "Engineering", "Growth", "Customers"];
const RESTRICTED: &str = "Leadership";

const PAGES: &[Page] = &[
    Page {
        space: "Product",
        title: "Fictional product roadmap",
        parent: None,
        icon: Some("🧭"),
        markdown: "# Roadmap\n\nThe plan for the fictional Harbor launch, tracked in [[T-1]].\n\n\
## Goals\n\n- Ship the preview\n- Collect early feedback\n- Review the plan with @maya\n\n\
> [!NOTE]\n> Dates are placeholders.\n",
        attach_to: &["T-1"],
    },
    Page {
        space: "Product",
        title: "Fictional launch checklist",
        parent: Some("Fictional product roadmap"),
        icon: None,
        markdown: "## Before launch\n\n- [ ] Write the announcement\n- [x] Prepare the demo\n- [ ] Brief support\n",
        attach_to: &[],
    },
    Page {
        space: "Engineering",
        title: "Fictional engineering handbook",
        parent: None,
        icon: Some("📘"),
        markdown: "# Handbook\n\n1. Work in small steps\n2. Review every change\n3. Keep the build green\n",
        attach_to: &[],
    },
    Page {
        space: "Engineering",
        title: "Fictional architecture overview",
        parent: Some("Fictional engineering handbook"),
        icon: None,
        markdown: "## Components\n\n| Part | Owner |\n| --- | --- |\n| Web | Team Cedar |\n| API | Team Harbor |\n",
        attach_to: &[],
    },
    Page {
        space: "Engineering",
        title: "Fictional on-call guide",
        parent: Some("Fictional engineering handbook"),
        icon: None,
        markdown: "## When the pager rings\n\n- Acknowledge the alert\n- Check the dashboard\n- Write down what you did\n",
        attach_to: &[],
    },
    Page {
        space: "Growth",
        title: "Fictional growth experiments",
        parent: None,
        icon: Some("🧪"),
        markdown: "# Experiments\n\nIdeas to test, owned by @maya.\n\n- A shorter welcome\n- A clearer pricing page\n",
        attach_to: &[],
    },
    Page {
        space: "Growth",
        title: "Fictional welcome email test",
        parent: Some("Fictional growth experiments"),
        icon: None,
        markdown: "## Hypothesis\n\nA shorter welcome email helps people start.\n\n- [ ] Draft both variants\n",
        attach_to: &[],
    },
    Page {
        space: "Customers",
        title: "Fictional customer notes",
        parent: None,
        icon: Some("🤝"),
        markdown: "# Customers\n\nNotes from fictional calls with customer@customers.example.\n\n## Themes\n\n- Faster onboarding\n- Clearer reports\n",
        attach_to: &[],
    },
    Page {
        space: RESTRICTED,
        title: "Fictional leadership agenda",
        parent: None,
        icon: Some("🔒"),
        markdown: "# Agenda\n\n- Review the quarter\n- Plan hiring\n\n> [!WARNING]\n> Restricted to the leadership space.\n",
        attach_to: &[],
    },
];

async fn find_or_create_space(
    service: &dyn wrapt_notes_api::NotesService,
    cx: &Ctx,
    spaces: &[Space],
    name: &str,
    kind: SpaceKind,
) -> Result<Space, NotesError> {
    if let Some(found) = spaces.iter().find(|s| s.name == name && s.kind == kind) {
        return Ok(found.clone());
    }
    service
        .create_space(
            cx,
            CreateSpace {
                name: name.to_owned(),
                icon: None,
                kind,
                default_role: None,
                default_agent_policy: None,
                project: None,
            },
        )
        .await
}

/// The same person and actor with the principal identity builds now.
async fn fresh(deps: &NotesDeps, cx: &Ctx) -> Result<Ctx, NotesError> {
    let user = cx.principal().user_id;
    let principal = deps
        .identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .map_err(crate::service::unavailable)?
        .ok_or(NotesError::NotFound)?;
    Ctx::builder(cx.actor().clone(), principal, deps.clock.clone())
        .correlation_id(cx.correlation_id())
        .build()
        .map_err(crate::service::unavailable)
}

/// Seeds the spaces Product, Engineering, Growth and Customers, a restricted space and nine pages
/// with nesting and Markdown bodies, one of them attached to `T-1`, as the seeded administrator.
///
/// # Errors
/// A service validation, authorization or store failure; a partial seed can be rerun safely.
pub async fn seed(deps: &NotesDeps, cx: &Ctx) -> Result<(), NotesError> {
    let service = crate::service(deps.clone());
    let spaces = service.list_spaces(cx).await?;
    let mut created: Vec<Space> = Vec::new();
    for name in WORKSPACES {
        created
            .push(find_or_create_space(&*service, cx, &spaces, name, SpaceKind::Workspace).await?);
    }
    created.push(
        find_or_create_space(&*service, cx, &spaces, RESTRICTED, SpaceKind::Restricted).await?,
    );
    // The restricted space is a principal set the seeded person holds now: read it back.
    let cx = &fresh(deps, cx).await?;
    for page in PAGES {
        let space = created
            .iter()
            .find(|s| s.name == page.space)
            .ok_or(NotesError::NotFound)?;
        let tree = service.tree(cx, space.id).await?;
        if tree.iter().any(|n| n.title == page.title) {
            continue;
        }
        let parent = match page.parent {
            Some(title) => Some(
                tree.iter()
                    .find(|n| n.title == title)
                    .map(|n| n.key.clone())
                    .ok_or(NotesError::NotFound)?,
            ),
            None => None,
        };
        let input = CreateNote {
            space_id: space.id,
            parent,
            title: Some(page.title.to_owned()),
            icon: page.icon.map(str::to_owned),
            markdown: Some(page.markdown.to_owned()),
            attach_to: page.attach_to.iter().map(|r| (*r).to_owned()).collect(),
            after: None,
            before: None,
            project: None,
            idempotency_key: None,
        };
        match service.create(cx, input.clone()).await {
            // The attach target (a sample) may not exist in this database: the page is still
            // worth having.
            Err(NotesError::Invalid(_)) if !input.attach_to.is_empty() => {
                service
                    .create(
                        cx,
                        CreateNote {
                            attach_to: Vec::new(),
                            ..input
                        },
                    )
                    .await?;
            }
            other => {
                other?;
            }
        }
    }
    Ok(())
}
