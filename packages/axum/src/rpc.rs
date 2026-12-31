//! tRPC v11 JSON transport used by the published client.
use crate::{Dashboard, Error, Result, flow, job, queue, scheduler, validation};
use axum::{
    body::to_bytes,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

#[derive(Deserialize)]
struct Procedure {
    #[serde(rename = "type")]
    kind: String,
    schema: Value,
}
static ROUTES: LazyLock<HashMap<String, Procedure>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("procedures.json")).expect("generated procedure manifest")
});

fn failure(e: Error, path: Option<&str>) -> Value {
    let (code, number) = match e.status {
        400 => ("BAD_REQUEST", -32600),
        403 => ("FORBIDDEN", -32003),
        404 => ("NOT_FOUND", -32004),
        405 => ("METHOD_NOT_SUPPORTED", -32005),
        413 => ("PAYLOAD_TOO_LARGE", -32013),
        _ => ("INTERNAL_SERVER_ERROR", -32603),
    };
    let mut data = json!({"code":code,"httpStatus":e.status});
    if let Some(path) = path {
        data["path"] = path.into()
    }
    json!({"error":{"message":e.message,"code":number,"data":data}})
}

async fn call(d: &Dashboard, path: &str, method: &Method, input: Option<&Value>) -> Result<Value> {
    let p = ROUTES
        .get(path)
        .ok_or_else(|| Error::missing(format!("No procedure found on path \"{path}\"")))?;
    let mutation = p.kind == "mutation";
    if !(if mutation {
        method == Method::POST
    } else {
        method == Method::GET
    }) {
        return Err(Error::new(
            405,
            format!(
                "Unsupported {method}-request to {} procedure at path \"{path}\"",
                p.kind
            ),
        ));
    }
    let value = validation::input(&p.schema, input)?;
    if d.entries.is_empty() && d.discovery_status["healthy"] == false && path != "settings.get" {
        return Err(Error::internal("Queue discovery unavailable"));
    }
    if mutation
        && let Some(name) = value["queueName"].as_str()
        && d.find(name).is_err()
    {
        return Err(Error::missing("Queue not found"));
    }
    let (group, op) = path
        .split_once('.')
        .ok_or_else(|| Error::bad("Invalid procedure"))?;
    match group {
        "queue" => queue::call(d, op, &value).await,
        "job" => job::call(d, op, &value).await,
        "flow" => flow::call(d, op, &value).await,
        "scheduler" => scheduler::call(d, op, &value).await,
        "settings" => Ok(queue::settings(d)),
        _ => Err(Error::missing("Procedure not found")),
    }
}

fn response(status: u16, v: Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::VARY, "trpc-accept, accept")],
        Json(v),
    )
        .into_response()
}

pub(crate) async fn serve(d: Arc<Dashboard>, paths: String, request: Request) -> Response {
    let method = request.method().clone();
    if method == Method::HEAD {
        return StatusCode::NO_CONTENT.into_response();
    }
    let params: HashMap<_, _> =
        url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let batch = params.get("batch").is_some_and(|b| b == "1");
    let paths: Vec<_> = if batch {
        paths.split(',').collect()
    } else {
        vec![paths.as_str()]
    };
    // Bound work per request. The UI groups at most four procedures at once.
    if paths.len() > 64 {
        return response(413, failure(Error::new(413, "Batch too large"), None));
    }
    let mut kinds = Vec::new();
    for name in &paths {
        if let Some(p) = ROUTES.get(*name)
            && !kinds.contains(&p.kind.as_str())
        {
            kinds.push(p.kind.as_str())
        }
    }
    if kinds.len() > 1 {
        let mut r = response(
            400,
            failure(
                Error::bad(format!(
                    "Cannot mix procedure types in call: {}",
                    kinds.join(", ")
                )),
                None,
            ),
        );
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            "text/plain;charset=UTF-8".parse().unwrap(),
        );
        return r;
    }
    let bytes = if method == Method::POST {
        match to_bytes(request.into_body(), d.max_body_bytes).await {
            Ok(bytes) => Some(bytes),
            Err(_) => return response(413, failure(Error::new(413, "Request too large"), None)),
        }
    } else {
        params.get("input").cloned().map(Into::into)
    };
    let input = bytes
        .as_deref()
        .map(serde_json::from_slice::<Value>)
        .transpose();
    let d = match d.initialized().await {
        Ok(d) => d,
        Err(error) => return response(error.status, failure(error, None)),
    };
    let d = match &d.discovery {
        Some(discovery) => discovery.snapshot(&d).await,
        None => d,
    };
    let mut answers = Vec::with_capacity(paths.len());
    let mut status = None;
    for (i, path) in paths.into_iter().enumerate() {
        let value = match &input {
            Ok(v) => v.as_ref(),
            Err(_) if ROUTES.get(path).is_some_and(|p| !p.schema.is_null()) => {
                return response(400, failure(Error::bad("Invalid JSON input"), Some(path)));
            }
            _ => None,
        };
        let value = if batch {
            value.and_then(|v| v.get(i.to_string()))
        } else {
            value
        };
        // Serial mutation execution prevents a partially read request from being retried.
        let (code, answer) = match call(&d, path, &method, value).await {
            Ok(data) => (200, json!({"result":{"data":data}})),
            Err(mut error) => {
                error.message = d.redact_text(&error.message);
                (error.status, failure(error, Some(path)))
            }
        };
        status = Some(if status.is_some_and(|s| s != code) {
            207
        } else {
            code
        });
        answers.push(answer);
    }
    response(
        status.unwrap_or(400),
        if batch {
            Value::Array(answers)
        } else {
            answers.pop().unwrap_or_default()
        },
    )
}
