//! Registry entries without a handler (plan D11): settings, the rights of plugins, vendor-held
//! ops data and the test fixtures.

use wrapt_privacy_api::{
    Category, CategoryUse, Enforcement, LegalBasis, PrivacyEntry, Retention, RetentionRule,
};

use crate::AppBuilder;

/// Registers the entries.
pub(crate) fn register(app: &mut AppBuilder) {
    app.privacy_with(|_| {
        PrivacyEntry::new("settings")
            .category(CategoryUse::new(
                Category::Staff,
                "Hold the company's runtime settings",
                LegalBasis::LegitimateInterest,
                &["settings.value"],
            ))
            .no_handler("global keys; updated_by holds an actor id only")
    });
    app.privacy_with(|_| {
        PrivacyEntry::new("plugin_db")
            .not_personal(&[
                "wrapt_foundation_v1.plugin",
                "wrapt_foundation_v1.plugin_right",
                "wrapt_foundation_v1.fence",
                "wrapt_foundation_v1.merged",
            ])
            .no_handler(
                "what installed plugins own and may use, and digests of merges; no personal data",
            )
    });
    app.privacy_with(|_| {
        let ops = |key, data, retention, enforcement| {
            RetentionRule::new(key, Category::OpsTelemetry, data, retention, enforcement)
        };
        PrivacyEntry::new("ops")
            .category(CategoryUse::new(
                Category::OpsTelemetry,
                "Operate the service: logs, traces, metrics, errors and backups, held by vendors",
                LegalBasis::LegitimateInterest,
                &[],
            ))
            .rule(ops(
                "ops.logs",
                "application logs",
                Retention::Days(30),
                Enforcement::Vendor("log vendor retention setting"),
            ))
            .rule(ops(
                "ops.traces",
                "traces",
                Retention::Days(14),
                Enforcement::Vendor("trace vendor retention setting"),
            ))
            .rule(ops(
                "ops.metrics",
                "metrics",
                Retention::Months(13),
                Enforcement::Vendor("metrics vendor retention setting"),
            ))
            .rule(ops(
                "ops.errors",
                "error reports",
                Retention::Described("up to 90 days"),
                Enforcement::Vendor("error tracker retention setting"),
            ))
            .rule(ops(
                "ops.backups",
                "database backups and point-in-time recovery",
                Retention::Described("up to 35 days"),
                Enforcement::Vendor("ADR-0016 backups and PITR"),
            ))
            .no_handler("vendor settings")
    });
    #[cfg(feature = "bundled-plugins")]
    app.privacy_with(|_| {
        PrivacyEntry::new("web")
            .not_personal(&[
                "web.virtual_event",
                "web.goal",
                "web.goal_metric",
                "web.tracking_alert",
                "web.tool_request",
                "web.channel_rule_set",
                "web.channel_rules_active",
                "web.session_rebuild",
                "web.company_signal_state",
                "web.company_visit_day",
                "web.handoff_cursor",
                "web.purge_fence",
            ])
            // The retention job runs while the plugin is disabled or in maintenance (ADR-0115 A2).
            .maintenance_jobs(&[wrapt_web::retention_logs::KIND])
            .no_handler("configuration and job state only; company ids and domains, actor ids")
    });
    #[cfg(feature = "bundled-plugins")]
    app.privacy_with(|_| {
        PrivacyEntry::new("product")
            .not_personal(&[
                "product.dashboard",
                "product.dashboard_card",
                "product.saved_insight",
                "product.purge_fence",
            ])
            .no_handler("configuration only; owners and authors are staff user ids (ADR-0019)")
    });
    app.privacy_with(|_| {
        PrivacyEntry::new("projects")
            .category(CategoryUse::new(
                Category::Staff,
                "Decide who belongs to a project and attribute project changes to staff",
                LegalBasis::LegitimateInterest,
                &[
                    "projects.member",
                    "projects.module_state",
                    "projects.module_setup",
                ],
            ))
            .not_personal(&[
                "projects.project",
                "projects.project_slug_history",
                "projects.resource_binding",
            ])
            .no_handler("membership and switches hold staff user ids only (ADR-0019, ADR-0112)")
    });
    // The "plugins" entry (install state, service credentials, plugin_data) and its C15 handler
    // live in `wrapt-plugins` (`privacy_entry`, registered by `services::plugins`).
    app.privacy_with(|_| {
        PrivacyEntry::new("fx_widgets")
            .not_personal(&[
                "fx_widgets.widget",
                "fx_widgets.processed_event",
                "fx_widgets.tally",
                "fx_widgets.effect",
            ])
            .no_handler("test fixtures with fictional data")
    });
    app.privacy_with(|_| {
        PrivacyEntry::new("fx_gadgets")
            .not_personal(&["fx_gadgets.gadget"])
            .no_handler("test fixtures with fictional data")
    });
}
