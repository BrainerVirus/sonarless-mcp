//! What Go's encoding/json (1.27) says about JSON it can't read. Clients saw these
//! texts from the Go versions; serde's differ.

/// The first syntax error in `text`, in Go's words.
pub fn check(text: &[u8]) -> Result<(), String> {
    let mut s = Scanner { text, at: 0 };
    s.value()?;
    match s.next() {
        None => Ok(()),
        Some(_) => s.unexpected("after top-level value"),
    }
}

/// What Go calls the type of a JSON value.
pub fn kind(value: &str) -> &'static str {
    match value.as_bytes().first() {
        Some(b'{') => "object",
        Some(b'[') => "array",
        Some(b'"') => "string",
        Some(b't' | b'f') => "bool",
        _ => "number",
    }
}

struct Scanner<'a> {
    text: &'a [u8],
    at: usize,
}

type Checked = Result<(), String>;

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    /// The next byte that isn't white space.
    fn next(&mut self) -> Option<u8> {
        while let Some(b' ' | b'\t' | b'\r' | b'\n') = self.peek() {
            self.at += 1;
        }
        self.peek()
    }

    fn unexpected(&self, context: &str) -> Checked {
        if self.at >= self.text.len() {
            return Err("unexpected end of JSON input".into());
        }
        Err(format!(
            "invalid character {} {context}",
            quote_first(&self.text[self.at..])
        ))
    }

    /// One value with everything in it; the open brackets are kept in a list, so
    /// deep nesting costs no stack.
    fn value(&mut self) -> Checked {
        let mut open = vec![];
        loop {
            match self.next() {
                Some(b @ (b'{' | b'[')) => {
                    self.at += 1;
                    let close = b + 2;
                    if self.next() != Some(close) {
                        open.push(close);
                        if close == b'}' {
                            self.key()?;
                        }
                        continue;
                    }
                    self.at += 1;
                }
                Some(b'"') => self.string()?,
                Some(b'-' | b'0'..=b'9') => self.number()?,
                Some(b't') => self.literal("true")?,
                Some(b'f') => self.literal("false")?,
                Some(b'n') => self.literal("null")?,
                _ => return self.unexpected("looking for beginning of value"),
            }
            loop {
                let Some(close) = open.last() else { return Ok(()) };
                match self.next() {
                    Some(b) if b == *close => {
                        self.at += 1;
                        open.pop();
                    }
                    Some(b',') => {
                        self.at += 1;
                        if *close == b'}' {
                            self.key()?;
                        }
                        break;
                    }
                    _ if *close == b'}' => return self.unexpected("after object key:value pair"),
                    _ => return self.unexpected("after array element"),
                }
            }
        }
    }

    /// An object key and its colon.
    fn key(&mut self) -> Checked {
        if self.next() != Some(b'"') {
            return self.unexpected("looking for beginning of object key string");
        }
        self.string()?;
        if self.next() != Some(b':') {
            return self.unexpected("after object key");
        }
        self.at += 1;
        Ok(())
    }

    fn literal(&mut self, word: &str) -> Checked {
        for want in word.bytes() {
            if self.peek() != Some(want) {
                return self.unexpected(&format!("in literal {word} (expecting '{}')", want as char));
            }
            self.at += 1;
        }
        Ok(())
    }

    fn string(&mut self) -> Checked {
        self.at += 1;
        loop {
            match self.peek() {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(());
                }
                Some(b'\\') => self.escape()?,
                Some(b' '..) => self.at += 1,
                _ => return self.unexpected("in string"),
            }
        }
    }

    fn escape(&mut self) -> Checked {
        let rest = &self.text[self.at..];
        let len = match rest.get(1) {
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => 2,
            Some(b'u') => {
                let digits = &rest[2..rest.len().min(6)];
                if !digits.iter().all(u8::is_ascii_hexdigit) {
                    return Err(bad_escape(&rest[..rest.len().min(6)]));
                }
                2 + digits.len()
            }
            Some(_) => return Err(bad_escape(&rest[..2])),
            None => 1,
        };
        self.at += len;
        Ok(())
    }

    fn number(&mut self) -> Checked {
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        if self.peek() == Some(b'0') {
            self.at += 1;
        } else {
            self.digits()?;
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            self.digits()?;
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.at += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.at += 1;
            }
            self.digits()?;
        }
        Ok(())
    }

    fn digits(&mut self) -> Checked {
        let start = self.at;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.at += 1;
        }
        if self.at == start {
            return self.unexpected("in numeric literal");
        }
        Ok(())
    }
}

fn bad_escape(text: &[u8]) -> String {
    let plain = |c: char| c != '`' && !c.is_whitespace() && c != char::REPLACEMENT_CHARACTER && printable(c);
    let quoted = match std::str::from_utf8(text) {
        Ok(s) if s.chars().all(plain) => format!("`{s}`"),
        _ => {
            let mut out = String::from('"');
            let mut rest = text;
            while !rest.is_empty() {
                let (c, len) = first_char(rest);
                out += &escape_char(c, rest[0], '"');
                rest = &rest[len..];
            }
            out + "\""
        }
    };
    format!("invalid escape sequence {quoted} in string")
}

/// Go's strconv.QuoteRune of the first character, or its byte when it isn't UTF-8.
fn quote_first(text: &[u8]) -> String {
    format!("'{}'", escape_char(first_char(text).0, text[0], '\''))
}

/// The first character and its length; none for a byte that isn't UTF-8.
fn first_char(text: &[u8]) -> (Option<char>, usize) {
    let head = &text[..text.len().min(4)];
    let valid = match std::str::from_utf8(head) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or_default(),
    };
    valid.chars().next().map_or((None, 1), |c| (Some(c), c.len_utf8()))
}

fn printable(c: char) -> bool {
    matches!(c, '\'' | '"' | '\\') || c.escape_debug().len() == 1
}

/// One character of a Go literal delimited by `quote`; `byte` stands for one that isn't UTF-8.
fn escape_char(c: Option<char>, byte: u8, quote: char) -> String {
    let Some(c) = c else { return format!("\\x{byte:02x}") };
    match c {
        '\x07' => "\\a".into(),
        '\x08' => "\\b".into(),
        '\x0c' => "\\f".into(),
        '\n' => "\\n".into(),
        '\r' => "\\r".into(),
        '\t' => "\\t".into(),
        '\x0b' => "\\v".into(),
        '\\' => "\\\\".into(),
        c if c == quote => format!("\\{c}"),
        c if printable(c) => c.into(),
        c if c.is_ascii() => format!("\\x{:02x}", c as u32),
        c if (c as u32) < 0x10000 => format!("\\u{:04x}", c as u32),
        c => format!("\\U{:08x}", c as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::super::message::Message;

    /// Every text comes from the Go binary (`sl-go mcp`).
    #[test]
    fn errors_are_worded_like_gos() {
        for (line, want) in [
            ("nope\n", "invalid character 'o' in literal null (expecting 'u')"),
            ("{\"jsonrpc\":\n", "unexpected end of JSON input"),
            (
                "[1,2]",
                "json: cannot unmarshal array into Go value of type mcp.message",
            ),
            (
                r#"{"method":"a" "id":1}"#,
                "invalid character '\"' after object key:value pair",
            ),
            (
                r#"{"method":"a",}"#,
                "invalid character '}' looking for beginning of object key string",
            ),
            (r#"{"method":"a"} x"#, "invalid character 'x' after top-level value"),
            ("[1 2]", "invalid character '2' after array element"),
            (r#"{"a":1.x}"#, "invalid character 'x' in numeric literal"),
            (r#"{"a":"\q"}"#, "invalid escape sequence `\\q` in string"),
            (r#"{"a":"\u12G4"}"#, "invalid escape sequence `\\u12G4` in string"),
            (r#"{"a" 1}"#, "invalid character '1' after object key"),
            ("{\"a\":\"\t\"}", "invalid character '\\t' in string"),
            (
                r#"{"method":5,"id":1}"#,
                "json: cannot unmarshal number into Go struct field message.method of type string",
            ),
            (
                r#"{"method":"ping","error":5}"#,
                "json: cannot unmarshal number into Go struct field message.error of type mcp.rpcError",
            ),
            (
                r#"{"method":"ping","error":{"code":"x"}}"#,
                "json: cannot unmarshal string into Go struct field message.error.code of type int",
            ),
        ] {
            assert_eq!(Message::parse(line.as_bytes()).unwrap_err(), want, "{line}");
        }
        assert!(Message::parse(br#" {"id":null,"method":"ping","params":[-0.5e+1,true,{}]} "#).is_ok());
    }
}
