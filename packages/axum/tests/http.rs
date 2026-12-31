use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use queuedash_axum::{Auth, Dashboard, Nonce};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(app: &Router, req: Request<Body>) -> Response {
    app.clone().oneshot(req).await.unwrap()
}
fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}
async fn text(r: Response) -> String {
    String::from_utf8(to_bytes(r.into_body(), 1024 * 1024).await.unwrap().into()).unwrap()
}
fn session(secret: &str) -> Router {
    let auth = Auth::session("a", "b", Some(secret))
        .unwrap()
        .ttl_seconds(1)
        .secure(true);
    Dashboard::new("/admin/queues/", auth).unwrap().router()
}

#[tokio::test]
async fn session_survives_restart_and_fails_closed() {
    let app = session("first");
    let login = Request::post("/admin/queues/auth/login")
        .header(header::AUTHORIZATION, "Basic YTpi")
        .body(Body::empty())
        .unwrap();
    let response = send(&app, login).await;
    assert_eq!(response.status(), 204);
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        cookie.ends_with("; Path=/admin/queues; HttpOnly; SameSite=Strict; Max-Age=60; Secure")
    );
    let token = cookie.split(';').next().unwrap();
    let check = |c: &str| {
        Request::get("/admin/queues/auth/session")
            .header(header::COOKIE, c)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(send(&session("first"), check(token)).await.status(), 204);
    assert_eq!(send(&session("second"), check(token)).await.status(), 401);
    assert_eq!(send(&app, check(&format!("{token}x"))).await.status(), 401);
    let logout = Request::post("/admin/queues/auth/logout")
        .body(Body::empty())
        .unwrap();
    assert!(
        send(&app, logout).await.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .ends_with("Max-Age=0")
    );
    let post = Request::post("/admin/queues/trpc/queue.pauseAll")
        .header(header::COOKIE, token)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, post).await.status(), 415);
    for path in ["/admin/queues/trpc", "/admin/queues/trpc/queue.list"] {
        let r = send(&app, get(path)).await;
        assert_eq!(r.status(), 401);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    }
}

#[tokio::test]
async fn escaped_html_bootstrap_is_scoped_and_does_not_expose_credentials() {
    let d = Dashboard::new("/a", Auth::session("guest", "very-secret", None).unwrap())
        .unwrap()
        .asset_base_url("/bundles/")
        .ui(json!({"branding":{"name":"</script>&\u{2028}","faviconUrl":"\" <x>"}}));
    let app = d.router();
    for path in ["/a", "/a/", "/a/queues/one"] {
        let mut req = get(path);
        req.extensions_mut().insert(Nonce("x\"y".into()));
        let r = send(&app, req).await;
        assert_eq!(r.status(), 200);
        let html = text(r).await;
        assert!(!html.contains("very-secret"));
        assert!(!html.contains("</script>&"));
        assert!(html.contains("nonce=\"x&quot;y\""));
        assert!(html.contains("/bundles/@queuedash/client@"));
        let payload = html
            .split_once("window.__INITIAL_STATE__ = ")
            .unwrap()
            .1
            .split_once(";</script>")
            .unwrap()
            .0;
        let initial: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(initial["apiUrl"], "/a/trpc");
        assert_eq!(initial["auth"]["baseUrl"], "/a/auth");
        assert_eq!(initial["ui"]["branding"]["name"], "</script>&\u{2028}");
    }
    for path in ["/admin", "/a/auth/wrong", "/a/auth/login"] {
        assert_eq!(send(&app, get(path)).await.status(), 404);
    }
    assert!(
        text(send(&app, Request::head("/a").body(Body::empty()).unwrap()).await)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn batch_and_error_envelopes_keep_request_order() {
    let app = Dashboard::new("/", Auth::public()).unwrap().router();
    let r = send(
        &app,
        get("/trpc/queue.list,job.byId,settings.get?batch=1&input=%7B%7D"),
    )
    .await;
    assert_eq!(r.status(), StatusCode::MULTI_STATUS);
    assert_eq!(r.headers()[header::CACHE_CONTROL], "private, no-store");
    let results: Value = serde_json::from_str(&text(r).await).unwrap();
    assert_eq!(results[0], json!({"result":{"data":[]}}));
    assert_eq!(results[1]["error"]["data"]["code"], "BAD_REQUEST");
    assert_eq!(
        results[2]["result"]["data"]["version"],
        queuedash_axum::UI_VERSION
    );
    assert_eq!(
        send(&app, get("/trpc/queue.list,queue.pauseAll?batch=1"))
            .await
            .status(),
        400
    );
    assert_eq!(send(&app, get("/trpc/queue.pauseAll")).await.status(), 405);
    assert_eq!(send(&app, get("/trpc/missing")).await.status(), 404);
    let body = "x".repeat(2 * 1024 * 1024 + 1);
    let req = Request::post("/trpc/queue.pauseAll")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    assert_eq!(send(&app, req).await.status(), 413);
}

#[test]
fn invalid_configuration_cannot_silently_grant_write_or_disclosure() {
    assert!(Auth::basic("", "password").is_err());
    assert!(Auth::session("name", "", None).is_err());
    assert!(Dashboard::new("/foo;evil", Auth::public()).is_err());
    let d = || Dashboard::new("/q", Auth::public()).unwrap();
    assert!(d().access(json!({"default":"readonly"})).is_err());
    assert!(
        d().access(json!({"rules":[{"queues":["a"],"deny":["queue.typo"]}]}))
            .is_err()
    );
    assert!(d().privacy(json!({"expose":{"jobData":"false"}})).is_err());
    assert!(d().privacy(json!({"redact":{"paths":"job"}})).is_err());
    assert!(
        d().access(json!({"rules":[{"queues":["*"],"mode":"read-only"}]}))
            .is_ok()
    );
}

#[tokio::test]
async fn lazy_access_checks_credentials_and_body_before_opening_and_retries_once() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = Dashboard::new("/jobs", Auth::basic("a", "b").unwrap())
        .unwrap()
        .max_body_bytes(2)
        .lazy_queues(move || {
            let n = count.fetch_add(1, Ordering::SeqCst);
            async move {
                tokio::task::yield_now().await;
                if n == 0 {
                    Err("private connection detail")
                } else {
                    Ok(vec![])
                }
            }
        })
        .router();
    let path = "/jobs/trpc/queue.list";
    assert_eq!(send(&app, get(path)).await.status(), 401);
    let post = Request::post("/jobs/trpc/queue.pauseAll")
        .header(header::AUTHORIZATION, "Basic YTpi")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("null"))
        .unwrap();
    assert_eq!(send(&app, post).await.status(), 413);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let read = || {
        send(
            &app,
            Request::get(path)
                .header(header::AUTHORIZATION, "Basic YTpi")
                .body(Body::empty())
                .unwrap(),
        )
    };
    let failed = read().await;
    assert_eq!(failed.status(), 503);
    assert!(!text(failed).await.contains("private connection detail"));
    let (a, b) = tokio::join!(read(), read());
    assert_eq!(a.status(), 200);
    assert_eq!(b.status(), 200);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
