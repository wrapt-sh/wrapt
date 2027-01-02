//! The program of the plugin Boards.

fn main() -> std::process::ExitCode {
    wrapt_plugin_runtime::run(wrapt_plugin_boards::register)
}
