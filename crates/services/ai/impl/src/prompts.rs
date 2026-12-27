//! Strict, block-based rendering of immutable prompts (plan D4).

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use minijinja::{AutoEscape, Environment, UndefinedBehavior, Value as TemplateValue};
use serde::Deserialize;
use serde_json::{Map, Value};
use wrapt_ai_api::PromptSource;

/// Rendered instructions and call-specific input; neither is included in errors.
#[derive(Clone, PartialEq, Eq)]
pub struct RenderedPrompt {
    /// Static instructions, evaluated without call variables at registration.
    pub system: String,
    /// Call-specific input, rendered with exactly the declared variables.
    pub user: String,
}

impl fmt::Debug for RenderedPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RenderedPrompt").finish_non_exhaustive()
    }
}

/// A safe prompt diagnostic containing identity and variable names, never values or source.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct PromptError {
    message: String,
}

impl PromptError {
    fn new(
        id: &str,
        version: u32,
        problem: &str,
        variables: impl IntoIterator<Item = String>,
    ) -> Self {
        let names: BTreeSet<_> = variables.into_iter().collect();
        let suffix = if names.is_empty() {
            String::new()
        } else {
            format!(
                " (variables: {})",
                names.into_iter().collect::<Vec<_>>().join(", ")
            )
        };
        Self {
            message: format!("prompt {id} v{version}: {problem}{suffix}"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frontmatter {
    id: String,
    version: u32,
    description: String,
    variables: Vec<String>,
    #[serde(default)]
    follow_up_variables: Vec<String>,
}

/// A compiled prompt with a pre-rendered static prefix and strict user block.
/// It may also have a `follow_up` block, rendered into a later user message.
pub struct CompiledPrompt {
    id: String,
    version: u32,
    variables: BTreeSet<String>,
    follow_up_variables: BTreeSet<String>,
    has_follow_up: bool,
    environment: Environment<'static>,
    system: String,
}

impl fmt::Debug for CompiledPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledPrompt")
            .field("id", &self.id)
            .field("version", &self.version)
            .field("variables", &self.variables)
            .finish_non_exhaustive()
    }
}

impl CompiledPrompt {
    /// Parses frontmatter, checks block variables and compiles a prompt source.
    ///
    /// # Errors
    /// Invalid metadata, identity, syntax, missing blocks or invalid block variables.
    pub fn compile(source: PromptSource) -> Result<Self, PromptError> {
        let path_version = source
            .path
            .rsplit('/')
            .next()
            .and_then(|name| name.strip_prefix('v'))
            .and_then(|name| name.strip_suffix(".md.j2"))
            .and_then(|v| v.parse::<u32>().ok());
        let unknown =
            |problem| PromptError::new("<unknown>", path_version.unwrap_or(0), problem, []);
        let (header, body) =
            frontmatter(source.source).ok_or_else(|| unknown("invalid frontmatter"))?;
        let parsed: toml::Value =
            toml::from_str(header).map_err(|_| unknown("invalid frontmatter fields"))?;
        let known_id = parsed
            .get("id")
            .and_then(toml::Value::as_str)
            .filter(|id| crate::registry::valid_route_id(id))
            .unwrap_or("<unknown>")
            .to_owned();
        let known_version = parsed
            .get("version")
            .and_then(toml::Value::as_integer)
            .and_then(|version| u32::try_from(version).ok())
            .unwrap_or(path_version.unwrap_or(0));
        let metadata: Frontmatter = parsed.try_into().map_err(|_| {
            PromptError::new(&known_id, known_version, "invalid frontmatter fields", [])
        })?;
        let error = |problem, variables| {
            PromptError::new(&metadata.id, metadata.version, problem, variables)
        };
        if !crate::registry::valid_route_id(&metadata.id) {
            // An invalid id is untrusted text, so do not reproduce it in diagnostics.
            return Err(unknown("invalid prompt id"));
        }
        if path_version != Some(metadata.version) || metadata.version == 0 {
            return Err(error("version does not match path", Vec::new()));
        }
        let variables: BTreeSet<_> = metadata.variables.iter().cloned().collect();
        if variables.len() != metadata.variables.len() || variables.contains("") {
            return Err(error(
                "invalid or duplicate variable names",
                metadata.variables.clone(),
            ));
        }
        let follow_up_variables: BTreeSet<_> =
            metadata.follow_up_variables.iter().cloned().collect();
        if follow_up_variables.len() != metadata.follow_up_variables.len()
            || follow_up_variables.contains("")
        {
            return Err(error(
                "invalid or duplicate follow-up variable names",
                metadata.follow_up_variables.clone(),
            ));
        }
        // Deserializing this required field checks its type without logging its contents.
        let _description = metadata.description;
        let mut environment = Environment::new();
        environment.set_undefined_behavior(UndefinedBehavior::Strict);
        environment.set_auto_escape_callback(|_| AutoEscape::None);
        environment
            .add_template("full", body)
            .map_err(|_| error("template syntax error", Vec::new()))?;
        let blocks =
            blocks(body).ok_or_else(|| error("missing system or user block", Vec::new()))?;
        for block in ["system", "user"] {
            let source = blocks
                .get(block)
                .ok_or_else(|| error("missing system or user block", Vec::new()))?;
            // Evaluate the template to a state without executing the block until render_block.
            // Separate templates also let MiniJinja analyze each block's free variables.
            let source = format!("{{% if false %}}{source}{{% endif %}}");
            environment
                .add_template_owned(block, source)
                .map_err(|_| error("template syntax error", Vec::new()))?;
        }
        let system_template = environment
            .get_template("system")
            .map_err(|_| error("missing system block", Vec::new()))?;
        let used = system_template.undeclared_variables(false);
        if !used.is_empty() {
            return Err(error(
                "system block must be static",
                used.into_iter().collect(),
            ));
        }
        let user_template = environment
            .get_template("user")
            .map_err(|_| error("missing user block", Vec::new()))?;
        let undeclared: Vec<_> = user_template
            .undeclared_variables(false)
            .into_iter()
            .filter(|name| !variables.contains(name))
            .collect();
        if !undeclared.is_empty() {
            return Err(error(
                "user block references undeclared variables",
                undeclared,
            ));
        }
        let has_follow_up = if let Some(source) = blocks.get("follow_up") {
            let source = format!("{{% if false %}}{source}{{% endif %}}");
            environment
                .add_template_owned("follow_up", source)
                .map_err(|_| error("template syntax error", Vec::new()))?;
            let template = environment
                .get_template("follow_up")
                .map_err(|_| error("missing follow_up block", Vec::new()))?;
            let undeclared: Vec<_> = template
                .undeclared_variables(false)
                .into_iter()
                .filter(|name| !follow_up_variables.contains(name))
                .collect();
            if !undeclared.is_empty() {
                return Err(error(
                    "follow_up block references undeclared variables",
                    undeclared,
                ));
            }
            true
        } else {
            if !follow_up_variables.is_empty() {
                return Err(error(
                    "follow_up_variables declared without a follow_up block",
                    metadata.follow_up_variables.clone(),
                ));
            }
            false
        };
        let system = render_block(&environment, "system", TemplateValue::from(()))
            .map_err(|_| error("system block must render with an empty context", Vec::new()))?;
        Ok(Self {
            id: metadata.id,
            version: metadata.version,
            variables,
            follow_up_variables,
            has_follow_up,
            environment,
            system,
        })
    }

    /// The prompt's frontmatter id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The immutable frontmatter version, checked against the source path.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Whether the prompt has an optional `follow_up` block.
    #[must_use]
    pub const fn has_follow_up(&self) -> bool {
        self.has_follow_up
    }

    // A resumed conversation already contains its user input. Reuse the immutable
    // prefix without re-rendering or requiring the caller's original variables.
    pub(crate) fn for_resume(&self) -> RenderedPrompt {
        RenderedPrompt {
            system: self.system.clone(),
            user: String::new(),
        }
    }

    /// Renders with exactly the declared variables and strict undefined behavior.
    ///
    /// # Errors
    /// Extra or missing variable names, or a failed strict template evaluation.
    pub fn render(&self, variables: &Map<String, Value>) -> Result<RenderedPrompt, PromptError> {
        let (supplied, context) = self.context(&self.variables, variables)?;
        let user = render_block(&self.environment, "user", context).map_err(|_| {
            PromptError::new(
                &self.id,
                self.version,
                "strict user block rendering failed",
                supplied,
            )
        })?;
        Ok(RenderedPrompt {
            system: self.system.clone(),
            user,
        })
    }
}

impl CompiledPrompt {
    /// Renders the `follow_up` block with exactly the declared follow-up variables.
    ///
    /// # Errors
    /// No follow_up block, extra or missing variable names, or a failed strict evaluation.
    pub fn render_follow_up(&self, variables: &Map<String, Value>) -> Result<String, PromptError> {
        if !self.has_follow_up {
            return Err(PromptError::new(
                &self.id,
                self.version,
                "prompt has no follow_up block",
                [],
            ));
        }
        let (supplied, context) = self.context(&self.follow_up_variables, variables)?;
        render_block(&self.environment, "follow_up", context).map_err(|_| {
            PromptError::new(
                &self.id,
                self.version,
                "strict follow_up block rendering failed",
                supplied,
            )
        })
    }

    fn context(
        &self,
        declared: &BTreeSet<String>,
        variables: &Map<String, Value>,
    ) -> Result<(BTreeSet<String>, TemplateValue), PromptError> {
        let supplied: BTreeSet<_> = variables.keys().cloned().collect();
        let extra: Vec<_> = supplied.difference(declared).cloned().collect();
        if !extra.is_empty() {
            return Err(PromptError::new(
                &self.id,
                self.version,
                "undeclared variables supplied",
                extra,
            ));
        }
        let missing: Vec<_> = declared.difference(&supplied).cloned().collect();
        if !missing.is_empty() {
            return Err(PromptError::new(
                &self.id,
                self.version,
                "missing variables",
                missing,
            ));
        }
        let context = TemplateValue::from_pairs(
            variables
                .iter()
                .map(|(name, value)| (name.clone(), template_value(value))),
        );
        Ok((supplied, context))
    }
}

fn render_block(
    environment: &Environment<'_>,
    name: &str,
    context: TemplateValue,
) -> Result<String, minijinja::Error> {
    let mut captured = environment
        .get_template(name)?
        .render_captured_to(context, std::io::sink())?;
    captured.with_state_mut(|state| state.render_block(name))
}

// MiniJinja 3's serde integration is optional. Native conversions preserve JSON types
// without requiring any additional dependency features.
fn template_value(value: &Value) -> TemplateValue {
    match value {
        Value::Null => TemplateValue::from(()),
        Value::Bool(value) => TemplateValue::from(*value),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                TemplateValue::from(value)
            } else if let Some(value) = value.as_u64() {
                TemplateValue::from(value)
            } else {
                TemplateValue::from(value.as_f64().unwrap_or_default())
            }
        }
        Value::String(value) => TemplateValue::from(value.as_str()),
        Value::Array(values) => values.iter().map(template_value).collect(),
        Value::Object(values) => TemplateValue::from_pairs(
            values
                .iter()
                .map(|(name, value)| (name.clone(), template_value(value))),
        ),
    }
}

fn frontmatter(source: &'static str) -> Option<(&'static str, &'static str)> {
    let mut lines = source.split_inclusive('\n');
    let opening = lines.next()?;
    if opening.trim_end_matches(['\r', '\n']) != "+++" {
        return None;
    }
    let start = opening.len();
    let mut offset = start;
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == "+++" {
            return Some((&source[start..offset], &source[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

// Locate block boundaries only; MiniJinja remains the syntax parser. The scanner skips
// comments, raw sections and quoted delimiters so literal template examples are harmless.
fn blocks(source: &str) -> Option<BTreeMap<&str, &str>> {
    let mut found = BTreeMap::new();
    let mut stack = Vec::new();
    let mut offset = 0;
    while let Some(relative) = source[offset..].find('{') {
        let start = offset + relative;
        let rest = &source[start..];
        if let Some(comment) = rest.strip_prefix("{#") {
            offset = start + 2 + comment.find("#}")? + 2;
            continue;
        }
        if rest.starts_with("{{") {
            offset = tag_end(source, start, b"}}")?;
            continue;
        }
        if !rest.starts_with("{%") {
            offset = start + 1;
            continue;
        }
        let end = tag_end(source, start, b"%}")?;
        let mut words = source[start + 2..end - 2]
            .trim_matches(|c: char| c.is_whitespace() || c == '-' || c == '+')
            .split_whitespace();
        match words.next()? {
            "raw" => {
                offset = end;
                loop {
                    let next = offset + source[offset..].find("{%")?;
                    let end = tag_end(source, next, b"%}")?;
                    let tag = source[next + 2..end - 2]
                        .trim_matches(|c: char| c.is_whitespace() || c == '-' || c == '+');
                    offset = end;
                    if tag == "endraw" {
                        break;
                    }
                }
                continue;
            }
            "block" => stack.push((words.next()?, start)),
            "endblock" => {
                let (name, opening) = stack.pop()?;
                if stack.is_empty() {
                    found.insert(name, &source[opening..end]);
                }
            }
            _ => {}
        }
        offset = end;
    }
    Some(found)
}

fn tag_end(source: &str, start: usize, closing: &[u8; 2]) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut offset = start + 2;
    let mut quote = None;
    while offset + 1 < bytes.len() {
        let byte = bytes[offset];
        if let Some(current) = quote {
            if byte == b'\\' {
                offset += 2;
                continue;
            }
            if byte == current {
                quote = None;
            }
        } else if byte == b'\'' || byte == b'"' {
            quote = Some(byte);
        } else if &bytes[offset..offset + 2] == closing {
            return Some(offset + 2);
        }
        offset += 1;
    }
    None
}
