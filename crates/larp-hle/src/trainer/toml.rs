//! The part of TOML the trainer's spec is written in: `key = value` lines,
//! `[table]` and `[[array.of.tables]]` headers (one name, no dots), `#`
//! comments, and as values basic and literal strings, integers (decimal,
//! `0x` hex, `_` between digits), floats, booleans, arrays and inline
//! tables. Arrays and inline tables may run over several lines (TOML 1.1
//! allows that of inline tables; 1.0 does not).
//!
//! shortcut: no dotted keys, dates, multi-line strings or table
//! redefinition checks: the spec needs none of them.

/// A value, its tables' keys in the order written.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Array(Vec<Value>),
    Table(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Table(t) => t.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// An integer or a float, as a float.
    pub fn as_num(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    /// The tables of an array of tables (none for another value).
    pub fn tables(&self) -> impl Iterator<Item = &Value> {
        self.as_array().unwrap_or(&[]).iter().filter(|v| matches!(v, Value::Table(_)))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        let t: &[(String, Value)] = match self {
            Value::Table(t) => t,
            _ => &[],
        };
        t.iter().map(|(k, _)| k.as_str())
    }
}

/// Parses `text` into its root table; the error names the line.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut p = Parser { s: text.as_bytes(), at: 0 };
    let mut root: Vec<(String, Value)> = Vec::new();
    // Where `key = value` lines go: the root, a table, or the last table of an array.
    let mut current: Option<(String, bool)> = None;
    loop {
        p.skip_blank_lines();
        if p.at >= p.s.len() {
            break;
        }
        if p.peek() == Some(b'[') {
            let array = p.s.get(p.at + 1) == Some(&b'[');
            p.at += if array { 2 } else { 1 };
            p.spaces();
            let name = p.key()?;
            p.spaces();
            let close: &[u8] = if array { b"]]" } else { b"]" };
            if !p.s[p.at..].starts_with(close) {
                return Err(p.error("a table header ends with `]` (`]]` for an array of tables)"));
            }
            p.at += close.len();
            p.end_of_line()?;
            match root.iter_mut().find(|(k, _)| *k == name) {
                Some((_, Value::Array(a))) if array => a.push(Value::Table(Vec::new())),
                Some(_) => return Err(p.error(&format!("`{name}` is defined twice"))),
                None if array => root.push((name.clone(), Value::Array(vec![Value::Table(Vec::new())]))),
                None => root.push((name.clone(), Value::Table(Vec::new()))),
            }
            current = Some((name, array));
            continue;
        }
        let key = p.key()?;
        p.spaces();
        if p.peek() != Some(b'=') {
            return Err(p.error(&format!("`=` expected after `{key}`")));
        }
        p.at += 1;
        p.spaces();
        let value = p.value()?;
        p.end_of_line()?;
        let table = match &current {
            None => &mut root,
            Some((name, array)) => {
                let (_, v) = root.iter_mut().find(|(k, _)| k == name).expect("the header added it");
                let v = match v {
                    Value::Array(a) if *array => a.last_mut().expect("the header pushed one"),
                    v => v,
                };
                match v {
                    Value::Table(t) => t,
                    _ => return Err(p.error("not a table")),
                }
            }
        };
        if table.iter().any(|(k, _)| *k == key) {
            return Err(p.error(&format!("`{key}` is set twice")));
        }
        table.push((key, value));
    }
    Ok(Value::Table(root))
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.at).copied()
    }

    fn line(&self) -> usize {
        self.s[..self.at.min(self.s.len())].iter().filter(|&&c| c == b'\n').count() + 1
    }

    fn error(&self, what: &str) -> String {
        format!("line {}: {what}", self.line())
    }

    fn spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.at += 1;
        }
    }

    fn comment(&mut self) {
        if self.peek() == Some(b'#') {
            while !matches!(self.peek(), None | Some(b'\n')) {
                self.at += 1;
            }
        }
    }

    /// Spaces, comments and line ends, as between an array's items.
    fn skip_blank_lines(&mut self) {
        loop {
            self.spaces();
            self.comment();
            match self.peek() {
                Some(b'\n' | b'\r') => self.at += 1,
                _ => return,
            }
        }
    }

    fn end_of_line(&mut self) -> Result<(), String> {
        self.spaces();
        self.comment();
        match self.peek() {
            None => Ok(()),
            Some(b'\r') if self.s.get(self.at + 1) == Some(&b'\n') => {
                self.at += 2;
                Ok(())
            }
            Some(b'\n') => {
                self.at += 1;
                Ok(())
            }
            Some(c) => Err(self.error(&format!("unexpected `{}` after the value", c as char))),
        }
    }

    fn key(&mut self) -> Result<String, String> {
        if matches!(self.peek(), Some(b'"' | b'\'')) {
            return self.string();
        }
        let from = self.at;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
            self.at += 1;
        }
        if from == self.at {
            return Err(self.error("a key expected"));
        }
        if self.peek() == Some(b'.') {
            return Err(self.error("dotted keys are not supported"));
        }
        Ok(String::from_utf8_lossy(&self.s[from..self.at]).into_owned())
    }

    fn value(&mut self) -> Result<Value, String> {
        match self.peek() {
            Some(b'"' | b'\'') => self.string().map(Value::Str),
            Some(b'[') => self.array(),
            Some(b'{') => self.inline_table(),
            Some(b't') if self.s[self.at..].starts_with(b"true") => {
                self.at += 4;
                Ok(Value::Bool(true))
            }
            Some(b'f') if self.s[self.at..].starts_with(b"false") => {
                self.at += 5;
                Ok(Value::Bool(false))
            }
            Some(c) if c.is_ascii_digit() || c == b'-' || c == b'+' => self.number(),
            _ => Err(self.error("a value expected")),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        let quote = self.peek().expect("the caller saw a quote");
        self.at += 1;
        let mut out = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error("a string is not closed"));
            };
            self.at += 1;
            match c {
                b'\n' => return Err(self.error("a string is not closed on its line")),
                _ if c == quote => break,
                b'\\' if quote == b'"' => {
                    let Some(e) = self.peek() else {
                        return Err(self.error("a string is not closed"));
                    };
                    self.at += 1;
                    match e {
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'u' => {
                            let hex = self.s.get(self.at..self.at + 4).ok_or_else(|| self.error("`\\u` takes four hex digits"))?;
                            let code = u32::from_str_radix(&String::from_utf8_lossy(hex), 16).map_err(|_| self.error("`\\u` takes four hex digits"))?;
                            let ch = char::from_u32(code).ok_or_else(|| self.error("not a character"))?;
                            let mut buf = [0; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                            self.at += 4;
                        }
                        _ => return Err(self.error(&format!("unknown escape `\\{}`", e as char))),
                    }
                }
                _ => out.push(c),
            }
        }
        String::from_utf8(out).map_err(|_| self.error("a string is not UTF-8"))
    }

    fn number(&mut self) -> Result<Value, String> {
        let from = self.at;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'+' | b'.' | b'_')) {
            self.at += 1;
        }
        let text: String = String::from_utf8_lossy(&self.s[from..self.at]).replace('_', "");
        let (negative, digits) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, &text[..]),
        };
        let int = if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
            u64::from_str_radix(hex, 16).ok().map(|v| v as i64)
        } else if !digits.contains(['.', 'e', 'E']) {
            digits.parse::<u64>().ok().map(|v| v as i64)
        } else {
            None
        };
        if let Some(v) = int {
            return Ok(Value::Int(if negative { v.wrapping_neg() } else { v }));
        }
        match text.parse::<f64>() {
            Ok(f) => Ok(Value::Float(f)),
            Err(_) => Err(self.error(&format!("`{text}` is not a number"))),
        }
    }

    fn array(&mut self) -> Result<Value, String> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.skip_blank_lines();
            if self.peek() == Some(b']') {
                self.at += 1;
                return Ok(Value::Array(items));
            }
            items.push(self.value()?);
            self.skip_blank_lines();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b']') => {}
                _ => return Err(self.error("`,` or `]` expected in an array")),
            }
        }
    }

    fn inline_table(&mut self) -> Result<Value, String> {
        self.at += 1;
        let mut items: Vec<(String, Value)> = Vec::new();
        loop {
            self.skip_blank_lines();
            if self.peek() == Some(b'}') {
                self.at += 1;
                return Ok(Value::Table(items));
            }
            let key = self.key()?;
            self.spaces();
            if self.peek() != Some(b'=') {
                return Err(self.error(&format!("`=` expected after `{key}`")));
            }
            self.at += 1;
            self.spaces();
            let value = self.value()?;
            if items.iter().any(|(k, _)| *k == key) {
                return Err(self.error(&format!("`{key}` is set twice")));
            }
            items.push((key, value));
            self.skip_blank_lines();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {}
                _ => return Err(self.error("`,` or `}` expected in an inline table")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Value, parse};

    #[test]
    fn values_tables_and_arrays_of_tables_parse() {
        let text = "build = \"abc\" # the hash\n\n[trainer]\nkey = 'F4'\n\n[[action]]\nid = \"a\"\nrva = 0x1AB_9B20\nargs = [1, -2, 1.5, { type = \"f32\", from = \"slider\" },\n  \"text\"]\non = true\n\n[[action]]\nid = \"b\"\n";
        let root = parse(text).unwrap();
        assert_eq!(root.get("build").and_then(Value::as_str), Some("abc"));
        assert_eq!(root.get("trainer").and_then(|t| t.get("key")).and_then(Value::as_str), Some("F4"));
        let actions: Vec<&Value> = root.get("action").unwrap().tables().collect();
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].get("rva").and_then(Value::as_int), Some(0x1AB_9B20));
        let args = actions[0].get("args").and_then(Value::as_array).unwrap();
        assert_eq!(args[1], Value::Int(-2));
        assert_eq!(args[2], Value::Float(1.5));
        assert_eq!(args[3].get("from").and_then(Value::as_str), Some("slider"));
        assert_eq!(args[4], Value::Str("text".into()));
        assert_eq!(actions[0].get("on").and_then(Value::as_bool), Some(true));
        assert_eq!(actions[1].get("id").and_then(Value::as_str), Some("b"));
    }

    #[test]
    fn crlf_escapes_and_multiline_inline_tables_parse() {
        let text = "a = \"x\\\"y\\u0041\"\r\nb = {\r\n  c = 1,\r\n  d = [2, 3],\r\n}\r\n";
        let root = parse(text).unwrap();
        assert_eq!(root.get("a").and_then(Value::as_str), Some("x\"yA"));
        assert_eq!(root.get("b").and_then(|b| b.get("d")).and_then(Value::as_array).map(<[Value]>::len), Some(2));
    }

    #[test]
    fn errors_name_their_line() {
        assert!(parse("a = 1\nb = \n").unwrap_err().starts_with("line 2"));
        assert!(parse("a = 1\na = 2\n").unwrap_err().contains("twice"));
        assert!(parse("a.b = 1\n").unwrap_err().contains("dotted"));
        assert!(parse("[x]\n[x]\n").unwrap_err().contains("twice"));
        assert!(parse("a = [1, 2\n").is_err());
    }
}
