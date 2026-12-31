//! Redact free-form logs and error strings as well as JSON printed by workers.
//! Limit recursion and work on malformed fragments. In particular, never start
//! a new pattern match at every possible suffix of a long token.
use super::{Redaction, normalized};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i-u:^["']?([a-z0-9_][a-z0-9_.-]*(?:(?:\s*\?\.)?\s*\[\s*["']?[a-z0-9_][a-z0-9_.-]*["']?\s*\])*)["']?\s*[:=]\s*)"#
).unwrap()
});
static PEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^-----BEGIN ([A-Z0-9][A-Z0-9 ]*)-----").unwrap());
static KEY_PART: LazyLock<Regex> = LazyLock::new(|| Regex::new("[a-zA-Z0-9_-]+").unwrap());

fn newline(s: &str) -> usize {
    s.find(['\r', '\n']).unwrap_or(s.len())
}
fn opaque_end(s: &str) -> usize {
    let mut end = newline(s);
    while end < s.len() {
        let next = end + if s[end..].starts_with("\r\n") { 2 } else { 1 };
        if !s[next..].starts_with([' ', '\t']) {
            break;
        }
        end = next + newline(&s[next..]);
    }
    end
}

fn wrapper_end(s: &str) -> Option<usize> {
    let mut stack = vec![];
    let mut quote = None;
    let mut escaped = false;
    for (i, b) in s.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if q == b {
                quote = None
            }
        } else {
            match b {
                b'"' | b'\'' | b'\x60' => quote = Some(b),
                b'[' => stack.push(b']'),
                b'(' => stack.push(b')'),
                b'{' => stack.push(b'}'),
                b']' | b')' | b'}' if stack.pop() != Some(b) => return Some(s.len()),
                _ => {}
            }
        }
        if quote.is_none() && stack.is_empty() {
            return Some(i + 1);
        }
    }
    None
}

fn value_end(s: &str, opaque: bool) -> usize {
    if opaque {
        return opaque_end(s);
    }
    if s.starts_with(['"', '\'', '\x60', '[', '(', '{']) {
        return wrapper_end(s).unwrap_or(s.len());
    }
    if let Some(c) = PEM.captures(s) {
        let footer = format!("-----END {}-----", &c[1]);
        return s.find(&footer).map_or(s.len(), |i| i + footer.len());
    }
    let line = &s[..newline(s)];
    let scheme = line.split_ascii_whitespace().next().unwrap_or_default();
    if scheme.eq_ignore_ascii_case("Digest") || scheme.eq_ignore_ascii_case("AWS4-HMAC-SHA256") {
        return line.len();
    }
    if scheme.eq_ignore_ascii_case("Basic") || scheme.eq_ignore_ascii_case("Bearer") {
        let rest = line[scheme.len()..].trim_start();
        if rest.starts_with(['"', '\'', '\x60']) {
            return line.len() - rest.len() + wrapper_end(rest).unwrap_or(rest.len());
        }
    }
    let mut at = 0;
    while let Some(space) = line[at..].find(char::is_whitespace) {
        let end = at + space;
        let next = line[end..].trim_start();
        if ASSIGNMENT.is_match(next) {
            return end;
        }
        at = line.len() - next.len();
    }
    line.len()
}

impl Redaction<'_> {
    fn redact_assignment(&self, key: &str, rest: &str) -> Option<usize> {
        let mut sensitive = self.keys.contains(&normalized(key));
        let mut opaque = false;
        for part in KEY_PART.find_iter(key) {
            let k = normalized(part.as_str());
            sensitive |= self.keys.contains(&k);
            opaque |= matches!(
                k.as_str(),
                "authorization" | "proxyauthorization" | "cookie" | "setcookie"
            );
        }
        sensitive.then(|| value_end(rest, opaque))
    }

    pub(super) fn text(&self, text: &str, path: &mut Vec<String>, depth: u8) -> String {
        if !text.contains([':', '=', '"', '[', '{']) {
            return text.into();
        }
        if depth >= 5 && text.trim_start().starts_with(['"', '[', '{']) {
            return self.replacement.into();
        }
        let mut budget = text.len().saturating_mul(4);
        let last_end = text.rfind(['}', ']', '"']);
        let mut result = String::new();
        let mut from = 0;
        let mut at = 0;
        while at < text.len() {
            let s = &text[at..];
            let first = s.as_bytes()[0];
            if first.is_ascii_alphanumeric() || matches!(first, b'_' | b'"' | b'\'') {
                if let Some(c) = ASSIGNMENT.captures(s) {
                    let head = c[0].len();
                    if let Some(skip) = self.redact_assignment(&c[1], &s[head..]) {
                        result.push_str(&text[from..at + head]);
                        result.push_str(self.replacement);
                        from = at + head + skip;
                        at = from;
                    } else {
                        at += head;
                    }
                    continue;
                }
                if first != b'"' && first != b'\'' {
                    at += s
                        .bytes()
                        .take_while(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
                        })
                        .count();
                    continue;
                }
            }
            if matches!(first, b'{' | b'[' | b'"') && last_end.is_some_and(|i| at < i) {
                // Only attempt complete values. Incomplete JSON may still have
                // quoted keys, so keep scanning inside it when decoding fails.
                let mut stream = serde_json::Deserializer::from_str(s).into_iter::<Value>();
                match stream.next() {
                    Some(Ok(mut parsed)) => {
                        let size = stream.byte_offset();
                        if first == b'"'
                            && let Some(key) = parsed.as_str()
                        {
                            let rest = s[size..].trim_start();
                            if let Some(after) = rest.strip_prefix([':', '=']) {
                                let value = after.trim_start();
                                if let Some(skip) = self.redact_assignment(key, value) {
                                    let head = text.len() - value.len();
                                    result.push_str(&text[from..head]);
                                    result.push_str(self.replacement);
                                    from = head + skip;
                                    at = from;
                                    continue;
                                }
                            }
                        }
                        if depth >= 5 {
                            result.push_str(&text[from..at]);
                            result.push_str(self.replacement);
                            from = at + size;
                        } else {
                            let original = parsed.clone();
                            self.redact(&mut parsed, path, depth + 1);
                            if parsed != original {
                                result.push_str(&text[from..at]);
                                result.push_str(&parsed.to_string());
                                from = at + size;
                            }
                        }
                        at += size;
                        continue;
                    }
                    Some(Err(err)) => {
                        let cost = if err.line() == 1 {
                            err.column()
                        } else {
                            s.len()
                        };
                        let Some(left) = budget.checked_sub(cost) else {
                            return self.replacement.into();
                        };
                        budget = left;
                        if first == b'"' && err.is_eof() {
                            // An unterminated quoted value may still contain a
                            // sensitive key. Skip repeated parse attempts.
                            if s.contains("\\\"") {
                                return self.replacement.into();
                            }
                        }
                    }
                    None => {}
                }
            }
            at += s.chars().next().unwrap().len_utf8();
        }
        if from == 0 {
            return text.into();
        }
        result.push_str(&text[from..]);
        result
    }
}
