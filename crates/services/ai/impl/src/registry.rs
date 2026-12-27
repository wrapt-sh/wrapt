//! Startup validation of route declarations and their owning prompt sets (plan D3/D4).

use std::{collections::BTreeMap, sync::Arc};

use wrapt_ai_api::{AiError, Fallback, Output, PromptSet, Residency, RouteSpec};

use crate::{
    prompts::CompiledPrompt,
    provider::Capabilities,
    schema::{Validator, api_schema},
};

/// One module's route and its embedded prompt set, supplied at composition.
#[derive(Debug)]
pub struct Registration {
    /// The registering module id, equal to the first segment of the route id.
    pub origin: String,
    /// The code-reviewed declaration.
    pub spec: &'static RouteSpec,
    /// Prompts embedded by the same registration, including their exact-byte lock.
    pub prompts: PromptSet,
}

/// A route that passed startup validation, with its compiled prompt and full validator.
#[derive(Debug)]
pub struct RegisteredRoute {
    /// The registered code declaration, authoritative even when lookup uses another const.
    pub spec: &'static RouteSpec,
    /// The matching immutable prompt from this registration's set.
    pub prompt: Arc<CompiledPrompt>,
    /// Full client validator for structured output, absent for text.
    pub validator: Option<Validator>,
}

/// An immutable startup registry. Unknown ids cannot initiate a provider request.
#[derive(Debug)]
pub struct Registry {
    routes: BTreeMap<&'static str, RegisteredRoute>,
}

impl Registry {
    /// Verifies locks, compiles every prompt and collects all route and provider errors.
    ///
    /// # Errors
    /// All registration failures, each prefixed with its registering route's id.
    pub fn build(
        registrations: impl IntoIterator<Item = Registration>,
        capabilities: &Capabilities,
    ) -> Result<Self, Vec<String>> {
        let mut routes = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut errors = Vec::new();
        for registration in registrations {
            let spec = registration.spec;
            let mut problems = Vec::new();
            if !seen.insert(spec.id) {
                problems.push("duplicate route id".into());
            }
            if spec.id.split('.').next() != Some(registration.origin.as_str()) {
                problems.push("route id first segment must equal registration origin".into());
            }
            if let Err(invalid) = spec.validate() {
                problems.extend(invalid);
            }
            problems.extend(capability_errors(spec, capabilities));
            if let Err(invalid) = registration.prompts.verify() {
                problems.extend(invalid);
            }
            let mut prompts = BTreeMap::new();
            for source in registration.prompts.sources {
                match CompiledPrompt::compile(*source) {
                    Ok(prompt) => {
                        let key = (prompt.id().to_owned(), prompt.version());
                        if prompts.insert(key, Arc::new(prompt)).is_some() {
                            problems.push("duplicate prompt (id, version) in set".into());
                        }
                    }
                    Err(error) => problems.push(error.to_string()),
                }
            }
            let prompt = prompts.remove(&(spec.prompt.id.to_owned(), spec.prompt.version));
            if prompt.is_none() {
                problems.push(
                    "route prompt id and version must be embedded in its registration".into(),
                );
            }
            let mut validator = None;
            if let Output::Json(schema) = spec.output {
                let schema = schema();
                match api_schema(&schema).and_then(|_| Validator::compile(&schema)) {
                    Ok(compiled) => validator = Some(compiled),
                    Err(error) => problems.push(error.to_string()),
                }
            }
            if problems.is_empty() {
                if let Some(prompt) = prompt {
                    routes.insert(
                        spec.id,
                        RegisteredRoute {
                            spec,
                            prompt,
                            validator,
                        },
                    );
                }
            } else {
                errors.extend(
                    problems
                        .into_iter()
                        .map(|problem| format!("{}: {problem}", spec.id)),
                );
            }
        }
        if errors.is_empty() {
            Ok(Self { routes })
        } else {
            Err(errors)
        }
    }

    /// Whether a route with this id was registered.
    #[must_use]
    pub fn contains(&self, route_id: &str) -> bool {
        self.routes.contains_key(route_id)
    }

    /// Looks up the registered declaration by id, rather than by pointer identity.
    ///
    /// # Errors
    /// [`AiError::UnknownRoute`] when no route with this id was registered.
    pub fn lookup(&self, route: &'static RouteSpec) -> Result<&RegisteredRoute, AiError> {
        self.routes.get(route.id).ok_or(AiError::UnknownRoute)
    }
}

pub(crate) fn capability_errors(spec: &RouteSpec, capabilities: &Capabilities) -> Vec<String> {
    let mut errors = Vec::new();
    if spec.fallback == Fallback::ServerDefault && !capabilities.server_fallback {
        errors.push("provider lacks server fallback support".into());
    }
    if spec.batchable && !capabilities.batches {
        errors.push("provider lacks batches support".into());
    }
    if spec.residency == Residency::EuOnly && !capabilities.eu_residency {
        errors.push("provider lacks EU residency support".into());
    }
    errors
}

pub(crate) fn valid_route_id(id: &str) -> bool {
    id.len() <= 100
        && id.contains('.')
        && id.split('.').all(|part| {
            let mut bytes = part.bytes();
            bytes.next().is_some_and(|b| b.is_ascii_lowercase())
                && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}
