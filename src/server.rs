//! The HTTP API and the embedded web interface.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{
    DefaultBodyLimit, FromRequestParts, Path, Query, RawPathParams, Request, State,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use base64::Engine;
use base64::prelude::BASE64_STANDARD as STANDARD;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::db::Filter;
use crate::opml::Subscription;
use crate::users::{People, User};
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
    pub people: People,
    /// Extra host names (besides IP addresses and localhost) to answer to.
    pub allowed_hosts: Vec<String>,
    /// Shared by everyone; any user name goes with it.
    pub password: Option<String>,
}

impl App {
    pub fn new(
        client: Client,
        people: impl Into<People>,
        allowed_hosts: Vec<String>,
        password: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            people: people.into(),
            allowed_hosts,
            password,
        })
    }

    /// Refreshes all of a user's feeds, one run at a time.
    pub async fn refresh(&self, user: &User) -> anyhow::Result<feed::RefreshSummary> {
        let _guard = user.refreshing.lock().await;
        feed::refresh_all(&user.db, &self.client).await
    }

    /// Refreshes everyone's feeds now and then every `period`, forever.
    pub async fn keep_refreshing(self: Arc<Self>, period: Duration) {
        loop {
            for user in self.people.all() {
                match self.refresh(&user).await {
                    Ok(done) if done.new_items > 0 => println!("{} new items", done.new_items),
                    Ok(_) => {}
                    Err(error) => eprintln!("refresh failed: {error:#}"),
                }
            }
            tokio::time::sleep(period).await;
        }
    }
}

/// Whether a request carries the right password.
fn password_matches(headers: &HeaderMap, password: &str) -> bool {
    let given = || {
        let header = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
        let (scheme, credentials) = header.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("basic") {
            return None;
        }
        let credentials = STANDARD.decode(credentials.trim()).ok()?;
        let colon = credentials.iter().position(|b| *b == b':')?;
        Some(credentials[colon + 1..].to_vec())
    };
    given().is_some_and(|given| same(&given, password.as_bytes()))
}

type Shared = State<Arc<App>>;

/// The person whose page a request belongs to, according to its address.
struct Me(Arc<User>);

impl std::ops::Deref for Me {
    type Target = User;
    fn deref(&self) -> &User {
        &self.0
    }
}

impl FromRequestParts<Arc<App>> for Me {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, ApiError> {
        let params = RawPathParams::from_request_parts(parts, app).await?;
        let name = params.iter().find(|(key, _)| *key == "user");
        let name = name.map_or("", |(_, name)| name);
        match app.people.find(name) {
            Some(user) => Ok(Self(user)),
            None => Err(ApiError(StatusCode::NOT_FOUND, "no such user".into())),
        }
    }
}

#[derive(Deserialize)]
struct Id {
    id: i64,
}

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

fn asset(kind: &'static str, body: impl IntoResponse) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, body).into_response()
}

/// Not to be kept, as the page at an address depends on who is there.
fn page(html: impl IntoResponse) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, html).into_response()
}

/// Has the theme in it from the start, so that the wrong one never flashes up.
fn reader_page(user: &User) -> ApiResult<Response> {
    let theme = match user.db.setting("theme")?.as_deref() {
        Some("light") => "light",
        Some("dark") => "dark",
        _ => "auto",
    };
    Ok(page(
        include_str!("../web/index.html")
            .replace("{theme}", theme)
            .replace("{build}", crate::BUILD),
    ))
}

/// Asks for the first name.
fn name_page(intro: &str, instead: &str) -> Response {
    let html = include_str!("../web/name.html");
    page(html.replace("{intro}", intro).replace("{instead}", instead))
}

/// What is there depends on who reads here; see [`People`].
async fn start_page(State(app): Shared) -> ApiResult<Response> {
    let users = app.people.all();
    Ok(match users.first() {
        None => name_page(
            "Welcome! What’s your name? You can add more people afterwards, \
             each with their own feeds.",
            "<button type=\"button\" id=\"alone\">It’s just me</button>",
        ),
        Some(first) if first.name.is_empty() => reader_page(first)?,
        Some(_) => people_page(&users),
    })
}

/// Where somebody reading without a name starts to share.
async fn share_page(State(app): Shared) -> Response {
    if app.people.find("").is_none() {
        return Redirect::to("/").into_response();
    }
    name_page(
        "To share RustRead, first give yourself a name. You keep all your feeds, \
         and can then add other people.",
        "<a href=\"/\">Back</a>",
    )
}

/// Relative to the page it is linked from, so an installed app opens there.
fn manifest(name: &str) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "application/manifest+json"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    let manifest = include_str!("../web/manifest.json").replace("{name}", name);
    (headers, manifest).into_response()
}

fn people_page(users: &[Arc<User>]) -> Response {
    let people: String = users
        .iter()
        // Names are plain letters, digits, '-' and '_', so need no escaping.
        .map(|u| {
            let (name, initial) = (&u.name, &u.name[..1]);
            format!("<a href=\"/{name}/\"><span aria-hidden=\"true\">{initial}</span>{name}</a>")
        })
        .collect();
    page(include_str!("../web/people.html").replace("{people}", &people))
}

pub async fn serve(listener: TcpListener, app: Arc<App>) -> std::io::Result<()> {
    axum::serve(listener, router(app)).await
}

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/feeds", get(list_feeds).post(add_feed))
        .route("/feeds/find", post(find_feed))
        .route("/feeds/import", post(import_feeds))
        .route("/feeds/delete", post(delete_feeds))
        .route("/feeds/{id}", patch(edit_feed).delete(delete_feed))
        .route("/items", get(list_items))
        .route("/items/{id}", get(get_item).patch(edit_item))
        .route("/webtoon-image", get(webtoon_image))
        .route("/mark-read", post(mark_read))
        .route("/refresh", post(refresh))
        .route("/settings", patch(edit_settings))
        .route(
            "/opml",
            get(export_opml)
                .post(import_opml)
                .layer(DefaultBodyLimit::max(MAX_OPML_BYTES)),
        );
    let assets = Router::new()
        .route(
            "/app.js",
            get(async || {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            "/native.js",
            get(async || {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/native.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(async || asset("text/css; charset=utf-8", include_str!("../web/style.css"))),
        )
        .route(
            "/icon.svg",
            get(async || asset("image/svg+xml", include_str!("../web/icon.svg"))),
        )
        .route(
            "/icon-192.png",
            get(async || asset("image/png", include_bytes!("../web/icon-192.png"))),
        )
        .route(
            "/icon-512.png",
            get(async || asset("image/png", include_bytes!("../web/icon-512.png"))),
        )
        .route(
            "/icon-full.png",
            get(async || asset("image/png", include_bytes!("../web/icon-full.png"))),
        )
        .route(
            "/people.js",
            get(async || {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../web/people.js"),
                )
            }),
        )
        .route("/api/ping", get(async || "rustread"));
    // The reader only uses relative addresses, so it works in either place. Who
    // it belongs to is up to `Me`, as people come and go.
    let pages = Router::new()
        .route("/", get(start_page))
        .route("/people", get(share_page))
        .route("/api/people", post(add_person))
        .route("/api/people/{name}", delete(remove_person))
        .route("/manifest.json", get(async || manifest("RustRead")))
        .nest("/api", api.clone())
        .route(
            "/{user}",
            get(async |me: Me| Redirect::to(&format!("/{}/", me.name))),
        )
        .route("/{user}/", get(async |me: Me| reader_page(&me)))
        .route(
            "/{user}/manifest.json",
            // Names need no escaping; see `people_page`.
            get(async |me: Me| manifest(&format!("RustRead {}", me.name))),
        )
        .nest("/{user}/api", api);
    assets
        .merge(pages)
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// Checks the password if there is one, and makes sure other websites open in the
/// same browser cannot reach the API by DNS rebinding or cross-site requests.
async fn guard(State(app): Shared, request: Request, next: Next) -> Response {
    // The ping reveals nothing and lets monitoring work without a password.
    if request.uri().path() != "/api/ping" {
        if let Some(password) = &app.password {
            if !password_matches(request.headers(), password) {
                let challenge = [(header::WWW_AUTHENTICATE, "Basic realm=\"RustRead\"")];
                let error = ApiError(StatusCode::UNAUTHORIZED, "wrong password".into());
                return (challenge, error).into_response();
            }
        } else if !host_allowed(request.headers(), &app.allowed_hosts) {
            // Not needed with a password: browsers never send it to a rebound name.
            return ApiError(
                StatusCode::FORBIDDEN,
                "unknown host name; add it to RUSTREAD_HOSTS or --allow-host".into(),
            )
            .into_response();
        }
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

#[derive(Deserialize)]
struct NewPerson {
    /// `None` to read alone, without a name.
    name: Option<String>,
}

async fn add_person(State(app): Shared, Json(new): Json<NewPerson>) -> ApiResult {
    changed(match new.name {
        Some(name) => app.people.add(&name),
        None => app.people.start_alone(),
    })
}

async fn remove_person(State(app): Shared, Path(name): Path<String>) -> ApiResult {
    changed(app.people.remove(&name))
}

fn changed(result: anyhow::Result<()>) -> ApiResult {
    match result {
        Ok(()) => Ok(Json(json!({}))),
        Err(error) => Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{error:#}"),
        )),
    }
}

async fn list_feeds(me: Me) -> ApiResult {
    Ok(Json(json!({
        "feeds": me.db.feeds()?,
        "user": me.name,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Theme {
    /// Like the device.
    Auto,
    Light,
    Dark,
}

#[derive(Deserialize)]
struct Settings {
    theme: Theme,
}

async fn edit_settings(me: Me, Json(settings): Json<Settings>) -> ApiResult {
    let theme = match settings.theme {
        Theme::Auto => "auto",
        Theme::Light => "light",
        Theme::Dark => "dark",
    };
    me.db.set_setting("theme", theme)?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
struct NewFeed {
    url: String,
    folder: Option<String>,
}

async fn add_feed(State(app): Shared, me: Me, Json(new): Json<NewFeed>) -> ApiResult {
    let (id, added) = feed::subscribe(&me.db, &app.client, &new.url, new.folder.as_deref())
        .await
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    Ok(Json(json!({ "id": id, "added": added })))
}

#[derive(Deserialize)]
struct Site {
    url: String,
}

/// Tells which feed an address leads to, without subscribing.
async fn find_feed(State(app): Shared, _: Me, Json(site): Json<Site>) -> ApiResult {
    let (url, title) = feed::find(&app.client, &site.url)
        .await
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    Ok(Json(json!({ "url": url, "title": title })))
}

#[derive(Deserialize)]
struct FeedEdit {
    title: Option<String>,
    folder: Option<String>,
}

async fn edit_feed(me: Me, Path(Id { id }): Path<Id>, Json(edit): Json<FeedEdit>) -> ApiResult {
    found(
        me.db
            .edit_feed(id, edit.title.as_deref(), edit.folder.as_deref())?,
    )
}

async fn delete_feed(me: Me, Path(Id { id }): Path<Id>) -> ApiResult {
    found(me.db.delete_feed(id)?)
}

#[derive(Deserialize)]
struct FeedIds {
    ids: Vec<i64>,
}

async fn delete_feeds(me: Me, Json(FeedIds { ids }): Json<FeedIds>) -> ApiResult {
    Ok(Json(json!({ "deleted": me.db.delete_feeds(&ids)? })))
}

#[derive(Deserialize)]
struct PageQuery {
    before_published: Option<i64>,
    before_id: Option<i64>,
}

async fn list_items(
    me: Me,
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

async fn get_item(me: Me, Path(Id { id }): Path<Id>) -> ApiResult {
    match me.db.item_content(id)? {
        Some(content) => Ok(Json(json!({ "content": content }))),
        None => found(false),
    }
}

#[derive(Deserialize)]
struct ImageQuery {
    url: String,
}

async fn webtoon_image(State(app): Shared, _: Me, Query(image): Query<ImageQuery>) -> Response {
    match feed::webtoon_image(&app.client, &image.url).await {
        Ok((kind, data)) => {
            let headers = [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "private, max-age=2592000, immutable"),
            ];
            (headers, data).into_response()
        }
        Err(error) => ApiError(StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
struct ItemEdit {
    read: Option<bool>,
    starred: Option<bool>,
}

async fn edit_item(me: Me, Path(Id { id }): Path<Id>, Json(edit): Json<ItemEdit>) -> ApiResult {
    found(me.db.set_item(id, edit.read, edit.starred)?)
}

#[derive(Deserialize)]
struct MarkRead {
    filter: Filter,
    up_to: i64,
}

async fn mark_read(me: Me, Json(request): Json<MarkRead>) -> ApiResult {
    let marked = me.db.mark_read(&request.filter, request.up_to)?;
    Ok(Json(json!({ "marked": marked })))
}

async fn refresh(State(app): Shared, me: Me) -> ApiResult {
    Ok(Json(json!(app.refresh(&me).await?)))
}

async fn export_opml(me: Me) -> ApiResult<impl IntoResponse> {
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
async fn import_opml(me: Me, body: String) -> ApiResult {
    let subscriptions = opml::parse(&body)
        .map_err(|e| ApiError(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()))?;
    add_all(&me, &subscriptions)
}

/// The same for feeds that were found before.
async fn import_feeds(me: Me, Json(mut feeds): Json<Vec<Subscription>>) -> ApiResult {
    feeds.retain(|f| opml::is_web_address(&f.url));
    add_all(&me, &feeds)
}

fn add_all(me: &User, subscriptions: &[Subscription]) -> ApiResult {
    let mut added = 0;
    for s in subscriptions {
        let (_, new) = me.db.add_feed(&s.url, &s.title, s.folder.as_deref())?;
        added += usize::from(new);
    }
    Ok(Json(
        json!({ "added": added, "existing": subscriptions.len() - added }),
    ))
}
