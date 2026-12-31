//! The same visibility, action and disclosure policy applies to every procedure.
//! Hiding identifiers also disables actions that would send them back to Redis.
use crate::{Dashboard, Entry, Error, Result};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{collections::HashSet, sync::LazyLock};

mod text;

pub(crate) const ACTIONS: [&str; 20] = [
    "queue.pause",
    "queue.resume",
    "queue.empty",
    "queue.clean",
    "queue.setConcurrency",
    "queue.setRateLimit",
    "queue.clearRateLimit",
    "job.add",
    "job.retry",
    "job.promote",
    "job.discard",
    "job.rerun",
    "job.remove",
    "job.update",
    "job.changeDelay",
    "job.changePriority",
    "job.removeDeduplication",
    "scheduler.add",
    "scheduler.update",
    "scheduler.remove",
];

const SENSITIVE: [&str; 17] = [
    "accesstoken",
    "apikey",
    "authorization",
    "clientsecret",
    "cookie",
    "creditcard",
    "password",
    "privatekey",
    "proxyauthorization",
    "refreshtoken",
    "secret",
    "session",
    "sessionid",
    "setcookie",
    "ssn",
    "token",
    "xapikey",
];

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn normalized(key: &str) -> String {
    key.to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

// Only '*' has special meaning. Anchor both ends, including a trailing literal
// that also occurs earlier in the name.
fn matches_queue(name: &str, pattern: &str) -> bool {
    let Some((first, rest)) = pattern.split_once('*') else {
        return name == pattern;
    };
    let Some(name) = name.strip_prefix(first) else {
        return false;
    };
    let mut pieces = rest.rsplitn(2, '*');
    let last = pieces.next().unwrap_or_default();
    let Some(mut name) = name.strip_suffix(last) else {
        return false;
    };
    let is_break = |c| matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}');
    if let Some(interior) = pieces.next() {
        for part in interior.split('*') {
            let Some((before, after)) = name.split_once(part) else {
                return false;
            };
            if before.contains(is_break) {
                return false;
            }
            name = after;
        }
    }
    !name.contains(is_break)
}

struct Policy<'a> {
    mode: &'a str,
    denied: HashSet<&'a str>,
}

impl<'a> Policy<'a> {
    fn access(name: &str, access: &'a Value) -> Self {
        let mut mode = access["default"].as_str().unwrap_or("full");
        let mut denied = HashSet::new();
        for rule in access["rules"].as_array().into_iter().flatten() {
            if strings(&rule["queues"]).any(|s| matches_queue(name, s)) {
                mode = rule["mode"].as_str().unwrap_or(mode);
                denied.extend(strings(&rule["deny"]));
            }
        }
        if !matches!(mode, "hidden" | "read-only" | "full") {
            mode = "hidden"
        }
        Self { mode, denied }
    }

    fn resolve(name: &str, access: &'a Value, privacy: &Value) -> Self {
        let mut resolved = Self::access(name, access);
        if let Some(policy) = Redaction::new(privacy) {
            if policy.hidden(&["id"]) || policy.group_hidden() {
                resolved.denied.extend(
                    ACTIONS
                        .iter()
                        .copied()
                        .filter(|s| s.starts_with("job.") && *s != "job.add"),
                );
            }
            if policy.hidden(&["key"]) {
                resolved
                    .denied
                    .extend(["scheduler.update", "scheduler.remove"]);
            }
        }
        resolved
    }
    fn allows(&self, action: &str) -> bool {
        self.mode == "full" && ACTIONS.contains(&action) && !self.denied.contains(action)
    }
    fn json(&self) -> Value {
        let mut actions = json!({});
        let mut denied = vec![];
        for key in ACTIONS {
            let allowed = self.allows(key);
            actions[key] = Value::Bool(allowed);
            if !allowed {
                denied.push(key);
            }
        }
        json!({"mode":self.mode,"actions":actions,"deniedActions":denied})
    }
}

struct Redaction<'a> {
    keys: HashSet<String>,
    paths: Vec<Vec<&'a str>>,
    replacement: &'a str,
}

fn enabled(privacy: &Value) -> bool {
    privacy["redact"] == true || privacy["redact"].is_object()
}

impl<'a> Redaction<'a> {
    fn new(privacy: &'a Value) -> Option<Self> {
        if !enabled(privacy) {
            return None;
        }
        let config = &privacy["redact"];
        let mut keys: HashSet<_> = strings(&config["keys"]).map(normalized).collect();
        if config["includeDefaultKeys"] != false {
            keys.extend(SENSITIVE.iter().map(|s| s.to_string()));
        }
        let paths = strings(&config["paths"])
            .map(|p| p.split('.').filter(|s| !s.is_empty()).collect::<Vec<_>>())
            .filter(|p| !p.is_empty())
            .collect();
        Some(Self {
            keys,
            paths,
            replacement: config["replacement"].as_str().unwrap_or("[REDACTED]"),
        })
    }
    fn hidden(&self, path: &[impl AsRef<str>]) -> bool {
        let Some(key) = path.last() else { return false };
        self.keys.contains(&normalized(key.as_ref()))
            || self.paths.iter().any(|p| {
                p.len() == path.len()
                    && p.iter()
                        .zip(path)
                        .all(|(a, b)| *a == "*" || *a == b.as_ref())
            })
    }
    fn group_hidden(&self) -> bool {
        self.hidden(&["groupId"])
            || self.keys.contains("id")
            || self.paths.iter().any(|p| {
                matches!(p.as_slice(), [n, "id"] if *n == "*" || n.bytes().all(|b| b.is_ascii_digit()))
            })
    }
    fn redact(&self, v: &mut Value, path: &mut Vec<String>, depth: u8) {
        match v {
            Value::Array(list) => {
                for (i, item) in list.iter_mut().enumerate() {
                    self.child(i.to_string(), item, path, depth);
                }
            }
            Value::Object(map) => {
                for (k, item) in map.iter_mut() {
                    self.child(k.to_owned(), item, path, depth);
                }
            }
            Value::String(text) => *text = self.text(text, path, depth),
            _ => {}
        }
    }
    fn child(&self, k: String, v: &mut Value, path: &mut Vec<String>, depth: u8) {
        path.push(k);
        if self.hidden(path) {
            *v = Value::from(self.replacement)
        } else {
            self.redact(v, path, depth)
        }
        path.pop();
    }
    fn pseudonym(&self, id: &Value) -> Value {
        // The secret lives only as long as this process. Using a keyed digest
        // prevents guessing sequential job IDs from their displayed aliases.
        static KEY: LazyLock<[u8; 32]> = LazyLock::new(rand::random);
        let mut mac = Hmac::<Sha256>::new_from_slice(&*KEY).expect("valid HMAC key");
        if let Some(s) = id.as_str() {
            mac.update(s.as_bytes())
        } else {
            mac.update(id.to_string().as_bytes())
        }
        let hash = mac.finalize().into_bytes();
        let label = hash[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        Value::String(format!("{}:{label}", self.replacement))
    }
    fn job(&self, mut job: Value) -> Value {
        let hide_id = self.hidden(&["id"]);
        let hide_group = self.group_hidden();
        let hide_name = (hide_id && job.get("id") == job.get("name"))
            || (hide_group
                && job.get("groupId").is_some()
                && job.get("groupId") == job.get("name"));
        let id = job.get("id").cloned();
        let group = job.get("groupId").cloned();
        let dedup = job.get("deduplicationId").cloned();
        let mut options = vec![];
        if hide_id {
            for path in [
                "/opts/jobId",
                "/opts/repeatJobKey",
                "/opts/parent/id",
                "/opts/repeat/jobId",
                "/opts/repeat/key",
            ] {
                if let Some(raw) = job.pointer(path).filter(|v| !v.is_null()) {
                    options.push((path, self.pseudonym(raw)));
                }
            }
        }
        if hide_group {
            for path in ["/opts/group/id", "/opts/groupId"] {
                if job.pointer(path).is_some_and(|v| !v.is_null()) {
                    options.push((path, self.replacement.into()));
                }
            }
        }
        self.redact(&mut job, &mut vec![], 0);
        for (path, value) in options {
            if let Some(out) = job.pointer_mut(path) {
                *out = value
            }
        }
        if let Some(raw) = id {
            job["id"] = if hide_id { self.pseudonym(&raw) } else { raw };
        }
        if let Some(raw) = group {
            job["groupId"] = if hide_group {
                self.replacement.into()
            } else {
                raw
            };
        }
        if hide_name {
            job["name"] = self.replacement.into();
        }
        if hide_id {
            remove(&mut job, "deduplicationId");
        } else if let Some(raw) = dedup {
            job["deduplicationId"] = raw;
        }
        if job.get("stacktrace").is_some_and(|v| !v.is_array()) {
            job["stacktrace"] = json!([self.replacement]);
        }
        job
    }
}

fn remove(value: &mut Value, key: &str) {
    if let Some(object) = value.as_object_mut() {
        object.remove(key);
    }
}

impl Dashboard {
    fn policy(&self, e: &Entry) -> Policy<'_> {
        Policy::resolve(e.queue.name(), &self.access, &self.privacy)
    }
    pub(crate) fn access_for(&self, e: &Entry) -> Value {
        self.policy(e).json()
    }
    pub(crate) fn visible(&self, e: &Entry) -> bool {
        Policy::access(e.queue.name(), &self.access).mode != "hidden"
    }
    pub(crate) fn require(&self, e: &Entry, action: &str) -> Result<()> {
        let policy = self.policy(e);
        if policy.allows(action) {
            return Ok(());
        }
        let name = e.queue.name();
        match policy.mode {
            "hidden" => Err(Error::missing("Queue not found")),
            "read-only" => Err(Error::forbidden(format!("Queue \"{name}\" is read-only"))),
            _ => Err(Error::forbidden(format!(
                "Action \"{action}\" is disabled for queue \"{name}\""
            ))),
        }
    }
    pub(crate) fn expose(&self, category: &str) -> bool {
        self.privacy["expose"][category] != false
    }
    pub(crate) fn redacts(&self) -> bool {
        enabled(&self.privacy)
    }
    pub(crate) fn redacts_path(&self, path: &[&str]) -> bool {
        Redaction::new(&self.privacy).is_some_and(|r| r.hidden(path))
    }
    pub(crate) fn hide_job_ids(&self) -> bool {
        self.redacts_path(&["id"])
    }
    pub(crate) fn hide_group_ids(&self) -> bool {
        Redaction::new(&self.privacy).is_some_and(|r| r.group_hidden())
    }
    pub(crate) fn redact_text(&self, text: &str) -> String {
        if let Some(r) = Redaction::new(&self.privacy) {
            r.text(text, &mut vec![], 0)
        } else {
            text.to_owned()
        }
    }
    pub(crate) fn redact(&self, mut value: Value) -> Value {
        if let Some(r) = Redaction::new(&self.privacy) {
            r.redact(&mut value, &mut vec![], 0)
        }
        value
    }
    pub(crate) fn present_scheduler(&self, mut scheduler: Value) -> Value {
        if !self.expose("schedulerData")
            && let Some(template) = scheduler.get_mut("template")
        {
            remove(template, "data");
            remove(template, "opts");
        }
        let key = scheduler.get("key").cloned();
        let mut result = self.redact(scheduler);
        if !self.redacts_path(&["key"])
            && let Some(key) = key
        {
            result["key"] = key;
        }
        result
    }
    pub(crate) fn present_job(&self, mut job: Value) -> Value {
        let data = self.expose("jobData");
        let results = self.expose("returnValues");
        if !data {
            job["data"] = json!({});
        }
        if !self.expose("jobOptions") {
            job["opts"] = json!({});
        }
        if !results {
            remove(&mut job, "returnValue");
        }
        if !self.expose("stacktraces") {
            remove(&mut job, "stacktrace");
            if let Some(opts) = job.get_mut("opts") {
                remove(opts, "stacktrace");
                remove(opts, "stacktraces");
            }
            if let Some(reason) = job["failedReason"].as_str() {
                job["failedReason"] = reason.split(['\r', '\n']).next().unwrap_or_default().into();
            }
        }
        if !(data && results) && !job["progress"].is_number() {
            remove(&mut job, "progress");
        }
        if let Some(r) = Redaction::new(&self.privacy) {
            r.job(job)
        } else {
            job
        }
    }
}

#[cfg(test)]
mod tests;
