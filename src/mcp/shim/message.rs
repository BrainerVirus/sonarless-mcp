//! JSON-RPC messages. Ids, parameters and results are kept as the text they
//! arrived in: most of them only pass through.
use super::syntax;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use std::fmt;

pub type Raw = Box<RawValue>;

#[derive(Clone, Debug, Default)]
pub struct Message {
    pub id: Option<Raw>,
    /// Empty in a response.
    pub method: String,
    pub params: Option<Raw>,
    pub result: Option<Raw>,
    pub error: Option<RpcError>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

/// A JSON object's members in their order, the values unread.
pub struct Fields<'a>(pub Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> Visitor<'de> for Members {
            type Value = Fields<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = vec![];
                while let Some(member) = map.next_entry()? {
                    fields.push(member);
                }
                Ok(Fields(fields))
            }
        }
        d.deserialize_map(Members)
    }
}

impl<'a> Fields<'a> {
    /// The value of the last member `name`.
    pub fn get(&self, name: &str) -> Option<&'a RawValue> {
        self.0.iter().rfind(|(k, _)| k == name).map(|(_, v)| *v)
    }
}

/// `v` as JSON text.
pub fn raw(v: &impl Serialize) -> Raw {
    serde_json::value::to_raw_value(v).expect("the bridge's own values serialize to JSON")
}

impl Message {
    /// Reads a message, with the errors Go's encoding/json gives.
    pub fn parse(text: &[u8]) -> Result<Self, String> {
        syntax::check(text)?;
        let text = String::from_utf8_lossy(text);
        let text = text.trim_ascii();
        let mismatch = |v: &str, into: &str| Err(format!("json: cannot unmarshal {} into Go {into}", syntax::kind(v)));
        if text == "null" {
            return Ok(Self::default());
        }
        if !text.starts_with('{') {
            return mismatch(text, "value of type mcp.message");
        }
        let fields: Fields = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut m = Self::default();
        for (name, value) in fields.0 {
            let is = |field: &str| name.eq_ignore_ascii_case(field);
            let null = value.get() == "null";
            if is("id") {
                m.id = Some(value.to_owned());
            } else if is("params") {
                m.params = Some(value.to_owned());
            } else if is("result") {
                m.result = Some(value.to_owned());
            } else if (is("method") || is("jsonrpc")) && !null {
                let field = name.to_ascii_lowercase();
                let Ok(s) = serde_json::from_str::<String>(value.get()) else {
                    return mismatch(value.get(), &format!("struct field message.{field} of type string"));
                };
                if field == "method" {
                    m.method = s;
                }
            } else if is("error") && !null {
                m.error = Some(RpcError::parse(value)?);
            }
        }
        Ok(m)
    }

    pub fn is_request(&self) -> bool {
        !self.method.is_empty() && self.id.as_ref().is_some_and(|id| id.get() != "null")
    }

    /// Whether this is the answer to `request`.
    pub fn answers(&self, request: &Self) -> bool {
        self.id.as_ref().map(|id| id.get()) == request.id.as_ref().map(|id| id.get())
    }

    /// The answer to this request.
    pub fn reply(&self, result: Raw) -> Self {
        Self {
            id: self.id.clone(),
            result: Some(result),
            ..Self::default()
        }
    }

    /// The JSON-RPC error answer to this request.
    pub fn fail(&self, code: i64, message: String) -> Self {
        Self::error(self.id.clone(), code, message)
    }

    pub fn error(id: Option<Raw>, code: i64, message: String) -> Self {
        Self {
            id,
            error: Some(RpcError { code, message }),
            ..Self::default()
        }
    }

    pub fn list_changed() -> Self {
        Self {
            method: "notifications/tools/list_changed".into(),
            ..Self::default()
        }
    }

    /// The message on one line, as stdio and event streams frame it.
    pub fn line(&self) -> Vec<u8> {
        let mut line = serde_json::to_vec(self).expect("messages serialize to JSON");
        // Line breaks only stand between tokens (in strings they are escaped): a
        // server's result may be indented.
        line.retain(|b| !matches!(b, b'\n' | b'\r'));
        line.push(b'\n');
        line
    }

    /// Whether this is a tool's result that reports an error.
    pub fn is_tool_error(&self) -> bool {
        #[derive(serde::Deserialize)]
        struct Outcome {
            #[serde(default, rename = "isError")]
            is_error: bool,
        }
        let outcome = self.result.as_ref().map(|r| serde_json::from_str::<Outcome>(r.get()));
        matches!(outcome, Some(Ok(Outcome { is_error: true })))
    }

    /// Adds text to an answer: to the error message, or as one more content item
    /// of the tool result.
    pub fn append(&mut self, text: &str) {
        if let Some(e) = &mut self.error {
            e.message = format!("{}\n\n{text}", e.message);
        }
        self.edit_content(|content| content.push(text_item(text)));
    }

    /// Puts text first in an answer.
    pub fn prepend(&mut self, text: &str) {
        if let Some(e) = &mut self.error {
            e.message = format!("{text}\n\n{}", e.message);
        }
        self.edit_content(|content| content.insert(0, text_item(text)));
    }

    fn edit_content(&mut self, edit: impl FnOnce(&mut Vec<Value>)) {
        if self.error.is_some() {
            return;
        }
        let Some(Ok(mut result)) = self.result.as_ref().map(|r| serde_json::from_str::<Map<_, _>>(r.get())) else {
            return;
        };
        let content = result.entry("content").or_insert_with(|| json!([]));
        if !content.is_array() {
            *content = json!([]);
        }
        if let Value::Array(items) = content {
            edit(items);
        }
        self.result = Some(raw(&result));
    }

    /// Whether the answer is an error or a tool result with isError.
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.result.as_deref().is_some_and(|r| result_text(r).1)
    }
}

impl Serialize for Message {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            jsonrpc: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            id: Option<&'a RawValue>,
            #[serde(skip_serializing_if = "str::is_empty")]
            method: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            params: Option<&'a RawValue>,
            #[serde(skip_serializing_if = "Option::is_none")]
            result: Option<&'a RawValue>,
            #[serde(skip_serializing_if = "Option::is_none")]
            error: Option<&'a RpcError>,
        }
        Wire {
            jsonrpc: "2.0",
            id: self.id.as_deref(),
            method: &self.method,
            params: self.params.as_deref(),
            result: self.result.as_deref(),
            error: self.error.as_ref(),
        }
        .serialize(s)
    }
}

impl RpcError {
    fn parse(value: &RawValue) -> Result<Self, String> {
        let mismatch = |v: &str, field: &str| {
            Err(format!(
                "json: cannot unmarshal {} into Go struct field message.error{field}",
                syntax::kind(v)
            ))
        };
        let Ok(fields) = serde_json::from_str::<Fields>(value.get()) else {
            return mismatch(value.get(), " of type mcp.rpcError");
        };
        let mut error = Self::default();
        for (name, value) in fields.0 {
            let v = value.get();
            if v == "null" {
            } else if name.eq_ignore_ascii_case("code") {
                let Ok(code) = v.parse() else {
                    let number = if syntax::kind(v) == "number" {
                        &format!(" {v}")
                    } else {
                        ""
                    };
                    return mismatch(v, ".code of type int")
                        .map_err(|e: String| e.replacen(syntax::kind(v), &format!("{}{number}", syntax::kind(v)), 1));
                };
                error.code = code;
            } else if name.eq_ignore_ascii_case("message") {
                let Ok(message) = serde_json::from_str(v) else {
                    return mismatch(v, ".message of type string");
                };
                error.message = message;
            }
        }
        Ok(error)
    }
}

/// Parses a JSON-RPC message or batch; garbage yields nothing.
pub fn decode_messages(body: &[u8]) -> Vec<Message> {
    let body = body.trim_ascii();
    if body.first() != Some(&b'[') {
        return Message::parse(body)
            .ok()
            .filter(|_| !body.is_empty())
            .into_iter()
            .collect();
    }
    let text = String::from_utf8_lossy(body);
    let batch: Vec<&RawValue> = serde_json::from_str(&text).unwrap_or_default();
    batch
        .iter()
        .filter_map(|m| Message::parse(m.get().as_bytes()).ok())
        .collect()
}

/// The name and arguments of a tools/call; what is missing or malformed is empty.
pub fn call_params(params: Option<&RawValue>) -> (String, Map<String, Value>) {
    let mut params: Value = params
        .and_then(|p| serde_json::from_str(p.get()).ok())
        .unwrap_or_default();
    let args = match params.get_mut("arguments").map(Value::take) {
        Some(Value::Object(args)) => args,
        _ => Map::new(),
    };
    (params["name"].as_str().unwrap_or_default().into(), args)
}

fn text_item(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

pub fn tool_result(text: &str, is_error: bool) -> Raw {
    raw(&json!({"content": [text_item(text)], "isError": is_error}))
}

/// The result of a tools/call that failed in a way the agent can recover from.
pub fn tool_error(text: &str) -> Raw {
    tool_result(&format!("sonarless-mcp: {text}"), true)
}

/// A tool result's first text and its isError flag.
pub fn result_text(result: &RawValue) -> (String, bool) {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Outcome {
        content: Vec<Item>,
        is_error: bool,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Item {
        text: String,
    }
    let r: Outcome = serde_json::from_str(result.get()).unwrap_or_default();
    (r.content.into_iter().next().unwrap_or_default().text, r.is_error)
}
