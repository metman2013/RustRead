//! The HTTP API and the embedded web interface.

use std::net::IpAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::prelude::BASE64_STANDARD as STANDARD;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::db::Filter;
use crate::users::User;
use crate::{feed, opml};

const PAGE_SIZE: u32 = 50;
const MAX_OPML_BYTES: usize = 10 * 1024 * 1024;

/// Sent by our own page on every change. Other sites cannot add it without a
/// CORS preflight, which this server never grants.
const CLIENT_HEADER: &str = "x-rustread";

/// Feed content is sanitized before storage; this is the second line of defence.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; manifest-src 'self'; img-src 'self' http: https: data:; \
    media-src http: https:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub struct App {
    pub client: Client,
    pub users: Vec<Arc<User>>,
    /// Extra host names (besides IP addresses and localhost) to answer to.
    pub allowed_hosts: Vec<String>,
}

impl App {
    /// `users` is either one user without a password or any number with one.
    pub fn new(client: Client, users: Vec<User>, allowed_hosts: Vec<String>) -> Arc<Self> {
        assert!(!users.is_empty());
        assert!(users.len() == 1 || users.iter().all(|u| u.password.is_some()));
        Arc::new(Self {
            client,
            users: users.into_iter().map(Arc::new).collect(),
            allowed_hosts,
        })
    }

    /// Refreshes all of a user's feeds, one run at a time.
    pub async fn refresh(&self, user: &User) -> anyhow::Result<feed::RefreshSummary> {
        let _guard = user.refreshing.lock().await;
        feed::refresh_all(&user.db, &self.client).await
    }

    /// Finds who a request is from. Without a password it is always the owner.
    fn user(&self, headers: &HeaderMap) -> Option<&Arc<User>> {
        if self.users[0].password.is_none() {
            return self.users.first();
        }
        let header = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
        let (scheme, credentials) = header.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("basic") {
            return None;
        }
        let credentials = STANDARD.decode(credentials.trim()).ok()?;
        let colon = credentials.iter().position(|b| *b == b':')?;
        let name = std::str::from_utf8(&credentials[..colon]).ok()?;
        self.users.iter().find(|u| {
            let password = u.password.as_deref().unwrap_or_default();
            u.name.eq_ignore_ascii_case(name.trim())
                && same(&credentials[colon + 1..], password.as_bytes())
        })
    }
}

type Shared = State<Arc<App>>;
/// The logged-in user, put there by `guard`.
type Me = Extension<Arc<User>>;
type ApiResult<T = Json<Value>> = Result<T, ApiError>;

pub struct ApiError(StatusCode, String);

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(error: E) -> Self {
        let error = error.into();
        eprintln!("internal error: {error:#}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn found(found: bool) -> ApiResult {
    if found {
        Ok(Json(json!({})))
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, "not found".into()))
    }
}

pub fn router(app: Arc<App>) -> Router {
    let asset = |kind: &'static str, body: &'static str| {
        get(move || async move {
            let headers = [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "no-cache"),
            ];
            (headers, body)
        })
    };
    Router::new()
        .route(
            "/",
            asset(
                "text/html; charset=utf-8",
                include_str!("../web/index.html"),
            ),
        )
        .route(
            "/app.js",
            asset(
                "text/javascript; charset=utf-8",
                include_str!("../web/app.js"),
            ),
        )
        .route(
            "/style.css",
            asset("text/css; charset=utf-8", include_str!("../web/style.css")),
        )
        .route(
            "/icon.svg",
            asset("image/svg+xml", include_str!("../web/icon.svg")),
        )
        .route(
            "/manifest.json",
            asset(
                "application/manifest+json",
                include_str!("../web/manifest.json"),
            ),
        )
        .route("/api/ping", get(|| async { "rustread" }))
        .route("/api/feeds", get(list_feeds).post(add_feed))
        .route("/api/feeds/{id}", patch(edit_feed).delete(delete_feed))
        .route("/api/items", get(list_items))
        .route("/api/items/{id}", get(get_item).patch(edit_item))
        .route("/api/mark-read", post(mark_read))
        .route("/api/refresh", post(refresh))
        .route(
            "/api/opml",
            get(export_opml)
                .post(import_opml)
                .layer(DefaultBodyLimit::max(MAX_OPML_BYTES)),
        )
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// Checks the password if there is one, and makes sure other websites open in the
/// same browser cannot reach the API by DNS rebinding or cross-site requests.
async fn guard(State(app): Shared, mut request: Request, next: Next) -> Response {
    // The ping reveals nothing and lets monitoring work without a password.
    if request.uri().path() != "/api/ping" {
        let Some(user) = app.user(request.headers()) else {
            let challenge = [(header::WWW_AUTHENTICATE, "Basic realm=\"RustRead\"")];
            let error = ApiError(
                StatusCode::UNAUTHORIZED,
                "wrong user name or password".into(),
            );
            return (challenge, error).into_response();
        };
        // Not needed with a password: browsers never send it to a rebound name.
        if user.password.is_none() && !host_allowed(request.headers(), &app.allowed_hosts) {
            return ApiError(
                StatusCode::FORBIDDEN,
                "unknown host name; set a password or use --allow-host".into(),
            )
            .into_response();
        }
        let user = user.clone();
        request.extensions_mut().insert(user);
    }
    let safe = matches!(*request.method(), Method::GET | Method::HEAD);
    if !safe && !request.headers().contains_key(CLIENT_HEADER) {
        let message = format!("the {CLIENT_HEADER} header is required");
        return ApiError(StatusCode::FORBIDDEN, message).into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// Compares without revealing through timing how much of a guess was right.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

fn host_allowed(headers: &HeaderMap, allowed: &[String]) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    // Rebinding needs a name to rebind, so plain addresses are always fine.
    name.parse::<IpAddr>().is_ok()
        || name.eq_ignore_ascii_case("localhost")
        || allowed.iter().any(|a| a.eq_ignore_ascii_case(name))
}

async fn list_feeds(Extension(me): Me) -> ApiResult {
    Ok(Json(json!({
        "feeds": me.db.feeds()?,
        "user": me.password.is_some().then_some(&me.name),
    })))
}

#[derive(Deserialize)]
struct NewFeed {
    url: String,
    folder: Option<String>,
}

async fn add_feed(State(app): Shared, Extension(me): Me, Json(new): Json<NewFeed>) -> ApiResult {
    let (id, added) = feed::subscribe(&me.db, &app.client, &new.url, new.folder.as_deref())
        .await
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    Ok(Json(json!({ "id": id, "added": added })))
}

#[derive(Deserialize)]
struct FeedEdit {
    title: Option<String>,
    folder: Option<String>,
}

async fn edit_feed(
    Extension(me): Me,
    Path(id): Path<i64>,
    Json(edit): Json<FeedEdit>,
) -> ApiResult {
    found(
        me.db
            .edit_feed(id, edit.title.as_deref(), edit.folder.as_deref())?,
    )
}

async fn delete_feed(Extension(me): Me, Path(id): Path<i64>) -> ApiResult {
    found(me.db.delete_feed(id)?)
}

#[derive(Deserialize)]
struct PageQuery {
    before_published: Option<i64>,
    before_id: Option<i64>,
}

async fn list_items(
    Extension(me): Me,
    Query(filter): Query<Filter>,
    Query(page): Query<PageQuery>,
) -> ApiResult {
    // Read first: an item stored in between must not count as shown.
    let newest_id = me.db.newest_item_id()?;
    let before = page.before_published.zip(page.before_id);
    let mut items = me.db.items(&filter, before, PAGE_SIZE + 1)?;
    let more = items.len() > PAGE_SIZE as usize;
    items.truncate(PAGE_SIZE as usize);
    Ok(Json(
        json!({ "items": items, "more": more, "newest_id": newest_id }),
    ))
}

async fn get_item(Extension(me): Me, Path(id): Path<i64>) -> ApiResult {
    match me.db.item_content(id)? {
        Some(content) => Ok(Json(json!({ "content": content }))),
        None => found(false),
    }
}

#[derive(Deserialize)]
struct ItemEdit {
    read: Option<bool>,
    starred: Option<bool>,
}

async fn edit_item(
    Extension(me): Me,
    Path(id): Path<i64>,
    Json(edit): Json<ItemEdit>,
) -> ApiResult {
    found(me.db.set_item(id, edit.read, edit.starred)?)
}

#[derive(Deserialize)]
struct MarkRead {
    filter: Filter,
    up_to: i64,
}

async fn mark_read(Extension(me): Me, Json(request): Json<MarkRead>) -> ApiResult {
    let marked = me.db.mark_read(&request.filter, request.up_to)?;
    Ok(Json(json!({ "marked": marked })))
}

async fn refresh(State(app): Shared, Extension(me): Me) -> ApiResult {
    Ok(Json(json!(app.refresh(&me).await?)))
}

async fn export_opml(Extension(me): Me) -> ApiResult<impl IntoResponse> {
    let headers = [
        (header::CONTENT_TYPE, "text/x-opml; charset=utf-8"),
        (
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"rustread.opml\"",
        ),
    ];
    Ok((headers, opml::export(&me.db.feeds()?)))
}

/// Adds the subscriptions; the client then asks for a refresh to fill them.
async fn import_opml(Extension(me): Me, body: String) -> ApiResult {
    let subscriptions = opml::parse(&body)
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    let mut added = 0;
    for s in &subscriptions {
        let (_, new) = me.db.add_feed(&s.url, &s.title, s.folder.as_deref())?;
        added += usize::from(new);
    }
    Ok(Json(
        json!({ "added": added, "existing": subscriptions.len() - added }),
    ))
}
