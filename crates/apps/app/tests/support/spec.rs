//! Validates JSON responses against the generated OpenAPI document (a copy of `wrapt-http`'s
//! test helper; ADR-0010's "API" row): the response schema is found from the operation's method, public path template, status
//! and content type, and the instance is checked with `jsonschema` with the document's
//! `components` available for `$ref`s.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;

/// The document, as JSON.
pub struct Spec {
    doc: Value,
}

impl Spec {
    /// Wraps the document produced by `openapi::document` and friends.
    pub fn new(doc: &utoipa::openapi::OpenApi) -> Self {
        Self {
            doc: serde_json::to_value(doc).unwrap(),
        }
    }

    /// The components that `schema` reaches through its `$ref`s. The document has thousands, and
    /// building a validator reads all it is given, so a check takes only what it needs.
    fn components_for(&self, schema: &Value) -> Value {
        fn refs(node: &Value, out: &mut Vec<String>) {
            match node {
                Value::Object(map) => {
                    if let Some(name) = map
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|target| target.strip_prefix("#/components/schemas/"))
                    {
                        out.push(name.to_owned());
                    }
                    map.values().for_each(|v| refs(v, out));
                }
                Value::Array(items) => items.iter().for_each(|v| refs(v, out)),
                _ => {}
            }
        }
        let all = &self.doc["components"]["schemas"];
        let mut reached = serde_json::Map::new();
        let mut open = Vec::new();
        refs(schema, &mut open);
        while let Some(name) = open.pop() {
            // A name the document lacks stays out, and the validator reports the dangling `$ref`.
            if let Some(found) = all.get(&name)
                && !reached.contains_key(&name)
            {
                refs(found, &mut open);
                reached.insert(name, found.clone());
            }
        }
        serde_json::json!({ "schemas": reached })
    }

    /// Follows a `$ref` into the document.
    fn deref<'a>(&'a self, node: &'a Value) -> &'a Value {
        match node.get("$ref").and_then(Value::as_str) {
            Some(target) => {
                let pointer = target.strip_prefix('#').expect("a local $ref");
                self.doc
                    .pointer(pointer)
                    .unwrap_or_else(|| panic!("the ref {target} does not resolve"))
            }
            None => node,
        }
    }

    /// The schema the document declares for `method` `template` answering `status` with
    /// `content_type`: the exact status, else `default`.
    pub fn response_schema(
        &self,
        method: &str,
        template: &str,
        status: u16,
        content_type: &str,
    ) -> Value {
        let operation = &self.doc["paths"][template][method.to_ascii_lowercase()];
        assert!(
            operation.is_object(),
            "the document has no operation {method} {template}"
        );
        let responses = &operation["responses"];
        let response = responses
            .get(status.to_string())
            .or_else(|| responses.get("default"))
            .unwrap_or_else(|| panic!("{method} {template} declares no response for {status}"));
        let response = self.deref(response);
        let media = response["content"].get(content_type).unwrap_or_else(|| {
            panic!(
                "{method} {template} {status}: no `{content_type}` content in {}",
                response["content"]
            )
        });
        media["schema"].clone()
    }

    /// Fails the test with the validation errors when `instance` does not satisfy the schema of
    /// the operation's response.
    pub fn check(
        &self,
        method: &str,
        template: &str,
        status: u16,
        content_type: &str,
        instance: &Value,
    ) {
        let mut schema = self.response_schema(method, template, status, content_type);
        // the schema may itself be a `$ref` to a component: keep it as the root and make the
        // document's components available beside it.
        let components = self.components_for(&schema);
        let root = schema.as_object_mut().expect("a schema object");
        root.insert("components".to_owned(), components);
        let validator =
            jsonschema::validator_for(&Value::Object(root.clone())).unwrap_or_else(|e| {
                panic!("the schema of {method} {template} {status} is invalid: {e}")
            });
        let errors: Vec<String> = validator
            .iter_errors(instance)
            .map(|e| format!("{} (at {})", e, e.instance_path()))
            .collect();
        assert!(
            errors.is_empty(),
            "{method} {template} {status} ({content_type}) does not match the document:\n  {}\nbody: {}",
            errors.join("\n  "),
            serde_json::to_string_pretty(instance).unwrap()
        );
    }

    /// The schema of the JSON request body of `method` `template`.
    pub fn request_schema(&self, method: &str, template: &str) -> Value {
        let operation = &self.doc["paths"][template][method.to_ascii_lowercase()];
        assert!(
            operation.is_object(),
            "the document has no operation {method} {template}"
        );
        let body = self.deref(&operation["requestBody"]);
        body["content"]["application/json"]["schema"].clone()
    }

    /// The validation errors of `instance` against the request schema of `method` `template`;
    /// empty when the body is accepted.
    pub fn request_errors(&self, method: &str, template: &str, instance: &Value) -> Vec<String> {
        let mut schema = self.request_schema(method, template);
        let components = self.components_for(&schema);
        let root = schema.as_object_mut().expect("a schema object");
        root.insert("components".to_owned(), components);
        let validator =
            jsonschema::validator_for(&Value::Object(root.clone())).unwrap_or_else(|e| {
                panic!("the request schema of {method} {template} is invalid: {e}")
            });
        validator
            .iter_errors(instance)
            .map(|e| format!("{} (at {})", e, e.instance_path()))
            .collect()
    }

    /// The `operationId`s of the document, sorted.
    pub fn operation_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for item in self.doc["paths"].as_object().unwrap().values() {
            for op in item.as_object().unwrap().values() {
                if let Some(id) = op.get("operationId").and_then(Value::as_str) {
                    ids.push(id.to_owned());
                }
            }
        }
        ids.sort();
        ids
    }

    /// The raw document.
    pub fn document(&self) -> &Value {
        &self.doc
    }
}
