//! Validate the subset of JSON Schema emitted by tests/generate.mjs. Business
//! rules such as mutually exclusive schedule options live in the corresponding router.
use crate::{Error, Result, policy::ACTIONS};
use serde_json::{Value, json};

fn keys(v: &Value, allowed: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|m| m.keys().all(|k| allowed.contains(&k.as_str())))
}
fn strings(v: &Value) -> bool {
    v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
}
pub(super) fn access(config: &Value) -> Result<()> {
    let mode = |v: &Value| matches!(v.as_str(), Some("full" | "read-only" | "hidden"));
    if !keys(config, &["default", "rules"]) || config.get("default").is_some_and(|v| !mode(v)) {
        return Err(Error::bad("Invalid access policy"));
    }
    if let Some(rules) = config.get("rules") {
        for rule in rules
            .as_array()
            .ok_or_else(|| Error::bad("Invalid access rules"))?
        {
            if !keys(rule, &["queues", "mode", "deny"])
                || !strings(&rule["queues"])
                || rule.get("mode").is_some_and(|v| !mode(v))
                || rule.get("deny").is_some_and(|v| {
                    !v.as_array().is_some_and(|a| {
                        a.iter()
                            .all(|s| s.as_str().is_some_and(|name| ACTIONS.contains(&name)))
                    })
                })
            {
                return Err(Error::bad("Invalid access rule"));
            }
        }
    }
    Ok(())
}
pub(super) fn privacy(config: &Value) -> Result<()> {
    let invalid = || Error::bad("Invalid privacy policy");
    if !keys(config, &["redact", "expose"]) {
        return Err(invalid());
    }
    if let Some(r) = config.get("redact")
        && !r.is_boolean()
        && (!keys(r, &["keys", "paths", "replacement", "includeDefaultKeys"])
            || ["keys", "paths"]
                .iter()
                .any(|k| r.get(k).is_some_and(|v| !strings(v)))
            || r.get("replacement").is_some_and(|v| !v.is_string())
            || r.get("includeDefaultKeys").is_some_and(|v| !v.is_boolean()))
    {
        return Err(invalid());
    }
    if let Some(e) = config.get("expose")
        && (!keys(
            e,
            &[
                "jobData",
                "jobOptions",
                "returnValues",
                "stacktraces",
                "logs",
                "schedulerData",
            ],
        ) || !e.as_object().unwrap().values().all(Value::is_boolean))
    {
        return Err(invalid());
    }
    Ok(())
}

fn kind(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::String(_)) => "string",
        Some(Value::Number(_)) => "number",
        Some(Value::Object(_)) => "object",
        Some(Value::Array(_)) => "array",
        Some(Value::Bool(_)) => "boolean",
    }
}

pub(super) fn input(schema: &Value, v: Option<&Value>) -> Result<Value> {
    if schema.is_null() {
        return Ok(Value::Null);
    }
    let mut issues = vec![];
    let value = check(schema, v, &mut vec![], &mut issues);
    if issues.is_empty() {
        Ok(value)
    } else {
        Err(Error::bad(serde_json::to_string_pretty(&issues).unwrap()))
    }
}

fn check(
    schema: &Value,
    raw: Option<&Value>,
    path: &mut Vec<Value>,
    issues: &mut Vec<Value>,
) -> Value {
    let v = raw.unwrap_or(&Value::Null);
    if let Some(options) = schema["anyOf"].as_array() {
        for option in options.iter().filter(|s| s.get("type").is_some()) {
            let mut errors = Vec::new();
            let result = check(option, raw, path, &mut errors);
            if errors.is_empty() {
                return result;
            }
        }
        issues.push(json!({"code":"invalid_union","path":path,"message":"Invalid input"}));
        return Value::Null;
    }
    let Some(expected) = schema["type"].as_str() else {
        return v.clone();
    };
    let actual = kind(raw);
    if actual != expected && !(expected == "integer" && v.as_f64().is_some_and(|n| n.fract() == 0.))
    {
        issues.push(json!({"expected":expected,"code":"invalid_type","path":path,"message":format!("Invalid input: expected {expected}, received {actual}")}));
        return Value::Null;
    }
    let mut out = v.clone();
    if let Some(props) = schema["properties"].as_object() {
        if schema["additionalProperties"].is_object() {
            // Free-form job data survives validation. The JS parser drops the prototype key.
            out.as_object_mut().unwrap().remove("__proto__");
        } else {
            out = json!({});
        }
        for (k, rule) in props {
            let child = v.get(k).or_else(|| rule.get("default"));
            if child.is_none()
                && !schema["required"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|s| s == k))
            {
                continue;
            }
            path.push(k.clone().into());
            out[k] = check(rule, child, path, issues);
            path.pop();
        }
        if schema["additionalProperties"] == false {
            let unknown: Vec<_> = v
                .as_object()
                .unwrap()
                .keys()
                .filter(|k| !props.contains_key(*k))
                .collect();
            if !unknown.is_empty() {
                issues.push(json!({"code":"unrecognized_keys","keys":unknown,"path":path,"message":"Unrecognized keys"}));
            }
        }
    }
    if let Some(props) = schema.get("propertyNames")
        && let Some(object) = out.as_object_mut()
    {
        for (k, child) in object.iter_mut() {
            path.push(k.clone().into());
            check(props, Some(&json!(k)), path, issues);
            if let Some(spec) = schema.get("additionalProperties")
                && spec.get("type").is_some()
            {
                *child = check(spec, Some(child), path, issues);
            }
            path.pop();
        }
    }
    let field = path.last().and_then(Value::as_str).unwrap_or_default();
    if let Some(s) = v.as_str()
        && matches!(
            field,
            "pattern" | "tz" | "name" | "jobName" | "query" | "startDate" | "endDate"
        )
    {
        out = s.trim().into();
    }
    if expected == "integer"
        && let Some(n) = v.as_f64()
    {
        out = (n as i64).into()
    }
    if let Some(values) = schema["enum"].as_array()
        && !values.contains(&out)
    {
        let options = values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("|");
        issues.push(json!({"code":"invalid_value","values":values,"path":path,"message":format!("Invalid option: expected one of {options}")}));
    }
    if let Some(value) = schema.get("const")
        && value != &out
    {
        issues.push(json!({"code":"invalid_value","values":[value],"path":path,"message":format!("Invalid input: expected {value}")}));
    }
    if schema["pattern"] == "^[0-9a-f]{16}$"
        && !out.as_str().is_some_and(|s| {
            s.len() == 16
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
    {
        issues.push(json!({"code":"invalid_format","path":path,"message":"Invalid string"}));
    }
    let measure = out
        .as_f64()
        .or_else(|| out.as_str().map(|s| s.encode_utf16().count() as f64))
        .or_else(|| out.as_array().map(|a| a.len() as f64));
    if let Some(n) = measure {
        for (k, lower, strict) in [
            ("minLength", true, false),
            ("maxLength", false, false),
            ("maxItems", false, false),
            ("minimum", true, false),
            ("exclusiveMinimum", true, true),
            ("maximum", false, false),
        ] {
            if let Some(bound) = schema[k].as_f64()
                && (if lower {
                    n < bound || (strict && n == bound)
                } else {
                    n > bound
                })
            {
                let code = if lower { "too_small" } else { "too_big" };
                let key = if lower { "minimum" } else { "maximum" };
                let relation = if lower {
                    if strict { ">" } else { ">=" }
                } else {
                    "<="
                };
                let what = if lower { "Too small" } else { "Too big" };
                let units = match actual {
                    "string" => " characters",
                    "array" => " items",
                    _ => "",
                };
                let verb = if actual == "number" { "be" } else { "have" };
                issues.push(json!({"origin":actual,"code":code,(key):schema[k],"inclusive":!strict,"path":path,"message":format!("{what}: expected {actual} to {verb} {relation}{bound}{units}")}));
                return Value::Null;
            }
        }
    }
    if let Some(array) = out.as_array_mut()
        && let Some(item) = schema.get("items")
    {
        for (i, v) in array.iter_mut().enumerate() {
            path.push(i.into());
            *v = check(item, Some(v), path, issues);
            path.pop();
        }
    }
    out
}
