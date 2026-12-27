//! Fixture adapters (read by the adapter check, never compiled).

mod notes;
mod tasks;

pub(crate) fn register_all(app: &mut AppBuilder) {
    crate::plugins_gen::register_plugins(app);
}
