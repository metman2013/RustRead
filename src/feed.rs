//! Fetching, parsing, sanitizing and discovering feeds.

use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ammonia::UrlRelative;
use anyhow::{Context, Result, anyhow, bail};
use feed_rs::model::{Entry, LinkTarget, Text};
use futures::StreamExt;
use quick_xml::escape::escape;
use reqwest::{Client, StatusCode, header};
use scraper::{Html, Selector};
use url::Url;

use crate::db::{Db, FeedSource};

const MAX_BODY_BYTES: usize = 20 * 1024 * 1024;
const CONCURRENT_FETCHES: usize = 8;
const FIND_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct ParsedFeed {
    pub title: Option<String>,
    pub site_url: Option<String>,
    pub items: Vec<ParsedItem>,
}

#[derive(Debug, Clone)]
pub struct ParsedItem {
    pub guid: String,
    pub url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    /// Sanitized HTML, safe to insert into the page.
    pub content: String,
    /// The same content as plain text, for snippets and search.
    pub text: String,
    /// Unix timestamp in seconds.
    pub published: i64,
}

pub fn client() -> Result<Client> {
    let builder = Client::builder();
    // Android's own certificate store is only reachable through Java.
    #[cfg(target_os = "android")]
    let builder = builder.tls_certs_only(
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .filter_map(|der| reqwest::Certificate::from_der(der).ok()),
    );
    Ok(builder
        .user_agent(format!("RustRead/{}", crate::BUILD))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()?)
}

struct Page {
    /// Never contains a login, so that links in the feed do not get it either.
    url: Url,
    /// Where to download it again, with the login if one was needed.
    address: Url,
    body: Vec<u8>,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// Downloads a URL. Returns `None` if the server says it has not changed.
async fn download(
    client: &Client,
    url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<Option<Page>> {
    let mut request = client.get(url).header(
        header::ACCEPT,
        "application/rss+xml, application/atom+xml, application/feed+json, \
         application/xml;q=0.9, text/html;q=0.8, */*;q=0.5",
    );
    if let Some(etag) = etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    if let Some(date) = last_modified {
        request = request.header(header::IF_MODIFIED_SINCE, date);
    }
    let mut response = request.send().await.map_err(describe)?;
    if response.status() == StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(Refused(response.status()).into());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(describe)? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            bail!("the response is too large");
        }
        body.extend_from_slice(&chunk);
    }
    let text_header = |name| {
        let value = response.headers().get(name)?;
        Some(value.to_str().ok()?.to_owned())
    };
    let (asked, url) = (Url::parse(url)?, without_login(response.url()));
    Ok(Some(Page {
        address: with_login_of(&asked, url.clone()),
        url,
        etag: text_header(header::ETAG),
        last_modified: text_header(header::LAST_MODIFIED),
        body,
    }))
}

#[derive(Debug)]
struct Refused(StatusCode);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the server answered {}", self.0)
    }
}

impl std::error::Error for Refused {}

fn without_login(url: &Url) -> Url {
    let mut url = url.clone();
    // These only fail for addresses that cannot have a login.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url
}

/// Adds the login in `from`, but never for another server.
fn with_login_of(from: &Url, mut url: Url) -> Url {
    if from.origin() == url.origin() {
        let _ = url.set_username(from.username());
        let _ = url.set_password(from.password());
    }
    url
}

/// An address as it may be shown.
pub fn public_address(address: &str) -> String {
    match Url::parse(address) {
        Ok(url) if has_login(&url) => without_login(&url).into(),
        _ => address.to_owned(),
    }
}

pub fn has_login(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

/// Turns reqwest's terse errors into something worth showing to a person.
fn describe(error: reqwest::Error) -> anyhow::Error {
    if error.is_timeout() {
        anyhow!("the server took too long to answer")
    } else if mentions_certificate(&error) {
        anyhow!("the server's certificate is not trusted")
    } else if error.is_connect() {
        anyhow!("could not connect to the server")
    } else if error.is_redirect() {
        anyhow!("too many redirects")
    } else {
        anyhow!("the download failed: {}", error.without_url())
    }
}

fn mentions_certificate(error: &reqwest::Error) -> bool {
    std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
        .any(|e| e.to_string().to_ascii_lowercase().contains("certificate"))
}

fn now() -> i64 {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH);
    elapsed.map_or(0, |d| d.as_secs() as i64)
}

/// Parses RSS, Atom or JSON Feed and prepares its items for storage.
pub fn parse(body: &[u8], base: &Url) -> Result<ParsedFeed> {
    let feed = feed_rs::parser::Builder::new()
        .base_uri(Some(base))
        .sanitize_content(false) // done in `sanitize`, which also resolves links
        .build()
        .parse(body)
        .context("not a valid feed")?;
    let site_url = page_link(&feed.links, base);
    let fetched_at = now();
    let items = feed.entries.into_iter().enumerate();
    Ok(ParsedFeed {
        title: feed.title.map(|t| plain_text(&t)).filter(|t| !t.is_empty()),
        site_url,
        items: items
            .map(|(index, entry)| convert(entry, base, fetched_at, index))
            .collect(),
    })
}

fn page_link(links: &[feed_rs::model::Link], base: &Url) -> Option<String> {
    let mut links = links.iter().filter(|l| {
        !matches!(
            l.target,
            Some(LinkTarget::Comments | LinkTarget::CommentsFeed)
        )
    });
    let link = links
        .clone()
        .find(|l| matches!(l.rel.as_deref(), None | Some("alternate")))
        .or_else(|| links.find(|l| l.rel.as_deref() != Some("self")))?;
    http_url(&link.href, base)
}

/// Resolves a link, dropping anything (`javascript:` and such) but http(s).
fn http_url(href: &str, base: &Url) -> Option<String> {
    let url = base.join(href.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.into())
}

fn convert(entry: Entry, base: &Url, now: i64, index: usize) -> ParsedItem {
    let url = page_link(&entry.links, base);
    let link_base = url.as_deref().and_then(|u| Url::parse(u).ok());
    let link_base = link_base.as_ref().unwrap_or(base);

    let raw = entry
        .content
        .and_then(|c| c.body)
        .filter(|body| !body.trim().is_empty())
        .or_else(|| entry.summary.map(|s| s.content))
        .or_else(|| {
            // YouTube and friends only describe the attached media.
            let media = entry.media.iter().find_map(|m| m.description.as_ref())?;
            Some(escape(media.content.as_str()).replace('\n', "<br>"))
        })
        .unwrap_or_default();
    let mut content = sanitize(&raw, link_base);
    let text = html_to_text(&content);

    let mut seen = HashSet::new();
    for media in entry.media.iter().flat_map(|m| &m.content) {
        let (Some(url), Some(kind)) = (&media.url, &media.content_type) else {
            continue;
        };
        let tag = match kind.ty().as_str() {
            "audio" => "audio",
            "video" => "video",
            _ => continue,
        };
        if matches!(url.scheme(), "http" | "https") && seen.insert(url.as_str()) {
            let src = escape(url.as_str());
            content.push_str(&format!(
                "<p><{tag} controls preload=\"none\" src=\"{src}\"></{tag}></p>"
            ));
        }
    }

    let title = entry.title.map(|t| plain_text(&t)).unwrap_or_default();
    let title = match (title.is_empty(), text.is_empty()) {
        (false, _) => title,
        (true, false) => text.chars().take(80).collect(),
        (true, true) => "(untitled)".into(),
    };
    let published = entry
        .published
        .or(entry.updated)
        .map(|date| date.timestamp().as_second())
        // Bogus future dates would pin an item to the top of the list.
        .map(|date| date.min(now))
        // Undated items keep the order the feed lists them in.
        .unwrap_or(now - index as i64);
    ParsedItem {
        guid: entry.id,
        author: entry
            .authors
            .into_iter()
            .filter_map(|a| a.name)
            .find(|name| !name.trim().is_empty()),
        url,
        title,
        content,
        text,
        published,
    }
}

fn sanitize(html: &str, base: &Url) -> String {
    ammonia::Builder::default()
        .url_schemes(HashSet::from(["http", "https", "mailto"]))
        .url_relative(UrlRelative::RewriteWithBase(base.clone()))
        .set_tag_attribute_value("a", "target", "_blank")
        .set_tag_attribute_value("img", "loading", "lazy")
        .clean(html)
        .to_string()
}

fn html_to_text(html: &str) -> String {
    let document = Html::parse_fragment(html);
    let text: Vec<&str> = document.root_element().text().collect();
    text.join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The address of the picture that stands for an item with this sanitized HTML:
/// the first one, except that episodes on WEBTOON tend to start with a title card
/// that is always the same. Theirs may also be blank, see [`check_panels`].
pub fn cover(html: &str, blank: impl Fn(&str) -> bool) -> Option<String> {
    let first = pictures(html).next()?;
    if webtoon_image_url(&first).is_none() {
        return Some(first);
    }
    let mut panels: Vec<_> = pictures(html).take(2).collect();
    panels.reverse();
    panels.into_iter().find(|panel| !blank(panel))
}

/// Finds out which panels of WEBTOON episodes are blank, as many are cut from the
/// space between two drawings. A small copy of those is a tiny file. What cannot
/// be downloaded is left for the next time.
async fn check_panels(db: &Db, client: &Client) -> Result<()> {
    const BLANK_BYTES: usize = 3000;
    let mut panels = Vec::new();
    for content in db.webtoon_contents()? {
        panels.extend(pictures(&content).take(2));
    }
    futures::stream::iter(db.unchecked_panels(panels)?)
        .map(|panel| async move {
            let small = format!("{}?type=f218_218", panel.split('?').next()?);
            let (_, data) = webtoon_image(client, &small).await.ok()?;
            Some((panel, data.len() < BLANK_BYTES))
        })
        .buffer_unordered(CONCURRENT_FETCHES)
        .filter_map(async |checked| checked)
        .for_each(async |(panel, blank)| {
            if let Err(error) = db.set_panel(&panel, blank) {
                eprintln!("could not remember a panel: {error:#}");
            }
        })
        .await;
    Ok(())
}

/// The addresses of all pictures but tiny ones, which are smileys or count readers.
fn pictures(html: &str) -> impl Iterator<Item = String> {
    /// No image tag is longer, so that the rest need not be parsed.
    const LONGEST: usize = 4096;
    let selector = Selector::parse("img").unwrap();
    html.match_indices("<img ").filter_map(move |(start, _)| {
        let end = html.floor_char_boundary(start + LONGEST);
        let tag = Html::parse_fragment(&html[start..end]);
        let image = tag.select(&selector).next()?.value();
        let tiny = |name| {
            let size = image.attr(name).and_then(|size| size.parse().ok());
            size.is_some_and(|size: u32| size < 32)
        };
        let address = image.attr("src")?;
        (address.starts_with("http") && !tiny("width") && !tiny("height"))
            .then(|| address.to_owned())
    })
}

/// Titles are shown as text. Entities are always decoded because feeds often
/// escape them twice, but tags are only markup if the feed says it is HTML:
/// a plain title may well be about `Vec<T>`. Gitea puts links into its titles
/// without saying so.
fn plain_text(text: &Text) -> String {
    let has_link = text.content.contains("<a href=") && text.content.contains("</a>");
    let html = if text.content_type.subty().as_str() == "plain" && !has_link {
        text.content.replace('<', "&lt;")
    } else {
        text.content.clone()
    };
    let document = Html::parse_fragment(&html);
    let text: String = document.root_element().text().collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Feeds an HTML page advertises, then a few conventional locations.
fn feed_candidates(html: &str, base: &Url) -> Vec<Url> {
    let selector = Selector::parse("link[rel~=alternate][type][href]").expect("valid selector");
    let document = Html::parse_document(html);
    let advertised = document.select(&selector).filter_map(|link| {
        let kind = link.attr("type")?.trim().to_ascii_lowercase();
        let is_feed = ["rss+xml", "atom+xml", "feed+json"]
            .iter()
            .any(|k| kind.contains(k));
        is_feed.then(|| base.join(link.attr("href")?).ok())?
    });
    let guesses = ["/feed", "/rss.xml", "/atom.xml", "/feed.xml", "/index.xml"]
        .iter()
        .filter_map(|path| base.join(path).ok());
    let mut urls: Vec<Url> = Vec::new();
    for url in advertised.chain(guesses) {
        if matches!(url.scheme(), "http" | "https") && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

fn normalize(input: &str) -> Result<String> {
    let input = input.trim();
    let input = input.strip_prefix("feed:").unwrap_or(input);
    let input = input.strip_prefix("//").unwrap_or(input);
    let with_scheme = if input.contains("://") {
        input.to_owned()
    } else {
        format!("https://{input}")
    };
    let url = Url::parse(&with_scheme).context("that does not look like a web address")?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("only http and https addresses are supported");
    }
    Ok(webtoon_feed(&url).unwrap_or(url).into())
}

/// The feed of a WEBTOON series, given the address of the series or of any of
/// its episodes, on the desktop or mobile site.
fn webtoon_feed(url: &Url) -> Option<Url> {
    if !matches!(
        url.host_str()?,
        "webtoons.com" | "www.webtoons.com" | "m.webtoons.com"
    ) {
        return None;
    }
    let (_, series) = url.query_pairs().find(|(key, _)| key == "title_no")?;
    let id: u64 = series.parse().ok()?;
    // /language/genre/series/list or /language/genre/series/episode/viewer
    let mut path = url.path_segments()?;
    let (language, genre, series) = (path.next()?, path.next()?, path.next()?);
    path.next()?;
    // The indie section goes by its former name in feed addresses.
    let genre = if genre == "canvas" {
        "challenge"
    } else {
        genre
    };
    let feed = format!("https://www.webtoons.com/{language}/{genre}/{series}/rss?title_no={id}");
    Url::parse(&feed).ok()
}

/// The address of an image of a WEBTOON episode, and nothing else.
fn webtoon_image_url(address: &str) -> Option<Url> {
    let url = Url::parse(address).ok()?;
    let host = "https://swebtoon-phinf.pstatic.net";
    (url.origin().ascii_serialization() == host && !has_login(&url)).then_some(url)
}

/// Downloads an image of a WEBTOON episode, as Firefox takes their server for a
/// tracker and does not load it from other websites. Returns its type and data.
pub async fn webtoon_image(client: &Client, address: &str) -> Result<(&'static str, Vec<u8>)> {
    let url = webtoon_image_url(address).context("that is not an image of a WEBTOON episode")?;
    let page = download(client, url.as_str(), None, None).await?;
    let page = page.context("the server sent an empty answer")?;
    let kind = match page.body.as_slice() {
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => bail!("the server did not send an image"),
    };
    Ok((kind, page.body))
}

/// Finds a feed given its address or that of the website it belongs to.
async fn discover(client: &Client, input: &str) -> Result<(Page, ParsedFeed)> {
    let page = match first_page(client, input).await {
        Err(error) if error.is::<Refused>() => bail!("{error}. {LOGIN_HINT}"),
        other => other?,
    };
    if let Ok(feed) = parse(&page.body, &page.url) {
        return Ok((page, feed));
    }
    let candidates = feed_candidates(&String::from_utf8_lossy(&page.body), &page.url);
    for url in candidates {
        let url = with_login_of(&page.address, url);
        if let Ok(Some(page)) = download(client, url.as_str(), None, None).await
            && let Ok(feed) = parse(&page.body, &page.url)
        {
            return Ok((page, feed));
        }
    }
    if page.url.path().contains("/login") && !input.contains("/login") {
        bail!("the server asks for a login. {LOGIN_HINT}");
    }
    bail!("no feed found at that address")
}

const LOGIN_HINT: &str = "If it is private, put a login in the address, such as \
    https://name:token@example.com/feed.rss";

async fn first_page(client: &Client, input: &str) -> Result<Page> {
    let address = normalize(input)?;
    let mut answer = download(client, &address, None, None).await;
    // Servers at home often have no HTTPS. Never send a login that way unasked.
    if answer.is_err() && !input.contains("://") && !has_login(&Url::parse(&address)?) {
        let plain = address.replacen("https://", "http://", 1);
        if let Ok(page) = download(client, &plain, None, None).await {
            answer = Ok(page);
        }
    }
    answer?.context("the server sent an empty answer")
}

/// The address and title of the feed at an address. Gives up after a while, as
/// this is asked about many websites at once.
pub async fn find(client: &Client, input: &str) -> Result<(String, String)> {
    let (page, feed) = tokio::time::timeout(FIND_TIMEOUT, discover(client, input))
        .await
        .context("the server took too long to answer")??;
    let title = feed.title.unwrap_or_else(|| page.url.to_string());
    Ok((page.address.into(), title))
}

/// Subscribes to a feed given its address or that of the website it belongs
/// to. Returns the feed id and whether the subscription is new.
pub async fn subscribe(
    db: &Db,
    client: &Client,
    input: &str,
    folder: Option<&str>,
) -> Result<(i64, bool)> {
    let (page, feed) = discover(client, input).await?;
    let title = feed.title.as_deref().unwrap_or(page.url.as_str());
    let (id, new) = db.add_feed(page.address.as_str(), title, folder)?;
    db.store(
        id,
        &feed,
        page.etag.as_deref(),
        page.last_modified.as_deref(),
    )?;
    if webtoon_feed(&page.url).is_some() {
        check_panels(db, client).await?;
    }
    Ok((id, new))
}

#[derive(Debug, Default, serde::Serialize)]
pub struct RefreshSummary {
    pub new_items: usize,
    pub failed_feeds: usize,
}

/// Fetches every feed. A failing feed is recorded and never stops the others.
pub async fn refresh_all(db: &Db, client: &Client) -> Result<RefreshSummary> {
    let results: Vec<Result<usize>> = futures::stream::iter(db.sources()?)
        .map(|source| async move {
            let result = refresh(db, client, &source).await;
            if let Err(error) = &result {
                db.set_feed_error(source.id, Some(&error.to_string()))?;
            }
            result
        })
        .buffer_unordered(CONCURRENT_FETCHES)
        .collect()
        .await;
    let mut summary = RefreshSummary::default();
    for result in results {
        match result {
            Ok(new) => summary.new_items += new,
            Err(_) => summary.failed_feeds += 1,
        }
    }
    check_panels(db, client).await?;
    Ok(summary)
}

async fn refresh(db: &Db, client: &Client, source: &FeedSource) -> Result<usize> {
    let page = download(
        client,
        &source.url,
        source.etag.as_deref(),
        source.last_modified.as_deref(),
    )
    .await?;
    let Some(page) = page else {
        db.set_feed_error(source.id, None)?;
        return Ok(0);
    };
    let feed = parse(&page.body, &page.url)?;
    db.store(
        source.id,
        &feed,
        page.etag.as_deref(),
        page.last_modified.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://blog.example/feed.xml").unwrap()
    }

    fn rss(items: &str) -> ParsedFeed {
        let xml = format!(
            "<rss version=\"2.0\"><channel><title>T</title><link>https://blog.example/</link>\
             <description>d</description>{items}</channel></rss>"
        );
        parse(xml.as_bytes(), &base()).unwrap()
    }

    #[test]
    fn sanitizes_content_and_resolves_links() {
        let feed = rss(
            "<item><title>Hi</title><link>https://blog.example/posts/1/</link><description><![CDATA[
             <script>alert(1)</script><p onclick=\"x()\">Text</p><img src=\"pic.png\" onerror=\"x()\">
             <a href=\"javascript:x()\">bad</a><a href=\"/about\">good</a>]]></description></item>",
        );
        let html = &feed.items[0].content;
        for bad in ["script", "onclick", "onerror", "alert"] {
            assert!(!html.contains(bad), "{bad} in {html}");
        }
        assert!(html.contains("https://blog.example/posts/1/pic.png"));
        assert!(html.contains("href=\"https://blog.example/about\""));
        assert!(html.contains("noopener"));
        assert_eq!(feed.items[0].text, "Text bad good");
    }

    #[test]
    fn drops_unsafe_item_links() {
        let feed = rss("<item><title>x</title><link>javascript:alert(1)</link></item>");
        assert_eq!(feed.items[0].url, None);
    }

    #[test]
    fn titles_are_plain_text() {
        let feed = rss(
            "<item><title>Vec&lt;T&gt; isn&amp;#8217;t &amp;amp; hard</title></item>\
             <item><description>&lt;p&gt;No title here&lt;/p&gt;</description></item>",
        );
        assert_eq!(feed.items[0].title, "Vec<T> isn’t & hard");
        assert_eq!(feed.items[1].title, "No title here");
    }

    #[test]
    fn gitea_titles_lose_their_links() {
        let feed = rss(
            "<item><title>sam opened issue &lt;a href=&#34;http://git.example/1&#34;&gt;\
             sam/pub#1&lt;/a&gt;</title></item>",
        );
        assert_eq!(feed.items[0].title, "sam opened issue sam/pub#1");
    }

    #[test]
    fn logins_stay_with_their_server() {
        let from = Url::parse("https://sam:secret@git.example/a.rss").unwrap();
        let login = |url| with_login_of(&from, Url::parse(url).unwrap()).to_string();
        assert_eq!(
            login("https://git.example/b"),
            "https://sam:secret@git.example/b"
        );
        for other in ["https://evil.example/", "http://git.example/"] {
            assert_eq!(login(other), other);
        }
        assert_eq!(public_address(from.as_str()), "https://git.example/a.rss");
    }

    #[test]
    fn dates_are_never_in_the_future_and_undated_items_keep_their_order() {
        let feed = rss(
            "<item><title>a</title><pubDate>Fri, 01 Jan 2100 00:00:00 GMT</pubDate></item>\
             <item><title>b</title></item><item><title>c</title></item>",
        );
        assert!(feed.items[0].published <= now());
        assert!(feed.items[1].published > feed.items[2].published);
    }

    #[test]
    fn podcasts_get_a_player() {
        let feed = rss(
            "<item><title>Ep</title><enclosure url=\"https://cdn.example/a.mp3?x=1&amp;y=2\" \
             type=\"audio/mpeg\" length=\"1\"/></item>",
        );
        assert!(
            feed.items[0]
                .content
                .contains("src=\"https://cdn.example/a.mp3?x=1&amp;y=2\""),
            "{}",
            feed.items[0].content
        );
    }

    #[test]
    fn finds_advertised_feeds_first() {
        let html = r#"<html><head><link rel="stylesheet" type="text/css" href="/a.css">
            <link rel="alternate" type="application/atom+xml" href="blog/atom"></head></html>"#;
        let urls = feed_candidates(html, &Url::parse("https://x.example/").unwrap());
        assert_eq!(urls[0].as_str(), "https://x.example/blog/atom");
        assert!(urls.iter().any(|u| u.path() == "/feed"));
    }

    #[test]
    fn webtoon_links_lead_to_the_series_feed() {
        let feed = "https://www.webtoons.com/en/fantasy/tower-of-god/rss?title_no=95";
        for link in [
            "https://www.webtoons.com/en/fantasy/tower-of-god/list?title_no=95&page=2",
            "m.webtoons.com/en/fantasy/tower-of-god/list?title_no=95",
            "https://www.webtoons.com/en/fantasy/tower-of-god/s3-ep-1/viewer?title_no=95&episode_no=9",
            feed,
        ] {
            assert_eq!(normalize(link).unwrap(), feed);
        }
        assert_eq!(
            normalize("https://www.webtoons.com/en/canvas/boy-girlfriend/list?title_no=656579")
                .unwrap(),
            "https://www.webtoons.com/en/challenge/boy-girlfriend/rss?title_no=656579"
        );
        for other in [
            "https://www.webtoons.com/en/genres",
            "https://webtoons.com.evil.example/en/a/b/list?title_no=95",
        ] {
            assert_eq!(normalize(other).unwrap(), other);
        }
    }

    #[test]
    fn one_picture_is_the_cover() {
        let cover = |html: &str| cover(&sanitize(html, &base()), |panel| panel.contains("blank"));
        let pixel = "<img src=\"https://t.example/p.gif\" width=1 height=1>";
        assert_eq!(cover(&format!("<p>é</p>{pixel}")), None);
        assert_eq!(cover("<p>&lt;img src=x&gt;</p>"), None);
        assert_eq!(
            cover(&format!(
                "{pixel}<p><img alt=\"a > b\" src=\"/a.png?x=1&amp;y=2\"></p><img src=b>"
            )),
            Some(base().join("/a.png?x=1&y=2").unwrap().into())
        );
        let long = format!("<img src=\"/a.png\">{}", "é".repeat(5000));
        assert!(cover(&long).is_some());
        let panel = |n: &str| format!("https://swebtoon-phinf.pstatic.net/{n}.jpg");
        let (one, two) = (panel("1"), panel("2"));
        let episode = format!("<img src=\"{one}\"><img src=\"{two}\">");
        assert_eq!(cover(&episode), Some(two));
        assert_eq!(cover(&format!("<img src=\"{one}\">")), Some(one.clone()));
        let blank = format!("<img src=\"{}\">", panel("blank"));
        assert_eq!(cover(&format!("<img src=\"{one}\">{blank}")), Some(one));
        assert_eq!(cover(&format!("{blank}{blank}")), None);
    }

    #[test]
    fn only_webtoon_images_are_passed_on() {
        assert!(webtoon_image_url("https://swebtoon-phinf.pstatic.net/a/b.jpg?type=q90").is_some());
        for other in [
            "http://swebtoon-phinf.pstatic.net/a.jpg",
            "https://swebtoon-phinf.pstatic.net:8443/a.jpg",
            "https://swebtoon-phinf.pstatic.net@evil.example/a.jpg",
            "https://swebtoon-phinf.pstatic.net.evil.example/a.jpg",
            "http://127.0.0.1/a.jpg",
            "a.jpg",
        ] {
            assert!(webtoon_image_url(other).is_none(), "{other}");
        }
    }

    #[test]
    fn normalizes_what_people_type() {
        assert_eq!(normalize(" x.example ").unwrap(), "https://x.example/");
        assert_eq!(
            normalize("feed://x.example/rss").unwrap(),
            "https://x.example/rss"
        );
        assert_eq!(
            normalize("feed:https://x.example/").unwrap(),
            "https://x.example/"
        );
        assert!(normalize("file:///etc/passwd").is_err());
        assert!(normalize("").is_err());
    }
}
