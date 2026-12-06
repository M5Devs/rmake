//! Small TOML reader covering the Cargo.toml shapes RMake migrates.

use crate::error::Result;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(String),
    Integer(i64),
    Boolean(bool),
    Array(Vec<Value>),
    Table(Table),
}

pub type Table = BTreeMap<String, Value>;

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Boolean(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(values) => Some(values),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(values) => Some(values),
            _ => None,
        }
    }

    pub fn as_table(&self) -> Option<&Table> {
        match self {
            Value::Table(table) => Some(table),
            _ => None,
        }
    }

    pub fn as_table_mut(&mut self) -> Option<&mut Table> {
        match self {
            Value::Table(table) => Some(table),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_table().and_then(|table| table.get(key))
    }
}

pub fn from_str(content: &str) -> Result<Value> {
    let lines: Vec<&str> = content.lines().collect();
    let mut root = Table::new();
    let mut section: Vec<String> = Vec::new();
    let mut array_section = false;
    let mut index = 0;

    while index < lines.len() {
        let line = strip_comment(lines[index]).trim();
        if line.is_empty() {
            index += 1;
            continue;
        }
        if line.starts_with('[') {
            let (parsed, is_array) = parse_section_header(line)?;
            if is_array {
                push_array_table(&mut root, &parsed)?;
                section = parsed;
                array_section = true;
            } else {
                section = parsed;
                array_section = false;
            }
            index += 1;
            continue;
        }

        let assignment = find_assignment(line)
            .ok_or_else(|| anyhow!("expected 'key = value' at line {}", index + 1))?;
        let key = line[..assignment].trim();
        let mut value_text = line[assignment + 1..].trim().to_string();
        while !value_complete(&value_text) {
            index += 1;
            if index >= lines.len() {
                bail!("unterminated value at line {}", index);
            }
            value_text.push(' ');
            value_text.push_str(strip_comment(lines[index]).trim());
        }

        let value = parse_value(&value_text)?;
        if array_section {
            insert_into_last_array_table(&mut root, &section, key, value)?;
        } else {
            insert_path(&mut root, &section, key, value)?;
        }
        index += 1;
    }

    Ok(Value::Table(root))
}

fn parse_section_header(line: &str) -> Result<(Vec<String>, bool)> {
    let line = line.trim();
    let is_array = line.starts_with("[[");
    let inner = if is_array {
        line.strip_prefix("[[")
            .and_then(|value| value.strip_suffix("]]"))
    } else {
        line.strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
    }
    .ok_or_else(|| anyhow!("invalid section header `{line}`"))?;
    Ok((split_dotted(inner)?, is_array))
}

fn insert_path(root: &mut Table, section: &[String], key: &str, value: Value) -> Result<()> {
    let mut current = root;
    for part in section {
        let entry = current
            .entry(part.clone())
            .or_insert_with(|| Value::Table(Table::new()));
        current = entry
            .as_table_mut()
            .ok_or_else(|| anyhow!("`{part}` is not a table"))?;
    }

    let keys = split_dotted(key)?;
    for part in &keys[..keys.len() - 1] {
        let entry = current
            .entry(part.clone())
            .or_insert_with(|| Value::Table(Table::new()));
        current = entry
            .as_table_mut()
            .ok_or_else(|| anyhow!("`{part}` is not a table"))?;
    }
    let last = keys.last().expect("split_dotted never returns empty");
    if current.contains_key(last) {
        bail!("duplicate key `{last}`");
    }
    current.insert(last.clone(), value);
    Ok(())
}

fn push_array_table(root: &mut Table, section: &[String]) -> Result<()> {
    let (last, parents) = section
        .split_last()
        .ok_or_else(|| anyhow!("empty array table section"))?;
    let mut current = root;
    for part in parents {
        let entry = current
            .entry(part.clone())
            .or_insert_with(|| Value::Table(Table::new()));
        current = entry
            .as_table_mut()
            .ok_or_else(|| anyhow!("`{part}` is not a table"))?;
    }
    let entry = current
        .entry(last.clone())
        .or_insert_with(|| Value::Array(Vec::new()));
    match entry {
        Value::Array(values) => values.push(Value::Table(Table::new())),
        _ => bail!("`{last}` is not an array of tables"),
    }
    Ok(())
}

fn insert_into_last_array_table(
    root: &mut Table,
    section: &[String],
    key: &str,
    value: Value,
) -> Result<()> {
    let (last, parents) = section
        .split_last()
        .ok_or_else(|| anyhow!("empty array table section"))?;
    let mut current = root;
    for part in parents {
        let entry = current
            .entry(part.clone())
            .or_insert_with(|| Value::Table(Table::new()));
        current = entry
            .as_table_mut()
            .ok_or_else(|| anyhow!("`{part}` is not a table"))?;
    }
    let values = current
        .get_mut(last)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("`{last}` is not an array of tables"))?;
    let table = values
        .last_mut()
        .and_then(Value::as_table_mut)
        .ok_or_else(|| anyhow!("`{last}` has no table"))?;
    insert_path(table, &[], key, value)
}

fn split_dotted(input: &str) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    for part in split_top_level(input, '.') {
        let part = part.trim();
        if part.is_empty() {
            bail!("empty key segment in `{input}`");
        }
        parts.push(unquote(part)?);
    }
    if parts.is_empty() {
        bail!("empty key in `{input}`");
    }
    Ok(parts)
}

fn split_top_level(input: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escape = false;
    let mut depth = 0i32;

    for character in input.chars() {
        if let Some(active_quote) = quote {
            current.push(character);
            if escape {
                escape = false;
            } else if character == '\\' && active_quote == '"' {
                escape = true;
            } else if character == active_quote {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => {
                quote = Some(character);
                current.push(character);
            }
            '[' | '{' => {
                depth += 1;
                current.push(character);
            }
            ']' | '}' => {
                depth -= 1;
                current.push(character);
            }
            _ if character == separator && depth == 0 => {
                parts.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(character),
        }
    }
    if !current.trim().is_empty() || !parts.is_empty() {
        parts.push(current.trim().to_string());
    }
    parts
}

fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (index, character) in line.char_indices() {
        if let Some(active_quote) = quote {
            if escape {
                escape = false;
            } else if character == '\\' && active_quote == '"' {
                escape = true;
            } else if character == active_quote {
                quote = None;
            }
        } else if character == '"' || character == '\'' {
            quote = Some(character);
        } else if character == '#' {
            return &line[..index];
        }
    }
    line
}

fn value_complete(text: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut escape = false;
    let mut depth = 0i32;
    for character in text.chars() {
        if let Some(active_quote) = quote {
            if escape {
                escape = false;
            } else if character == '\\' && active_quote == '"' {
                escape = true;
            } else if character == active_quote {
                quote = None;
            }
        } else {
            match character {
                '"' | '\'' => quote = Some(character),
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                _ => {}
            }
        }
    }
    quote.is_none() && depth <= 0
}

fn find_assignment(text: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut escape = false;
    let mut depth = 0i32;
    for (index, character) in text.char_indices() {
        if let Some(active_quote) = quote {
            if escape {
                escape = false;
            } else if character == '\\' && active_quote == '"' {
                escape = true;
            } else if character == active_quote {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            '=' if depth == 0 => return Some(index),
            _ => {}
        }
    }
    None
}

fn parse_value(text: &str) -> Result<Value> {
    let text = text.trim();
    if text.is_empty() {
        bail!("empty value");
    }
    if text.starts_with('"') || text.starts_with('\'') {
        return Ok(Value::String(parse_string(text)?));
    }
    if text.starts_with('[') {
        let inner = text
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .ok_or_else(|| anyhow!("invalid array `{text}`"))?;
        let mut values = Vec::new();
        for part in split_top_level(inner, ',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            values.push(parse_value(part)?);
        }
        return Ok(Value::Array(values));
    }
    if text.starts_with('{') {
        let inner = text
            .strip_prefix('{')
            .and_then(|value| value.strip_suffix('}'))
            .ok_or_else(|| anyhow!("invalid inline table `{text}`"))?;
        let mut table = Table::new();
        for part in split_top_level(inner, ',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let assignment = find_assignment(part)
                .ok_or_else(|| anyhow!("expected 'key = value' in `{text}`"))?;
            let key = part[..assignment].trim();
            let value = parse_value(part[assignment + 1..].trim())?;
            insert_path(&mut table, &[], key, value)?;
        }
        return Ok(Value::Table(table));
    }
    if text == "true" {
        return Ok(Value::Boolean(true));
    }
    if text == "false" {
        return Ok(Value::Boolean(false));
    }
    if let Ok(number) = text.parse::<i64>() {
        return Ok(Value::Integer(number));
    }
    bail!("unsupported TOML value `{text}`")
}

fn parse_string(text: &str) -> Result<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 2 {
        bail!("invalid string `{text}`");
    }
    let quote = bytes[0];
    if bytes[bytes.len() - 1] != quote {
        bail!("unterminated string `{text}`");
    }
    let inner = &text[1..text.len() - 1];
    if quote == b'\'' {
        return Ok(inner.to_string());
    }

    let mut result = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            result.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some('r') => result.push('\r'),
            Some('"') => result.push('"'),
            Some('\\') => result.push('\\'),
            Some('u') => {
                let mut code = 0u32;
                for _ in 0..4 {
                    let digit = characters
                        .next()
                        .and_then(|value| value.to_digit(16))
                        .ok_or_else(|| anyhow!("invalid unicode escape in `{text}`"))?;
                    code = code * 16 + digit;
                }
                result.push(
                    char::from_u32(code)
                        .ok_or_else(|| anyhow!("invalid unicode escape in `{text}`"))?,
                );
            }
            Some(other) => result.push(other),
            None => bail!("unterminated escape in `{text}`"),
        }
    }
    Ok(result)
}

fn unquote(text: &str) -> Result<String> {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return parse_string(text);
        }
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_package_and_dependencies() {
        let manifest = r#"
# demo
[package]
name = "demo"
version = "0.1.0"
edition = "2021"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
anyhow = "1"
"#;
        let value = from_str(manifest).unwrap();
        let package = value.get("package").and_then(Value::as_table).unwrap();
        assert_eq!(package.get("name").and_then(Value::as_str), Some("demo"));
        let dependencies = value.get("dependencies").and_then(Value::as_table).unwrap();
        assert_eq!(dependencies.len(), 2);
        assert_eq!(
            dependencies.get("anyhow").and_then(Value::as_str),
            Some("1")
        );
        let serde = dependencies.get("serde").and_then(Value::as_table).unwrap();
        assert_eq!(serde.get("version").and_then(Value::as_str), Some("1.0"));
        let features = serde.get("features").and_then(Value::as_array).unwrap();
        assert_eq!(features[0].as_str(), Some("derive"));
    }

    #[test]
    fn parses_multiline_inline_tables() {
        let manifest = "\
[dependencies]
serde = {
  version = \"1.0\",
  features = [\"derive\", \"rc\"],
}
";
        let value = from_str(manifest).unwrap();
        let serde = value
            .get("dependencies")
            .and_then(|dependencies| dependencies.get("serde"))
            .and_then(Value::as_table)
            .unwrap();
        assert_eq!(serde.get("version").and_then(Value::as_str), Some("1.0"));
        assert_eq!(
            serde
                .get("features")
                .and_then(Value::as_array)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn parses_dependency_subtables_and_dotted_keys() {
        let manifest = "\
[package]
name = \"demo\"
edition.workspace = true

[dependencies.serde]
version = \"1\"
default-features = false
";
        let value = from_str(manifest).unwrap();
        let package = value.get("package").and_then(Value::as_table).unwrap();
        assert_eq!(
            package
                .get("edition")
                .and_then(|edition| edition.get("workspace"))
                .and_then(Value::as_bool),
            Some(true)
        );
        let serde = value
            .get("dependencies")
            .and_then(|dependencies| dependencies.get("serde"))
            .and_then(Value::as_table)
            .unwrap();
        assert_eq!(serde.get("version").and_then(Value::as_str), Some("1"));
        assert_eq!(
            serde.get("default-features").and_then(Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn parses_array_tables_and_ignores_other_sections() {
        let manifest = "\
[[bin]]
name = \"tool\"
sources = [\"src/bin/tool.rs\"]

[[bin]]
name = \"other\"
sources = [\"src/bin/other.rs\"]

[target.'cfg(unix)'.dependencies]
libc = \"0.2\"
";
        let value = from_str(manifest).unwrap();
        let bins = value.get("bin").and_then(Value::as_array).unwrap();
        assert_eq!(bins.len(), 2);
        assert_eq!(bins[0].get("name").and_then(Value::as_str), Some("tool"));
        assert_eq!(bins[1].get("name").and_then(Value::as_str), Some("other"));
        assert!(value.get("dependencies").is_none());
    }

    #[test]
    fn rejects_invalid_manifests() {
        assert!(from_str("[package\nname = \"demo\"\n").is_err());
        assert!(from_str("[package]\nname \"demo\"\n").is_err());
        assert!(from_str("[package]\nname = \n").is_err());
    }
}
