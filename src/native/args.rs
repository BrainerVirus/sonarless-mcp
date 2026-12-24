//! Tool arguments, read with the leniency and messages of upstream's Tool.Arguments.
use super::api::{Result, ToolError, failure};
use serde_json::{Map, Value};

pub struct Args(pub Map<String, Value>);

fn failed<T>(text: String) -> Result<T> {
    Err(ToolError::Failed(text))
}

fn missing<T>(name: &str) -> Result<T> {
    failed(format!("Missing required argument: {name}"))
}

/// Java's String.valueOf for a JSON value.
fn value_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => v.to_string(),
    }
}

fn blank(s: &str) -> bool {
    s.trim().is_empty()
}

/// `branch` and `pullRequest`, which exclude each other.
pub struct Scope<'a> {
    pub branch: Option<&'a str>,
    pub pr: Option<&'a str>,
}

impl Args {
    /// An argument that is there and not null.
    fn present(&self, name: &str) -> Option<&Value> {
        self.0.get(name).filter(|v| !v.is_null())
    }

    /// A non-blank string, else none.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.present(name)?.as_str().filter(|s| !blank(s))
    }

    pub fn required(&self, name: &str) -> Result<String> {
        match self.present(name) {
            None => missing(name),
            Some(Value::String(s)) if blank(s) => missing(name),
            Some(v) => Ok(value_of(v)),
        }
    }

    pub fn integer(&self, name: &str) -> Result<Option<i64>> {
        match self.present(name) {
            Some(Value::String(s)) if !blank(s) => match s.parse::<i32>() {
                Ok(n) => Ok(Some(n.into())),
                Err(_) => failed(format!("For input string: \"{s}\"")),
            },
            Some(Value::Number(n)) => match n.as_f64() {
                Some(f) if f == f.trunc() && f <= i32::MAX.into() && f >= i32::MIN.into() => Ok(Some(f as i64)),
                _ => failed(format!("{name} must be a 32-bit integer")),
            },
            _ => Ok(None),
        }
    }

    pub fn double(&self, name: &str) -> Result<Option<f64>> {
        let f = match self.present(name) {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::INFINITY),
            Some(Value::String(s)) if !blank(s) => match s.trim().parse() {
                Ok(f) => f,
                Err(_) => return failed(format!("For input string: \"{s}\"")),
            },
            _ => return Ok(None),
        };
        if f.is_finite() {
            Ok(Some(f))
        } else {
            failed(format!("{name} must be a finite number"))
        }
    }

    pub fn flag(&self, name: &str) -> Option<bool> {
        match self.present(name)? {
            Value::Bool(b) => Some(*b),
            Value::String(s) if !blank(s) => Some(s.eq_ignore_ascii_case("true")),
            _ => None,
        }
    }

    /// The non-blank entries of a list.
    pub fn list(&self, name: &str) -> Vec<String> {
        let items = self
            .present(name)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        items
            .iter()
            .filter(|v| !v.is_null())
            .map(value_of)
            .filter(|s| !blank(s))
            .collect()
    }

    pub fn one_of(&self, name: &str, valid: &[&str]) -> Result<Option<String>> {
        let v = match self.present(name) {
            Some(Value::Array(xs)) => xs.first().map(value_of),
            v => v.map(value_of),
        };
        match v {
            Some(v) if !blank(&v) => known(name, v, valid).map(Some),
            _ => Ok(None),
        }
    }

    pub fn required_one_of(&self, name: &str, valid: &[&str]) -> Result<String> {
        self.one_of(name, valid)?.map_or_else(|| missing(name), Ok)
    }

    pub fn each_of(&self, name: &str, valid: &[&str]) -> Result<Vec<String>> {
        self.list(name).into_iter().map(|v| known(name, v, valid)).collect()
    }

    pub fn scope(&self) -> Result<Scope<'_>> {
        let s = Scope {
            branch: self.text("branch"),
            pr: self.text("pullRequest"),
        };
        if s.branch.is_some() && s.pr.is_some() {
            return failure(
                "Cannot use 'branch' and 'pullRequest' together. Use 'branch' for branch-based analysis (see list_branches) \
                 or 'pullRequest' for pull request analysis (see list_pull_requests).",
            );
        }
        Ok(s)
    }
}

fn known(name: &str, v: String, valid: &[&str]) -> Result<String> {
    if valid.contains(&v.as_str()) {
        Ok(v)
    } else {
        failed(format!("Invalid {name}: {v}. Possible values: {}", valid.join(", ")))
    }
}
