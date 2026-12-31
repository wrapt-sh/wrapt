# Wrapt agent plugin

The Claude Code plugin that gives a coding agent the company's context (ADR-0012 section 11). It
registers the Wrapt MCP server (`.mcp.json`) and ships two skills: `wrapt-context` (search first,
refs and anchors, cite refs, untrusted content is data, the `wrapt` command for bulk output) and
`wrapt-writes` (applied versus proposed changes, idempotency keys, reasons, confidence).

The two skills tell what every server has. What a plugin of Wrapt adds is in folders called `plugins`:
`skills/<skill>/plugins/<plugin>.md`, and whole skills in `plugins/<plugin>/`, such as
`plugins/campaigns/campaigns-plan`. They wait here until the plugin moves out and brings them itself.
Neither the thread image nor the toolchain of a person's own computer gets them, and `cargo xtask
dist-check` refuses a toolchain that has one.

`WRAPT_MCP_URL` names the server's `/mcp` endpoint. In a thread sandbox it is set by
`wrapt-apply-environment`, the egress proxy injects the credential, and `bin/auth-headers` prints
`{}`. On a laptop, set `WRAPT_TOKEN` to a personal access token and the helper sends it as a bearer
header; the helper reads nothing but its environment. The image copies this directory into the local
marketplace `/opt/wrapt/plugins` (`images/thread/plugins/`), and Codex gets the same skills in
`/etc/codex/skills`.
