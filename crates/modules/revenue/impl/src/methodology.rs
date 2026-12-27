//! The methodology view (plan DT7c D17, REV-FR-09): the variables of the dbt project, read from
//! `dbt_project.yml`, and their hash. The project file is a constant of the build, so the parser
//! knows only the shapes the `vars:` block uses: `name: scalar`, an optional trailing comment and
//! a list of scalars under `name:`.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wrapt_revenue_api::MethodologyVar;

/// A YAML scalar as JSON: quoted text, a boolean, an integer, else plain text.
fn scalar(text: &str) -> Value {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix('"') {
        return Value::String(rest.split('"').next().unwrap_or_default().to_owned());
    }
    if let Some(rest) = text.strip_prefix('\'') {
        return Value::String(rest.split('\'').next().unwrap_or_default().to_owned());
    }
    let plain = text.split(" #").next().unwrap_or_default().trim();
    match plain {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => plain
            .parse::<i64>()
            .map_or_else(|_| json!(plain), |n| json!(n)),
    }
}

/// The variables of the `vars:` block, in file order.
pub(crate) fn vars(project_yml: &str) -> Vec<MethodologyVar> {
    let mut out: Vec<MethodologyVar> = Vec::new();
    let mut inside = false;
    for line in project_yml.lines() {
        let trimmed = line.trim();
        if !inside {
            inside = line.trim_end() == "vars:";
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            break;
        }
        if let Some(item) = trimmed.strip_prefix("- ") {
            if let Some(MethodologyVar {
                value: Value::Array(items),
                ..
            }) = out.last_mut()
            {
                items.push(scalar(item));
            }
            continue;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let value = value.trim();
            out.push(MethodologyVar {
                name: name.trim().to_owned(),
                value: if value.is_empty() || value.starts_with('#') {
                    Value::Array(Vec::new())
                } else {
                    scalar(value)
                },
            });
        }
    }
    out
}

/// The hash of the variables (SHA-256 over their canonical JSON, hex).
pub(crate) fn vars_hash(vars: &[MethodologyVar]) -> String {
    let canonical =
        serde_json::to_vec(&vars.iter().map(|v| (&v.name, &v.value)).collect::<Vec<_>>())
            .unwrap_or_default();
    Sha256::digest(canonical)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
