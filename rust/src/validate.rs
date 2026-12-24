//! Checks tool arguments against the tool's inputSchema, worded like the Java SDK's validator.
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Schema {
    r#type: String,
    r#enum: Vec<String>,
    items: Option<Box<Schema>>,
    properties: BTreeMap<String, Schema>,
    required: Vec<String>,
    additional_properties: Option<bool>,
}

pub fn validation_error(tool: &str, errs: &[String]) -> String {
    format!(
        "Tool ({tool}) input validation failed: Validation failed: JSON schema validation errors: [{}]",
        errs.join(", ")
    )
}

impl Schema {
    /// Properties in name order, then undeclared ones in argument order, then missing required ones.
    pub fn validate(&self, args: &Map<String, Value>) -> Vec<String> {
        let mut errs = vec![];
        for (name, schema) in &self.properties {
            if let Some(v) = args.get(name) {
                schema.check(&format!("/{name}"), v, &mut errs);
            }
        }
        if self.additional_properties == Some(false) {
            errs.extend(
                args.keys()
                    .filter(|k| !self.properties.contains_key(*k))
                    .map(|k| format!(": property '{k}' is not defined in the schema and the schema does not allow additional properties")),
            );
        }
        errs.extend(
            self.required
                .iter()
                .filter(|r| !args.contains_key(*r))
                .map(|r| format!(": required property '{r}' not found")),
        );
        errs
    }

    fn check(&self, at: &str, v: &Value, errs: &mut Vec<String>) {
        if !self.r#enum.is_empty() && !v.as_str().is_some_and(|s| self.r#enum.iter().any(|e| e == s)) {
            errs.push(format!(
                "{at}: does not have a value in the enumeration [\"{}\"]",
                self.r#enum.join("\", \"")
            ));
        }
        if let (Some(items), Some(xs)) = (&self.items, v.as_array()) {
            for (i, x) in xs.iter().enumerate() {
                items.check(&format!("{at}/{i}"), x, errs);
            }
        }
        let (found, want) = (json_type(v), self.r#type.as_str());
        if !want.is_empty() && found != want && !(want == "number" && found == "integer") {
            errs.push(format!("{at}: {found} found, {want} expected"));
        }
    }
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::Number(n) if n.to_string().contains(['.', 'e', 'E']) => "number",
        Value::Number(_) => "integer",
    }
}
