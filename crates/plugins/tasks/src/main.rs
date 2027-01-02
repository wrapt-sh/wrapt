//! The program of the plugin Tasks.

fn main() -> std::process::ExitCode {
    wrapt_plugin_runtime::run(wrapt_plugin_tasks::register)
}
