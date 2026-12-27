//! Adapter of the notes module.

pub(crate) fn register(app: &mut AppBuilder, late: &Lates) {
    app.module("notes", wrapt_notes::SCHEMA).migrations(wrapt_notes::migrator_spec());
}
