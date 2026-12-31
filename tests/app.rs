//! Runs the real server against a local website and talks to it over HTTP.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect};
use axum::routing::get;
use reqwest::{Client, Method};
use rustread::db::Db;
use rustread::server::{App, router};
use rustread::users::{People, User};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use url::Url;

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

fn user(name: &str) -> User {
    User::new(name, Db::in_memory().unwrap())
}

/// A website with a feed whose number of posts can be changed.
struct Site {
    url: String,
    posts: Arc<Mutex<usize>>,
    not_modified: Arc<AtomicUsize>,
}

impl Site {
    async fn start(posts: usize) -> Self {
        let posts = Arc::new(Mutex::new(posts));
        let not_modified = Arc::new(AtomicUsize::new(0));
        let (count, hits) = (posts.clone(), not_modified.clone());
        let feed = move |headers: HeaderMap| async move {
            let count = *count.lock().unwrap();
            let etag = format!("\"{count}\"");
            if headers
                .get("if-none-match")
                .is_some_and(|h| h == etag.as_str())
            {
                hits.fetch_add(1, Ordering::SeqCst);
                return StatusCode::NOT_MODIFIED.into_response();
            }
            let items: String = (0..count)
                .map(|n| {
                    format!(
                        "<item><title>Post {n}</title><guid>{n}</guid><link>/p/{n}</link>\
                         <description>Body {n} 100%</description>\
                         <pubDate>Mon, 01 Jan 2024 00:{:02}:{:02} GMT</pubDate></item>",
                        n / 60,
                        n % 60
                    )
                })
                .collect();
            let xml = format!(
                "<rss version=\"2.0\"><channel><title>Blog</title><link>/</link>\
                 <description/>{items}</channel></rss>"
            );
            ([("etag", etag)], xml).into_response()
        };
        let home =
            r#"<html><head><link rel="alternate" type="application/rss+xml" href="/my-feed">"#;
        let router = Router::new()
            .route("/", get(move || async move { Html(home) }))
            .route("/my-feed", get(feed));
        Self {
            url: serve(router).await,
            posts,
            not_modified,
        }
    }
}

struct Reader {
    url: String,
    client: Client,
}

impl Reader {
    async fn start() -> Self {
        Self::with_db(Db::in_memory().unwrap()).await
    }

    async fn with_db(db: Db) -> Self {
        let app = App::new(
            client(),
            vec![User::new("", db)],
            vec!["reader.lan".into()],
            None,
        );
        Self {
            url: serve(router(app)).await,
            client: client(),
        }
    }

    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .client
            .request(method, format!("{}/api/{path}", self.url))
            .header("x-rustread", "1")
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status(), response.json().await.unwrap())
    }

    async fn ok(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, value) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {value}");
        value
    }

    async fn get(&self, path: &str) -> Value {
        self.ok(Method::GET, path, Value::Null).await
    }

    async fn unread(&self) -> i64 {
        self.get("feeds").await["feeds"][0]["unread"]
            .as_i64()
            .unwrap()
    }
}

#[tokio::test]
async fn subscribe_read_star_and_refresh() {
    let site = Site::start(3).await;
    let reader = Reader::start().await;

    // The address of the website is enough.
    let body = json!({ "url": site.url, "folder": "News" });
    let feed = reader.ok(Method::POST, "feeds", body.clone()).await;
    assert_eq!(feed["added"], true);
    assert_eq!(reader.ok(Method::POST, "feeds", body).await["added"], false);
    let feeds = reader.get("feeds").await;
    assert_eq!(feeds["feeds"].as_array().unwrap().len(), 1);
    assert_eq!(feeds["feeds"][0]["title"], "Blog");
    assert_eq!(feeds["feeds"][0]["folder"], "News");
    assert_eq!(feeds["feeds"][0]["unread"], 3);

    let page = reader.get("items?folder=News&unread=true").await;
    assert_eq!(page["items"][0]["title"], "Post 2");
    assert_eq!(page["items"][0]["url"], format!("{}/p/2", site.url));
    let id = page["items"][0]["id"].as_i64().unwrap();
    let edit = json!({ "read": true, "starred": true });
    reader.ok(Method::PATCH, &format!("items/{id}"), edit).await;
    assert_eq!(reader.unread().await, 2);
    let starred = reader.get("items?starred=true").await;
    assert_eq!(starred["items"][0]["id"], id);

    // Unchanged feeds are not downloaded again...
    let result = reader.ok(Method::POST, "refresh", Value::Null).await;
    assert_eq!(result, json!({ "new_items": 0, "failed_feeds": 0 }));
    assert_eq!(site.not_modified.load(Ordering::SeqCst), 1);
    // ...and new posts arrive without resetting what was read.
    *site.posts.lock().unwrap() = 4;
    let result = reader.ok(Method::POST, "refresh", Value::Null).await;
    assert_eq!(result["new_items"], 1);
    assert_eq!(reader.unread().await, 3);
}

#[tokio::test]
async fn mark_all_read_spares_items_not_shown_yet() {
    let site = Site::start(2).await;
    let reader = Reader::start().await;
    reader
        .ok(Method::POST, "feeds", json!({ "url": site.url }))
        .await;
    let shown = reader.get("items").await["newest_id"].clone();
    *site.posts.lock().unwrap() = 3;
    reader.ok(Method::POST, "refresh", Value::Null).await;

    let body = json!({ "filter": { "unread": true }, "up_to": shown });
    let result = reader.ok(Method::POST, "mark-read", body).await;
    assert_eq!(result["marked"], 2);
    assert_eq!(reader.unread().await, 1);
}

#[tokio::test]
async fn pages_do_not_skip_items_read_meanwhile() {
    let site = Site::start(120).await;
    let reader = Reader::start().await;
    reader
        .ok(Method::POST, "feeds", json!({ "url": site.url }))
        .await;
    let mut seen = Vec::new();
    let mut path = "items?unread=true".to_owned();
    loop {
        let page = reader.get(&path).await;
        for item in page["items"].as_array().unwrap() {
            seen.push(item["title"].as_str().unwrap().to_owned());
            let id = &item["id"];
            reader
                .ok(
                    Method::PATCH,
                    &format!("items/{id}"),
                    json!({ "read": true }),
                )
                .await;
            path = format!(
                "items?unread=true&before_published={}&before_id={id}",
                item["published"]
            );
        }
        if page["more"] == false {
            break;
        }
    }
    let expected: Vec<_> = (0..120).rev().map(|n| format!("Post {n}")).collect();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn search_treats_wildcards_literally() {
    let site = Site::start(12).await;
    let reader = Reader::start().await;
    reader
        .ok(Method::POST, "feeds", json!({ "url": site.url }))
        .await;
    let count = async |q: &str| {
        reader.get(&format!("items?q={q}")).await["items"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(count("post%2011").await, 1);
    assert_eq!(count("100%25").await, 12);
    assert_eq!(count("b%25y").await, 0);
    assert_eq!(count("p_st").await, 0);
}

#[tokio::test]
async fn failures_are_reported_and_edits_persist() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let site = Site::start(1).await;
    {
        let reader = Reader::with_db(Db::open(&path).unwrap()).await;
        let (status, error) = reader
            .call(
                Method::POST,
                "feeds",
                json!({ "url": format!("{}/nope", site.url) }),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(error["error"].as_str().unwrap().contains("404"));

        let opml = format!(
            "<opml><body><outline text='Old'><outline text='Gone' xmlUrl='{}/nope'/>\
             </outline></body></opml>",
            site.url
        );
        let response = reader
            .client
            .post(format!("{}/api/opml", reader.url))
            .header("x-rustread", "1")
            .body(opml)
            .send()
            .await
            .unwrap();
        assert_eq!(response.json::<Value>().await.unwrap()["added"], 1);
        let result = reader.ok(Method::POST, "refresh", Value::Null).await;
        assert_eq!(result["failed_feeds"], 1);
        let feed = reader.get("feeds").await["feeds"][0].clone();
        assert!(feed["last_error"].as_str().unwrap().contains("404"));
        let edit = json!({ "title": "Renamed", "folder": "" });
        reader
            .ok(Method::PATCH, &format!("feeds/{}", feed["id"]), edit)
            .await;
    }
    let feed = Db::open(&path).unwrap().feeds().unwrap().remove(0);
    assert_eq!((feed.title.as_str(), feed.folder), ("Renamed", None));
}

#[tokio::test]
async fn found_feeds_are_only_followed_when_chosen() {
    let site = Site::start(2).await;
    let reader = Reader::start().await;
    let found = reader
        .ok(Method::POST, "feeds/find", json!({ "url": site.url }))
        .await;
    let url = format!("{}/my-feed", site.url);
    assert_eq!(found, json!({ "url": url, "title": "Blog" }));
    assert_eq!(reader.get("feeds").await["feeds"], json!([]));
    let missing = json!({ "url": format!("{}/nope", site.url) });
    let (status, _) = reader.call(Method::POST, "feeds/find", missing).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let chosen = json!([
        { "url": url, "title": "Blog", "folder": "News" },
        { "url": "javascript:alert(1)", "title": "Bad", "folder": null },
    ]);
    let result = reader.ok(Method::POST, "feeds/import", chosen).await;
    assert_eq!(result, json!({ "added": 1, "existing": 0 }));
    reader.ok(Method::POST, "refresh", Value::Null).await;
    assert_eq!(reader.get("feeds").await["feeds"][0]["folder"], "News");
    assert_eq!(reader.unread().await, 2);
}

#[tokio::test]
async fn private_feeds_keep_their_login() {
    let private = move |headers: HeaderMap| async move {
        // sam:token
        if headers
            .get("authorization")
            .is_none_or(|h| h != "Basic c2FtOnRva2Vu")
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        "<rss version='2.0'><channel><title>Private</title><link>/</link><description/>\
         <item><title>One</title><guid>1</guid><link>/1</link></item></channel></rss>"
            .into_response()
    };
    let login = || async { Html("<form>Sign in</form>") };
    let site = Router::new()
        .route("/private.rss", get(private))
        .route("/user/login", get(login))
        .route("/hidden.rss", get(|| async { Redirect::to("/user/login") }));
    let site = serve(site).await;
    let host = site.strip_prefix("http://").unwrap();
    let reader = Reader::start().await;
    let subscribe = async |url: String| {
        let (status, answer) = reader
            .call(Method::POST, "feeds", json!({ "url": url }))
            .await;
        (status == StatusCode::OK, answer.to_string())
    };

    // Says what to do, whether the server pretends not to know it or asks.
    for path in ["private.rss", "hidden.rss"] {
        let (ok, answer) = subscribe(format!("{site}/{path}")).await;
        assert!(!ok && answer.contains("name:token@"), "{answer}");
    }
    let address = format!("http://sam:token@{host}/private.rss");
    assert!(subscribe(address.clone()).await.0);
    let refreshed = reader.ok(Method::POST, "refresh", Value::Null).await;
    assert_eq!(refreshed["failed_feeds"], 0);

    // It is not shown, exported, or put into links.
    let feeds = reader.get("feeds").await;
    assert_eq!(feeds["feeds"][0]["url"], format!("{site}/private.rss"));
    let items = reader.get("items").await;
    assert_eq!(items["items"][0]["url"], format!("{site}/1"));
    let export = client().get(format!("{}/api/opml", reader.url));
    let export = export.send().await.unwrap().text().await.unwrap();
    for shown in [feeds.to_string(), items.to_string(), export] {
        assert!(!shown.contains("token"), "{shown}");
    }

    // A changed login replaces the old one.
    assert!(!subscribe(address.replace("token", "wrong")).await.0);
    let (_, again) = subscribe(address).await;
    assert!(again.contains("\"added\":false"));
}

#[tokio::test]
async fn servers_without_https_need_no_scheme() {
    let site = Site::start(1).await;
    let reader = Reader::start().await;
    let host = site.url.strip_prefix("http://").unwrap();
    let feed = json!({ "url": format!("{host}/my-feed") });
    let added = reader.ok(Method::POST, "feeds", feed).await;
    assert_eq!(added["added"], true);
}

#[tokio::test]
async fn unsubscribing_removes_items() {
    let site = Site::start(2).await;
    let reader = Reader::start().await;
    let feed = reader
        .ok(Method::POST, "feeds", json!({ "url": site.url }))
        .await;
    let path = format!("feeds/{}", feed["id"]);
    reader.ok(Method::DELETE, &path, Value::Null).await;
    assert_eq!(reader.get("items").await["items"], json!([]));
    let (status, _) = reader.call(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn items_have_a_picture_if_there_is_one() {
    let feed = "<rss version='2.0'><channel><title>T</title><link>https://x.example/</link>\
        <description/><item><title>a</title><guid>1</guid>\
        <description>&lt;img src='/a.png'&gt;</description></item>\
        <item><title>b</title><guid>2</guid></item></channel></rss>";
    let site = serve(Router::new().route("/", get(move || async move { feed }))).await;
    let reader = Reader::start().await;
    let feed = json!({ "url": site });
    reader.ok(Method::POST, "feeds", feed).await;
    let items = reader.get("items").await;
    for item in items["items"].as_array().unwrap() {
        let expected = match item["title"].as_str().unwrap() {
            "a" => json!(format!("{site}/a.png")),
            _ => Value::Null,
        };
        assert_eq!(item["image"], expected);
    }
}

#[tokio::test]
async fn several_feeds_can_be_deleted_at_once() {
    let reader = Reader::start().await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let site = Site::start(1).await;
        let feed = json!({ "url": site.url });
        ids.push(reader.ok(Method::POST, "feeds", feed).await["id"].clone());
    }
    let gone = json!({ "ids": [ids[0], ids[2], 999] });
    let answer = reader.ok(Method::POST, "feeds/delete", gone).await;
    assert_eq!(answer["deleted"], 2);
    let left = reader.get("feeds").await;
    assert_eq!(left["feeds"].as_array().unwrap().len(), 1);
    assert_eq!(left["feeds"][0]["id"], ids[1]);
    assert_eq!(reader.get("items").await["items"][0]["feed_id"], ids[1]);
}

#[tokio::test]
async fn other_websites_are_kept_out() {
    let reader = Reader::start().await;
    let status = async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();
    let feeds = format!("{}/api/feeds", reader.url);
    let refresh = format!("{}/api/refresh", reader.url);
    // Cross-site form posts cannot carry the header.
    assert_eq!(status(reader.client.post(&refresh)).await, 403);
    // A rebound DNS name reaches us with the attacker's host name.
    for (host, expected) in [
        ("evil.example", 403),
        ("localhost:7878", 200),
        ("[::1]:7878", 200),
        ("reader.lan", 200),
    ] {
        let request = reader.client.get(&feeds).header("host", host);
        assert_eq!(status(request).await, expected, "{host}");
    }
}

#[tokio::test]
async fn everyone_can_install_their_own_page() {
    let reader = Reader::start().await;
    let root = Url::parse(&reader.url).unwrap().join("/").unwrap();
    let person = Url::parse(&format!("{}/", reader.url)).unwrap();
    for page in [root, person] {
        let get = async |address: &str| {
            let address = page.join(address).unwrap();
            client().get(address).send().await.unwrap()
        };
        let manifest: Value = get("manifest.json").await.json().await.unwrap();
        assert_eq!(manifest["start_url"], "./");
        let name = page.path().trim_matches('/');
        assert_eq!(manifest["name"], format!("RustRead {name}").trim());
        for icon in manifest["icons"].as_array().unwrap() {
            let answer = get(icon["src"].as_str().unwrap()).await;
            assert_eq!(answer.headers()["content-type"], "image/png");
            assert_eq!(answer.status(), StatusCode::OK);
        }
    }
}

#[tokio::test]
async fn a_password_locks_everything_but_the_ping() {
    let app = App::new(client(), vec![user("")], vec![], Some("s3cret:é".into()));
    let url = serve(router(app)).await;
    let get = |path: &str| client().get(format!("{url}{path}"));
    for path in ["/", "/app.js", "/api/feeds", "/api/opml"] {
        let response = get(path).send().await.unwrap();
        assert_eq!(response.status(), 401, "{path}");
        assert!(response.headers().contains_key("www-authenticate"));
    }
    let status = async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();
    assert_eq!(status(get("/api/ping")).await, 200);
    let feeds = || get("/api/feeds");
    assert_eq!(
        status(feeds().basic_auth("rustread", Some("wrong"))).await,
        401
    );
    // Any host name works once there is a password.
    let right = feeds().basic_auth("rustread", Some("s3cret:é"));
    assert_eq!(status(right.header("host", "feeds.example")).await, 200);
    // Being logged in does not open the door to cross-site requests.
    let post = client().post(format!("{url}/api/refresh"));
    assert_eq!(
        status(post.basic_auth("rustread", Some("s3cret:é"))).await,
        403
    );
}

#[tokio::test]
async fn people_have_separate_pages() {
    let site = Site::start(2).await;
    let people = vec![user("Sam"), user("Alex")];
    let url = serve(router(App::new(client(), people, vec![], None))).await;
    let call = async |method: Method, path: &str, body: Value| {
        let request = client().request(method, format!("{url}{path}"));
        let request = request.header("x-rustread", "1").json(&body);
        request.send().await.unwrap()
    };
    let get = async |path: &str| call(Method::GET, path, Value::Null).await;

    let picker = get("/").await.text().await.unwrap();
    assert!(picker.contains("href=\"/Sam/\"") && picker.contains("href=\"/Alex/\""));
    // However it is typed, the address leads to the person's page.
    let page = get("/alex").await;
    assert_eq!(page.url().path(), "/Alex/");
    assert_eq!(page.status(), 200);
    for missing in ["/nobody", "/nobody/", "/nobody/api/feeds", "/api/feeds"] {
        assert_eq!(get(missing).await.status(), 404, "{missing}");
    }

    let feeds = async |name: &str| -> Value {
        let response = get(&format!("/{name}/api/feeds")).await;
        response.json().await.unwrap()
    };
    let feed = json!({ "url": site.url });
    let added = call(Method::POST, "/Sam/api/feeds", feed.clone()).await;
    assert_eq!(added.status(), 200);
    assert_eq!(feeds("Alex").await, json!({ "feeds": [], "user": "Alex" }));
    let edit = json!({ "read": true });
    let other = call(Method::PATCH, "/Alex/api/items/1", edit.clone()).await;
    assert_eq!(other.status(), 404);

    // So is the theme, which the page has from the start.
    let theme = |name| call(Method::PATCH, name, json!({ "theme": "light" }));
    assert_eq!(theme("/Alex/api/settings").await.status(), 200);
    let shows = async |path: &str, theme: &str| {
        let page = get(path).await.text().await.unwrap();
        page.contains(&format!("data-theme=\"{theme}\""))
    };
    assert!(shows("/Alex/", "light").await && shows("/Sam/", "auto").await);
    let page = get("/Sam/").await.text().await.unwrap();
    assert!(page.contains(&format!("Build {}<", rustread::BUILD)));
    let odd = json!({ "theme": "\"><script>" });
    let odd = call(Method::PATCH, "/Alex/api/settings", odd).await;
    assert_eq!(odd.status(), 422);

    // The same feed can be followed by both without sharing what was read.
    call(Method::POST, "/Alex/api/feeds", feed).await;
    call(Method::PATCH, "/alex/api/items/1", edit).await;
    assert_eq!(feeds("Alex").await["feeds"][0]["unread"], 1);
    assert_eq!(feeds("sam").await["feeds"][0]["unread"], 2);
}

#[tokio::test]
async fn a_new_installation_asks_who_reads() {
    let site = Site::start(2).await;
    let dir = tempfile::tempdir().unwrap();
    let start = async || {
        let people = People::open(&dir.path().join("rustread.db"), &[]).unwrap();
        serve(router(App::new(client(), people, vec![], None))).await
    };
    let call = async |url: String, method: Method, body: Value| {
        let request = client().request(method, url).header("x-rustread", "1");
        request.json(&body).send().await.unwrap()
    };
    let page = async |url: String| {
        let response = client().get(url).send().await.unwrap();
        (
            response.url().path().to_owned(),
            response.text().await.unwrap(),
        )
    };

    // Asked for a name, choose to read alone.
    let url = start().await;
    assert!(page(format!("{url}/")).await.1.contains("It’s just me"));
    let feeds = format!("{url}/api/feeds");
    assert_eq!(client().get(&feeds).send().await.unwrap().status(), 404);
    let people = format!("{url}/api/people");
    // Other websites cannot do any of this.
    let forged = client().post(&people).json(&json!({ "name": "Eve" }));
    assert_eq!(forged.send().await.unwrap().status(), 403);
    let alone = call(people.clone(), Method::POST, json!({ "name": null })).await;
    assert_eq!(alone.status(), 200);
    assert!(page(format!("{url}/")).await.1.contains("id=\"sidebar\""));
    let added = call(feeds.clone(), Method::POST, json!({ "url": site.url })).await;
    assert_eq!(added.status(), 200);

    // Later take a name, keeping the feeds, and add somebody.
    assert!(
        page(format!("{url}/people"))
            .await
            .1
            .contains("keep all your feeds")
    );
    for name in ["Sam", "Alex"] {
        let added = call(people.clone(), Method::POST, json!({ "name": name })).await;
        assert_eq!(added.status(), 200, "{name}");
    }
    let again = call(people.clone(), Method::POST, json!({ "name": "sam" })).await;
    assert_eq!(again.status(), 422);
    assert_eq!(client().get(&feeds).send().await.unwrap().status(), 404);
    let (path, picker) = page(format!("{url}/people")).await;
    assert!(path == "/" && picker.contains("/Sam/") && picker.contains("/Alex/"));

    // All of that survives a restart.
    let url = start().await;
    let unread = client().get(format!("{url}/Sam/api/feeds"));
    let unread: Value = unread.send().await.unwrap().json().await.unwrap();
    assert_eq!(unread["feeds"][0]["unread"], 2);
    let sam = format!("{url}/api/people/Sam");
    assert_eq!(call(sam, Method::DELETE, Value::Null).await.status(), 200);
    let gone = client().get(format!("{url}/Sam/")).send().await.unwrap();
    assert_eq!(gone.status(), 404);
}
