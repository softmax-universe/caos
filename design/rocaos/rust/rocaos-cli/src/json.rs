//! A small JSON reader for the lease file and the `POST /ref` body, on `std` alone.

use std::{collections::BTreeMap, str::Chars};

/// Nesting limit, so that hostile input cannot exhaust the stack.
const MAX_DEPTH: usize = 32;

#[derive(Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// Kept as written: ids are `u64`, which `f64` cannot hold.
    Number(String),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

impl Json {
    pub fn parse(text: &str) -> Option<Json> {
        let mut p = Parser { rest: text.chars() };
        let value = p.value(0)?;
        p.peek().is_none().then_some(value)
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn u64(&self) -> Option<u64> {
        match self {
            Json::Number(n) => n.parse().ok(),
            _ => None,
        }
    }

    pub fn array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(items) => Some(items),
            _ => None,
        }
    }
}

/// `s` as a JSON string literal.
pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c < ' ' => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

struct Parser<'a> {
    rest: Chars<'a>,
}

impl Parser<'_> {
    /// The next significant character, not consumed.
    fn peek(&mut self) -> Option<char> {
        self.rest = self.rest.as_str().trim_start_matches([' ', '\t', '\r', '\n']).chars();
        self.rest.clone().next()
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        if found {
            self.rest.next();
        }
        found
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            '"' => self.string().map(Json::String),
            '{' => {
                self.rest.next();
                let mut map = BTreeMap::new();
                while !self.eat('}') {
                    if !map.is_empty() && !self.eat(',') {
                        return None;
                    }
                    self.peek()?;
                    let key = self.string()?;
                    if !self.eat(':') || map.insert(key, self.value(depth + 1)?).is_some() {
                        return None;
                    }
                }
                Some(Json::Object(map))
            }
            '[' => {
                self.rest.next();
                let mut items = Vec::new();
                while !self.eat(']') {
                    if !items.is_empty() && !self.eat(',') {
                        return None;
                    }
                    items.push(self.value(depth + 1)?);
                }
                Some(Json::Array(items))
            }
            _ => {
                let text = self.rest.as_str();
                let end = text
                    .find(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c)))
                    .unwrap_or(text.len());
                let word = &text[..end];
                self.rest = text[end..].chars();
                match word {
                    "null" => Some(Json::Null),
                    "true" => Some(Json::Bool(true)),
                    "false" => Some(Json::Bool(false)),
                    _ => {
                        let unsigned = word.strip_prefix('-').unwrap_or(word);
                        let integer = unsigned.split(['.', 'e', 'E']).next()?;
                        let valid = !integer.is_empty()
                            && integer.bytes().all(|b| b.is_ascii_digit())
                            && (integer.len() == 1 || !integer.starts_with('0'))
                            && !word.ends_with('.')
                            && !word.contains(".e")
                            && !word.contains(".E");
                        (valid && word.parse::<f64>().is_ok()).then(|| Json::Number(word.into()))
                    }
                }
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.rest.next()? != '"' {
            return None;
        }
        let mut out = String::new();
        loop {
            match self.rest.next()? {
                '"' => return Some(out),
                '\\' => out.push(match self.rest.next()? {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'u' => {
                        let hex = self.rest.as_str().get(..4)?;
                        let code = u32::from_str_radix(hex, 16).ok()?;
                        self.rest = self.rest.as_str()[4..].chars();
                        char::from_u32(code)?
                    }
                    c @ ('"' | '\\' | '/') => c,
                    _ => return None,
                }),
                c if c < ' ' => return None,
                c => out.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_refuses() {
        let v = Json::parse(r#" {"a":[18446744073709551615,"x\ny\u0041",null,true]} "#).unwrap();
        let a = v.get("a").and_then(Json::array).unwrap();
        assert_eq!(a[0].u64(), Some(u64::MAX));
        assert_eq!(a[1].str(), Some("x\nyA"));
        for bad in ["", "{", "[1,]x", "{\"a\":1,\"a\":2}", "\"\\q\"", &"[".repeat(1000)] {
            assert_eq!(Json::parse(bad), None, "{bad}");
        }
    }
}
