//! Prints the realtime protocol schema (KR8 plan D4). `cargo xtask ws-schema` runs this and
//! writes the output to `crates/platform/realtime/ws-schema.json`.
// A command-line tool: printing the document is its interface.
#![allow(clippy::print_stdout)]

fn main() {
    // `render` ends with a newline already.
    print!("{}", wrapt_realtime::schema::render());
}
