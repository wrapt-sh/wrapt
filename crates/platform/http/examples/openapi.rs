//! Prints the OpenAPI document of the fixture `widgets` API (plan D13). `cargo xtask openapi`
//! runs this and writes the output to `crates/fixtures/widgets/openapi.json`; no database and no
//! state value are needed, because the document comes from the handlers' annotations alone.
// A command-line tool: printing the document is its interface.
#![allow(clippy::print_stdout)]

use wrapt_http::openapi;

fn main() -> Result<(), wrapt_http::RouterError> {
    let doc = openapi::document([wrapt_fixture_widgets::http::api()])?;
    // `to_json` ends with a newline already.
    print!("{}", openapi::to_json(&doc));
    Ok(())
}
