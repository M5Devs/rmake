//! Tiny JSON reader for the crates.io version-resolution API.

use crate::error::Result;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(entries) => entries
                .iter()
                .find(|(entry_key, _)| entry_key == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(values) => Some(values),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }
}

pub fn parse(input: &str) -> Result<Value> {
    let mut parser = Parser {
        input: input.as_bytes(),
        position: 0,
    };
    let value = parser.value()?;
    parser.skip_whitespace();
    if parser.position != parser.input.len() {
        bail!("trailing characters in JSON");
    }
    Ok(value)
}

struct Parser<'a> {
    input: &'a [u8],
    position: usize,
}

impl Parser<'_> {
    fn value(&mut self) -> Result<Value> {
        self.skip_whitespace();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b't') => {
                self.expect_literal("true")?;
                Ok(Value::Bool(true))
            }
            Some(b'f') => {
                self.expect_literal("false")?;
                Ok(Value::Bool(false))
            }
            Some(b'n') => {
                self.expect_literal("null")?;
                Ok(Value::Null)
            }
            Some(b'-') | Some(b'0'..=b'9') => self.number(),
            _ => bail!("unexpected end of JSON"),
        }
    }

    fn object(&mut self) -> Result<Value> {
        self.expect(b'{')?;
        self.skip_whitespace();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.position += 1;
            return Ok(Value::Object(entries));
        }
        loop {
            self.skip_whitespace();
            let key = self.string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            let value = self.value()?;
            entries.push((key, value));
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.position += 1;
                }
                Some(b'}') => {
                    self.position += 1;
                    break;
                }
                _ => bail!("expected ',' or '}}' in JSON object"),
            }
        }
        Ok(Value::Object(entries))
    }

    fn array(&mut self) -> Result<Value> {
        self.expect(b'[')?;
        self.skip_whitespace();
        let mut values = Vec::new();
        if self.peek() == Some(b']') {
            self.position += 1;
            return Ok(Value::Array(values));
        }
        loop {
            values.push(self.value()?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.position += 1;
                }
                Some(b']') => {
                    self.position += 1;
                    break;
                }
                _ => bail!("expected ',' or ']' in JSON array"),
            }
        }
        Ok(Value::Array(values))
    }

    fn string(&mut self) -> Result<String> {
        self.expect(b'"')?;
        let mut bytes = Vec::new();
        loop {
            let byte = self
                .next()
                .ok_or_else(|| anyhow!("unterminated JSON string"))?;
            match byte {
                b'"' => break,
                b'\\' => {
                    let escape = self
                        .next()
                        .ok_or_else(|| anyhow!("unterminated JSON escape"))?;
                    match escape {
                        b'"' => bytes.push(b'"'),
                        b'\\' => bytes.push(b'\\'),
                        b'/' => bytes.push(b'/'),
                        b'b' => bytes.push(0x08),
                        b'f' => bytes.push(0x0c),
                        b'n' => bytes.push(b'\n'),
                        b'r' => bytes.push(b'\r'),
                        b't' => bytes.push(b'\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            let character = char::from_u32(code as u32)
                                .ok_or_else(|| anyhow!("invalid JSON unicode escape"))?;
                            let mut buffer = [0u8; 4];
                            bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
                        }
                        _ => bail!("invalid JSON escape"),
                    }
                }
                other => bytes.push(other),
            }
        }
        Ok(String::from_utf8(bytes)?)
    }

    fn hex4(&mut self) -> Result<u16> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self
                .next()
                .ok_or_else(|| anyhow!("short JSON unicode escape"))?;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => bail!("invalid JSON unicode escape"),
            };
            value = value * 16 + digit as u16;
        }
        Ok(value)
    }

    fn number(&mut self) -> Result<Value> {
        let start = self.position;
        while let Some(byte) = self.peek() {
            match byte {
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9' => self.position += 1,
                _ => break,
            }
        }
        let text = std::str::from_utf8(&self.input[start..self.position])?;
        let number = text
            .parse::<f64>()
            .map_err(|_| anyhow!("invalid JSON number `{text}`"))?;
        Ok(Value::Number(number))
    }

    fn expect_literal(&mut self, literal: &str) -> Result<()> {
        let end = self.position + literal.len();
        if end > self.input.len() || &self.input[self.position..end] != literal.as_bytes() {
            bail!("invalid JSON literal");
        }
        self.position = end;
        Ok(())
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.peek() == Some(byte) {
            self.position += 1;
            Ok(())
        } else {
            bail!("expected '{}' in JSON", byte as char)
        }
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.position += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.position).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let byte = self.peek();
        if byte.is_some() {
            self.position += 1;
        }
        byte
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_objects_and_arrays() {
        let value = parse(r#"{"a":1,"b":[true,"x",null],"c":{"d":false}}"#).unwrap();
        assert_eq!(value.get("a"), Some(&Value::Number(1.0)));
        let array = value.get("b").and_then(Value::as_array).unwrap();
        assert_eq!(array[0].as_bool(), Some(true));
        assert_eq!(array[1].as_str(), Some("x"));
        assert_eq!(
            value
                .get("c")
                .and_then(|c| c.get("d"))
                .and_then(Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn parses_crates_io_shape() {
        let value = parse(
            r#"{"versions":[{"num":"1.0.19","yanked":false},{"num":"1.0.20","yanked":true}]}"#,
        )
        .unwrap();
        let versions = value.get("versions").and_then(Value::as_array).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(
            versions[0].get("num").and_then(Value::as_str),
            Some("1.0.19")
        );
        assert_eq!(
            versions[1].get("yanked").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn rejects_invalid_json() {
        assert!(parse("{").is_err());
        assert!(parse("[1,]").is_err());
        assert!(parse("{\"a\":}").is_err());
    }
}
