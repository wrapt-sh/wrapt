//! Adapter of the tasks module.

pub(crate) fn register(app: &mut AppBuilder, late: &Lates) {
    app.module("tasks", wrapt_tasks::SCHEMA).migrations(wrapt_tasks::migrator_spec());
}
