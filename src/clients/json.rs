//! Ordered JSON editing: the user's key order, other settings, number and string
//! spellings all survive, because values are copied as raw text.
use anyhow::{Result, anyhow, bail};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::path::Path;
use std::{fmt, fs, io};

/// An object's members in file order, values as raw text.
type Object<'a> = Vec<(String, Cow<'a, str>)>;

/// The members of the object `text` starts with. What follows it is not looked at.
/// The object `text` starts with. Lookups use it as it is; an edit also needs that
/// nothing follows (`parse_file`).
fn parse(text: &str) -> Result<Object<'_>> {
    parse_to(text, |_| Ok(()))
}

type Json<'a> = serde_json::Deserializer<serde_json::de::StrRead<'a>>;

fn parse_to<'a>(text: &'a str, end: fn(&mut Json<'a>) -> serde_json::Result<()>) -> Result<Object<'a>> {
    struct Members;
    impl<'de> Visitor<'de> for Members {
        type Value = Object<'de>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = vec![];
            while let Some((key, value)) = map.next_entry::<String, &RawValue>()? {
                out.push((key, value.get().into()));
            }
            Ok(out)
        }
    }
    if !text.trim_start().starts_with('{') {
        bail!("not a JSON object");
    }
    let mut json = serde_json::Deserializer::from_str(text);
    let object = json.deserialize_map(Members);
    object
        .and_then(|object| end(&mut json).map(|()| object))
        .map_err(|e| anyhow!(reason(text, &e)))
}

/// Why `text` is not plain JSON, in the words the Go versions used for what
/// people do write there: comments and trailing commas.
fn reason(text: &str, e: &serde_json::Error) -> String {
    let message = e.to_string();
    let message = message.split(" at line ").next().unwrap_or_default();
    let line_start: usize = text.split_inclusive('\n').take(e.line().max(1) - 1).map(str::len).sum();
    let at = line_start + e.column().max(1) - 1;
    let (Some(before), Some(found)) = (text.get(..at), text.get(at..).and_then(|t| t.chars().next())) else {
        return message.into();
    };
    let top_level = depth(before) == 1;
    let (found, context) = match message {
        "trailing characters" => return "there is text after the closing brace".into(),
        "trailing comma" if top_level => (',', "looking for beginning of value"),
        "key must be a string" if top_level => (found, "looking for beginning of value"),
        "trailing comma" | "key must be a string" => (found, "looking for beginning of object key string"),
        "expected value" => (found, "looking for beginning of value"),
        "expected `:`" => (found, "after object key"),
        "expected `,` or `}`" => (found, "after object key:value pair"),
        "expected `,` or `]`" => (found, "after array element"),
        _ => return message.into(),
    };
    format!("invalid character {found:?} {context}")
}

/// How many objects and arrays are open at the end of `text`.
fn depth(text: &str) -> usize {
    let mut open = 0;
    outside_strings(text, |c, in_string| match c {
        _ if in_string => {}
        '{' | '[' => open += 1,
        '}' | ']' => open -= 1,
        _ => {}
    });
    open
}

/// Calls `f` with every character and whether it belongs to a string.
fn outside_strings(json: &str, mut f: impl FnMut(char, bool)) {
    let (mut in_string, mut escaped) = (false, false);
    for c in json.chars() {
        f(c, in_string || c == '"');
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = in_string,
            '"' => in_string = !in_string,
            _ => {}
        }
    }
}

/// `json` with two-space indentation and its tokens as they are.
fn indent(json: &str) -> String {
    let mut out = String::with_capacity(json.len() * 2);
    let (mut depth, mut opened) = (0, false);
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n("  ", depth));
    };
    outside_strings(json, |c, in_string| {
        if !in_string && c.is_ascii_whitespace() {
            return;
        }
        let closes = !in_string && matches!(c, '}' | ']');
        if opened && !closes {
            depth += 1;
            newline(&mut out, depth);
        } else if closes && !opened {
            depth -= 1;
            newline(&mut out, depth);
        }
        opened = !in_string && matches!(c, '{' | '[');
        out.push(c);
        match c {
            ',' if !in_string => newline(&mut out, depth),
            ':' if !in_string => out.push(' '),
            _ => {}
        }
    });
    out
}

/// `value` as Go's encoding/json writes it: HTML characters escaped.
pub fn to_string(value: &impl serde::Serialize) -> String {
    let text = serde_json::to_string(value).expect("a plain value serializes");
    escape_html(&text)
}

/// `to_string`, indented by two spaces.
pub fn to_string_pretty(value: &impl serde::Serialize) -> String {
    indent(&to_string(value))
}

fn escape_html(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        match c {
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => out += &format!("\\u{:04x}", c as u32),
            _ => out.push(c),
        }
    }
    out
}

fn member<'o>(object: &'o Object, key: &str) -> Option<&'o str> {
    object.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_ref())
}

/// The file's text; empty when there is none.
fn read(file: &Path) -> Result<String> {
    match fs::read_to_string(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(super::io_error("open", file, &e)),
        Ok(text) => Ok(text),
    }
}

fn parse_file<'a>(file: &Path, text: &'a str) -> Result<Object<'a>> {
    if text.trim().is_empty() {
        return Ok(vec![]);
    }
    // What follows the object, a comment say, would be lost when it is written back.
    parse_to(text, Json::end).map_err(|e| {
        anyhow!(
            "{}: {e} (only plain JSON is edited; fix or add the entry by hand)",
            file.display()
        )
    })
}

/// The object with the member at `path` set to `value` (missing objects on the
/// way are created) or, without one, removed.
fn edit<'a>(mut object: Object<'a>, path: &[&str], value: Option<&'a str>) -> Result<String> {
    let (key, rest) = path.split_first().expect("a path names a member");
    let value: Option<Cow<str>> = if rest.is_empty() {
        value.map(Into::into)
    } else {
        let inner = match member(&object, key) {
            Some(text) => parse(text).map_err(|_| anyhow!("{key:?} is not an object"))?,
            None => vec![],
        };
        Some(edit(inner, rest, value)?.into())
    };
    match value {
        None => object.retain(|(k, _)| k != key),
        Some(new) => match object.iter_mut().find(|(k, _)| k == key) {
            Some((_, old)) => *old = new,
            None => object.push(((*key).into(), new)),
        },
    }
    let members: Vec<_> = object.iter().map(|(k, v)| format!("{}:{v}", to_string(k))).collect();
    Ok(format!("{{{}}}", members.join(",")))
}

/// The path of `name` in a section: a key, or a dotted path to a nested object
/// ("mcp.servers").
fn path_of<'a>(section: &'a str, name: &'a str) -> Vec<&'a str> {
    section.split('.').chain([name]).collect()
}

fn lookup(text: &str, path: &[&str]) -> Option<String> {
    let (key, rest) = path.split_first()?;
    let object = parse(text).ok()?;
    let value = member(&object, key)?;
    if rest.is_empty() {
        Some(value.into())
    } else {
        lookup(value, rest)
    }
}

/// Why a file that mentions `name` cannot be read as JSON, if it cannot.
pub fn unreadable(file: &Path, name: &str) -> Option<anyhow::Error> {
    let text = read(file).ok().filter(|text| text.contains(name))?;
    parse(&text).err()?;
    parse_file(file, &text).err()
}

/// The raw JSON of section.name, if present.
pub fn entry(file: &Path, section: &str, name: &str) -> Option<String> {
    lookup(&read(file).ok()?, &path_of(section, name))
}

/// The members of a file's section ("mcp.servers" is one in another), raw.
pub fn section(file: &Path, name: &str) -> Option<Vec<String>> {
    let path: Vec<_> = name.split('.').collect();
    let section = lookup(&read(file).ok()?, &path)?;
    let members = parse(&section).ok()?;
    Some(members.into_iter().map(|(_, v)| v.into_owned()).collect())
}

/// Whether the file has an object at `path`, and whether that has any member.
pub fn object_at(file: &Path, path: &[&str]) -> Option<bool> {
    let text = lookup(&read(file).ok()?, path)?;
    parse(&text).ok().map(|o| !o.is_empty())
}

pub fn set(file: &Path, section: &str, name: &str, value: &serde_json::Value) -> Result<()> {
    let text = read(file)?;
    let edited = edit(
        parse_file(file, &text)?,
        &path_of(section, name),
        Some(&to_string(value)),
    )
    .map_err(|e| anyhow!("{}: {e}", file.display()))?;
    super::write_file(file, &(indent(&edited) + "\n"))
}

pub fn delete(file: &Path, section: &str, name: &str) -> Result<()> {
    if entry(file, section, name).is_none() {
        return Ok(());
    }
    let text = read(file)?;
    let edited = edit(parse_file(file, &text)?, &path_of(section, name), None)?;
    super::write_file(file, &(indent(&edited) + "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("opencode.json");
        fs::write(&f, body).unwrap();
        (dir, f)
    }

    #[test]
    fn a_set_keeps_order_spelling_and_other_entries() {
        let (_dir, f) = file(
            r#"{ "$schema": "https:\/\/x/<a>", "mcp": { "context7": {"n":1.50e+3, "e": { }, "l":[ ]} }, "model": "\u003cx\u003e" }"#,
        );
        set(&f, "mcp", "sonarqube", &json!({"command": ["/b/a&b", "mcp"]})).unwrap();
        let want = r#"{
  "$schema": "https:\/\/x/<a>",
  "mcp": {
    "context7": {
      "n": 1.50e+3,
      "e": {},
      "l": []
    },
    "sonarqube": {
      "command": [
        "/b/a\u0026b",
        "mcp"
      ]
    }
  },
  "model": "\u003cx\u003e"
}
"#;
        assert_eq!(fs::read_to_string(&f).unwrap(), want);

        set(&f, "mcp", "sonarqube", &json!({})).unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap().matches("sonarqube").count(), 1);
        delete(&f, "mcp", "sonarqube").unwrap();
        assert!(entry(&f, "mcp", "sonarqube").is_none() && entry(&f, "mcp", "context7").is_some());
    }

    #[test]
    fn a_missing_file_and_nested_sections_are_created() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("nested/mcp.json");
        set(&f, "mcp.servers", "sonarqube", &json!({"type": "local"})).unwrap();
        assert_eq!(
            entry(&f, "mcp.servers", "sonarqube").unwrap().replace([' ', '\n'], ""),
            r#"{"type":"local"}"#
        );
    }

    #[test]
    fn what_is_not_plain_json_is_refused_with_gos_reason() {
        for (body, why) in [
            ("// c\n{}", "not a JSON object"),
            (
                "{\n // c\n \"a\":1}",
                "invalid character '/' looking for beginning of value",
            ),
            ("{\"a\":1}\n// c", "there is text after the closing brace"),
            ("{\"a\":1,\n}", "invalid character ',' looking for beginning of value"),
            ("{\"a\":1 // c\n}", "invalid character '/' after object key:value pair"),
            (
                "{\"a\":{\n // c\n\"b\":1}}",
                "invalid character '/' looking for beginning of object key string",
            ),
            (
                "{\"a\":{\"b\":1,}}",
                "invalid character '}' looking for beginning of object key string",
            ),
            ("{\"a\":[1 // c\n]}", "invalid character '/' after array element"),
            (
                "{\"a\": // c\n1}",
                "invalid character '/' looking for beginning of value",
            ),
            ("{\"a\" 1}", "invalid character '1' after object key"),
        ] {
            let (_dir, f) = file(body);
            let got = set(&f, "servers", "sonarqube", &json!({})).unwrap_err().to_string();
            let want = format!(
                "{}: {why} (only plain JSON is edited; fix or add the entry by hand)",
                f.display()
            );
            assert_eq!(got, want, "{body}");
            assert_eq!(fs::read_to_string(&f).unwrap(), body);
        }
        let (_dir, f) = file(r#"{"mcp":[]}"#);
        let got = set(&f, "mcp", "sonarqube", &json!({})).unwrap_err().to_string();
        assert_eq!(got, format!("{}: \"mcp\" is not an object", f.display()));
    }

    #[test]
    fn an_entry_before_a_trailing_comment_is_found_but_not_edited() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("c.json");
        let text = "{\"mcp\": {\"x\": {}}}\n// mine\n";
        std::fs::write(&file, text).unwrap();
        assert!(entry(&file, "mcp", "x").is_some());
        assert!(delete(&file, "mcp", "x").unwrap_err().to_string().contains("by hand"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }
}
