//! Minimal JSON reader for the bridge's two input files. The Go service
//! leans on `encoding/json`; the Rust port keeps the same accept/reject
//! behaviour for the shapes it reads (objects of strings for the palette,
//! the nested preferences object) without pulling in a JSON crate — the
//! Go module is stdlib-only and this crate keeps that property.

/// A parsed JSON value. Numbers keep their source lexeme so compaction can
/// reproduce the input byte for byte outside whitespace.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<Value>),
    /// Members in input order; lookup is last-wins, as in a Go map.
    Object(Vec<(String, Value)>),
}

impl Value {
    /// The `encoding/json` name for this value's kind, for error messages.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    /// Last member with this key of an object value.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => members.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Vec<(String, Value)>> {
        match self {
            Value::Object(members) => Some(members),
            _ => None,
        }
    }
}

/// Parses a complete JSON document; trailing non-whitespace is an error.
pub fn parse(data: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(data).map_err(|_| "json: invalid UTF-8".to_string())?;
    let mut parser = Parser {
        chars: text.chars().collect(),
        pos: 0,
    };
    let value = parser.value()?;
    parser.skip_ws();
    if parser.pos != parser.chars.len() {
        return Err("json: trailing data after top-level value".to_string());
    }
    Ok(value)
}

/// `json.Compact`: the input with insignificant whitespace removed, string
/// contents and number lexemes preserved. The input must already be valid
/// JSON (callers parse first); invalid input is an error.
pub fn compact(data: &[u8]) -> Result<Vec<u8>, String> {
    parse(data)?;
    let mut out = Vec::with_capacity(data.len());
    let mut in_string = false;
    let mut escaped = false;
    for &byte in data {
        if in_string {
            out.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b' ' | b'\t' | b'\n' | b'\r' => {}
            b'"' => {
                in_string = true;
                out.push(byte);
            }
            _ => out.push(byte),
        }
    }
    Ok(out)
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, want: char) -> Result<(), String> {
        self.skip_ws();
        match self.bump() {
            Some(ch) if ch == want => Ok(()),
            Some(ch) => Err(format!("json: expected {want:?}, found {ch:?}")),
            None => Err(format!("json: expected {want:?}, found end of input")),
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), String> {
        for want in word.chars() {
            if self.bump() != Some(want) {
                return Err(format!("json: invalid literal, wanted {word}"));
            }
        }
        Ok(())
    }

    fn value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        match self.peek() {
            Some('{') => {
                self.pos += 1;
                let mut members = Vec::new();
                self.skip_ws();
                if self.peek() == Some('}') {
                    self.pos += 1;
                    return Ok(Value::Object(members));
                }
                loop {
                    let key = match self.value()? {
                        Value::String(text) => text,
                        _ => return Err("json: object key must be a string".to_string()),
                    };
                    self.expect(':')?;
                    let member = self.value()?;
                    members.push((key, member));
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => {}
                        Some('}') => break,
                        other => {
                            return Err(format!("json: expected ',' or '}}', found {other:?}"))
                        }
                    }
                }
                Ok(Value::Object(members))
            }
            Some('[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(']') {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                loop {
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.bump() {
                        Some(',') => {}
                        Some(']') => break,
                        other => return Err(format!("json: expected ',' or ']', found {other:?}")),
                    }
                }
                Ok(Value::Array(items))
            }
            Some('"') => Ok(Value::String(self.string()?)),
            Some('t') => {
                self.literal("true")?;
                Ok(Value::Bool(true))
            }
            Some('f') => {
                self.literal("false")?;
                Ok(Value::Bool(false))
            }
            Some('n') => {
                self.literal("null")?;
                Ok(Value::Null)
            }
            Some('-') | Some('0'..='9') => self.number(),
            Some(ch) => Err(format!("json: unexpected character {ch:?}")),
            None => Err("json: unexpected end of input".to_string()),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err("json: unterminated string".to_string()),
                Some('"') => return Ok(out),
                Some('\\') => match self.bump() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('/') => out.push('/'),
                    Some('b') => out.push('\u{8}'),
                    Some('f') => out.push('\u{c}'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('u') => out.push(self.unicode_escape()?),
                    other => return Err(format!("json: invalid escape {other:?}")),
                },
                Some(ch) if (ch as u32) < 0x20 => {
                    return Err("json: control character in string".to_string());
                }
                Some(ch) => out.push(ch),
            }
        }
    }

    fn unicode_escape(&mut self) -> Result<char, String> {
        let hex4 = |parser: &mut Parser| -> Result<u32, String> {
            let mut value = 0u32;
            for _ in 0..4 {
                let digit = parser
                    .bump()
                    .and_then(|ch| ch.to_digit(16))
                    .ok_or_else(|| "json: bad \\u escape".to_string())?;
                value = value * 16 + digit;
            }
            Ok(value)
        };
        let first = hex4(self)?;
        if (0xd800..0xdc00).contains(&first) {
            // High surrogate: a low-surrogate escape must follow.
            if self.bump() != Some('\\') || self.bump() != Some('u') {
                return Err("json: lone surrogate in string".to_string());
            }
            let second = hex4(self)?;
            if !(0xdc00..0xe000).contains(&second) {
                return Err("json: lone surrogate in string".to_string());
            }
            let combined = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
            char::from_u32(combined).ok_or_else(|| "json: bad \\u escape".to_string())
        } else if (0xdc00..0xe000).contains(&first) {
            Err("json: lone surrogate in string".to_string())
        } else {
            char::from_u32(first).ok_or_else(|| "json: bad \\u escape".to_string())
        }
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        match self.peek() {
            Some('0') => self.pos += 1,
            Some('1'..='9') => {
                while matches!(self.peek(), Some('0'..='9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("json: invalid number".to_string()),
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err("json: invalid number".to_string());
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some('0'..='9')) {
                return Err("json: invalid number".to_string());
            }
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
            }
        }
        Ok(Value::Number(self.chars[start..self.pos].iter().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::{compact, parse, Value};

    #[test]
    fn parses_nested_values() {
        let value = parse(r#"{"a":[1,2.5e2,true,null,"x\"y"],"b":{"c":"é"}}"#.as_bytes()).unwrap();
        assert_eq!(
            value.get("b").and_then(|b| b.get("c")),
            Some(&Value::String("é".to_string()))
        );
        assert_eq!(
            value.get("a"),
            Some(&Value::Array(vec![
                Value::Number("1".to_string()),
                Value::Number("2.5e2".to_string()),
                Value::Bool(true),
                Value::Null,
                Value::String("x\"y".to_string()),
            ]))
        );
    }

    #[test]
    fn rejects_malformed_documents() {
        for bad in [
            &b""[..],
            b"{",
            b"[1,]",
            b"{\"a\":}",
            b"01",
            b"1 2",
            b"\"unterminated",
            b"{'a':1}",
        ] {
            assert!(parse(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn compact_strips_only_insignificant_whitespace() {
        assert_eq!(
            compact(b" { \"a\" : \"x y \\n\" , \"b\" : [ 1 , 2 ] } ").unwrap(),
            br#"{"a":"x y \n","b":[1,2]}"#
        );
        assert!(compact(b"{").is_err());
    }
}
