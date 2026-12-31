//! Keep error-group links compatible with API/src/failures.ts across deploys.
//! Inputs have already passed through the dashboard privacy policy.
use super::*;
use regex::{Captures, Regex};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

macro_rules! pattern {
    ($name:ident,$source:literal) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($source).expect("constant expression"));
    };
}

pattern!(URL, r#"(?i)\bhttps?://[^\s'"<>)]+"#);
pattern!(EMAIL, r"(?-u:[\w.+-]+@[\w-]+(?:\.[\w-]+)+)");
pattern!(UUID, r"(?i)\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b");
pattern!(
    TIME,
    r"\b[0-9]{4}-[0-9]{2}-[0-9]{2}(?:[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:\.[0-9]+)?)?(?:Z|[+-][0-9]{2}:?[0-9]{2})?)?\b"
);
pattern!(
    QUOTED,
    r#""(?:[^"\\\n]|\\.){0,200}"|'(?:[^'\\\n]|\\.){0,200}'|`(?:[^`\\\n]|\\.){0,200}`"#
);
pattern!(CODE, r"^[A-Za-z_$][A-Za-z_$.-]{0,40}$");
pattern!(HEX, r"(?i)\b[0-9a-f]{8,}\b");
pattern!(SIZE, r"\b[0-9]+(?:x[0-9]+)+\b");
pattern!(NUM, r"[0-9]+(?:\.[0-9]+)?");
pattern!(
    TYPE,
    r"^\s*((?:[A-Za-z_$][A-Za-z_0-9$]*)?(?:Error|Exception))\b(?:\s*\[[^\]]*\])?\s*:\s*"
);
pattern!(FRAME, r"^\s*at\s+(?:(.+?)\s+\()?(.+?):[0-9]+:[0-9]+\)?\s*$");
pattern!(ALIAS, r"\s+\[as [^\]]+\]$");

fn mask(line: &str) -> String {
    let line = URL.replace_all(line, "‹url›");
    let line = EMAIL.replace_all(&line, "‹email›");
    let line = UUID.replace_all(&line, "‹id›");
    let line = TIME.replace_all(&line, "‹time›");
    let line = QUOTED.replace_all(&line, |m: &Captures<'_>| {
        let s = &m[0];
        if CODE.is_match(&s[1..s.len() - 1]) {
            s.to_owned()
        } else {
            "‹str›".into()
        }
    });
    let line = HEX.replace_all(&line, |m: &Captures<'_>| {
        if m[0].bytes().any(|b| b.is_ascii_digit()) {
            "‹id›".to_owned()
        } else {
            m[0].to_owned()
        }
    });
    let line = SIZE.replace_all(&line, "‹size›");
    let text = NUM.replace_all(&line, |m: &Captures<'_>| {
        let span = m.get(0).unwrap();
        let before = line[..span.start()].chars().next_back();
        let after = line.as_bytes().get(span.end());
        let protected = before
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '‹'))
            || after.is_some_and(|c| *c == b'.' || c.is_ascii_digit());
        if protected
            || (m[0].len() == 3 && m[0].parse::<u16>().is_ok_and(|n| (100..600).contains(&n)))
        {
            m[0].to_owned()
        } else {
            "‹num›".into()
        }
    });
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut length = 0;
    text.chars()
        .take_while(|ch| {
            length += ch.len_utf16();
            length <= 300
        })
        .collect()
}

fn frame(stack: &str) -> Option<(String, String)> {
    for line in stack.lines().skip(1) {
        let Some(m) = FRAME.captures(line) else {
            continue;
        };
        let file = m[2].strip_prefix("file://").unwrap_or(&m[2]);
        if file.contains("node_modules")
            || file.starts_with("node:")
            || file.starts_with("internal/")
            || matches!(file, "<anonymous>" | "native")
        {
            continue;
        }
        let function = m.get(1).map_or("", |f| f.as_str());
        let function = ALIAS.replace(function.strip_prefix("async ").unwrap_or(function), "");
        let function = function.trim();
        let parts: Vec<_> = file.split(['/', '\\']).collect();
        let short = parts[parts.len().saturating_sub(3)..].join("/");
        let label = if matches!(function, "" | "<anonymous>") {
            short
        } else {
            format!("{short} › {function}")
        };
        return Some((format!("{file}#{function}"), label));
    }
    None
}

pub(super) fn signature(job: &Value) -> Option<Value> {
    let reason = job["failedReason"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .and_then(|m| m.lines().next());
    let stacks = job["stacktrace"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .rev();
    let stack = reason
        .and_then(|m| {
            stacks
                .clone()
                .find(|s| s.lines().next().is_some_and(|head| head.contains(m)))
        })
        .or_else(|| stacks.clone().next());
    let head = stack.and_then(|s| s.lines().next());
    let message = reason.or(head)?;
    let kind = head
        .into_iter()
        .chain(reason)
        .find_map(|line| TYPE.captures(line)?.get(1).map(|m| m.as_str()));
    let message = mask(&TYPE.replace(message, ""));
    let (key, label) = stack.and_then(frame).unzip();
    let text = format!(
        "{}\0{message}\0{}",
        kind.unwrap_or_default(),
        key.unwrap_or_default()
    );
    let hash = Sha256::digest(text);
    let fingerprint = format!("{hash:x}");
    Some(json!({"type":kind,"message":message,"frame":label,"fingerprint":&fingerprint[..16]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mask_matches_the_browser_error_groups() {
        for (line, expected) in [
            (
                "Order 48213 not found for user 9f8e7d6c5b4a39281706f5e4",
                "Order ‹num› not found for user ‹id›",
            ),
            (
                "Too many requests for ada@example.com, retry after 30s",
                "Too many requests for ‹email›, retry after ‹num›s",
            ),
            (
                "Job 3f2c9a1e-8b7d-4c6e-9a5f-1d2e3f4a5b6c timed out after 30000ms",
                "Job ‹id› timed out after ‹num›ms",
            ),
            (
                "GET https://api.example.com/v1/orders/42?expand=all failed",
                "GET ‹url› failed",
            ),
            (
                "Scheduled for 2026-09-28T14:03:11.402Z",
                "Scheduled for ‹time›",
            ),
            (
                "Image dimensions exceed maximum (8192x8192)",
                "Image dimensions exceed maximum (‹size›)",
            ),
            (
                "503 Invalid 'email' or 'abc-123'",
                "503 Invalid 'email' or ‹str›",
            ),
        ] {
            assert_eq!(mask(line), expected);
        }
    }

    #[test]
    fn pick_the_newest_matching_attempt_and_skip_vendor_frames() {
        let job = json!({"failedReason":"Mailbox 8812 is full","stacktrace":[
            "SmtpError: Mailbox 8812 is full\n at old (/a/b.ts:1:1)",
            "SmtpError: Mailbox 8812 is full\n at SMTPConnection._send (/app/node_modules/nodemailer/lib/smtp.js:12:5)\n at async sendMail (/app/src/mailer/smtp.ts:42:13)",
            "Error: different failure\n at wrong (/a/c.ts:1:1)"
        ]});
        let s = signature(&job).unwrap();
        assert_eq!(s["type"], "SmtpError");
        assert_eq!(s["message"], "Mailbox ‹num› is full");
        assert_eq!(s["frame"], "src/mailer/smtp.ts › sendMail");
        assert_eq!(s["fingerprint"].as_str().unwrap().len(), 16);
    }
}
