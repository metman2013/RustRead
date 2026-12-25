//! OPML import and export, the lingua franca for moving subscriptions around.

use anyhow::{Context, Result, bail};
use quick_xml::escape::escape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use serde::Deserialize;

use crate::db::Feed;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Subscription {
    pub url: String,
    pub title: String,
    pub folder: Option<String>,
}

/// Case-insensitive attribute lookup; exporters disagree on `xmlUrl`.
fn attribute(tag: &BytesStart, name: &str) -> Option<String> {
    tag.attributes()
        .with_checks(false)
        .flatten()
        .find(|a| a.key.0.eq_ignore_ascii_case(name))
        .map(|a| match a.normalized_value(XmlVersion::Implicit1_0) {
            Ok(value) => value.trim().to_owned(),
            // Tolerate stray ampersands, which are common in hand-written files.
            Err(_) => a.value.trim().to_owned(),
        })
        .filter(|v| !v.is_empty())
}

pub fn is_web_address(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

pub fn parse(xml: &str) -> Result<Vec<Subscription>> {
    let mut reader = Reader::from_str(xml.trim_start_matches('\u{feff}'));
    let mut feeds = Vec::new();
    // Open outlines; `Some` for folders, `None` for feeds.
    let mut open: Vec<Option<String>> = Vec::new();
    let mut is_opml = false;
    let mut is_feed = false;
    loop {
        let event = reader.read_event().context("not a valid OPML file")?;
        let (tag, has_children) = match &event {
            Event::Start(tag) => (tag, true),
            Event::Empty(tag) => (tag, false),
            Event::End(tag) => {
                if tag.name().0.eq_ignore_ascii_case("outline") {
                    open.pop();
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        if tag.name().0.eq_ignore_ascii_case("opml") {
            is_opml = true;
        }
        if ["rss", "feed"]
            .iter()
            .any(|n| tag.name().0.eq_ignore_ascii_case(n))
        {
            is_feed = true;
        }
        if !tag.name().0.eq_ignore_ascii_case("outline") {
            continue;
        }
        let title = attribute(tag, "title").or_else(|| attribute(tag, "text"));
        let url = attribute(tag, "xmlUrl");
        if let Some(url) = &url
            && is_web_address(url)
        {
            feeds.push(Subscription {
                url: url.clone(),
                title: title.clone().unwrap_or_else(|| url.clone()),
                folder: open.iter().rev().flatten().next().cloned(),
            });
        }
        if has_children {
            open.push(if url.is_none() { title } else { None });
        }
    }
    if !is_opml {
        if is_feed {
            bail!("that file is a feed itself; choose Subscribe and paste its address instead");
        }
        bail!("that is neither an OPML file nor bookmarks exported by a browser");
    }
    Ok(feeds)
}

pub fn export(feeds: &[Feed]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n  \
         <head><title>RustRead subscriptions</title></head>\n  <body>\n",
    );
    let mut folders: Vec<Option<&str>> = feeds.iter().map(|f| f.folder.as_deref()).collect();
    folders.sort();
    folders.dedup();
    for folder in folders {
        let indent = if folder.is_some() { "      " } else { "    " };
        if let Some(name) = folder {
            let name = escape(name);
            out.push_str(&format!("    <outline text=\"{name}\" title=\"{name}\">\n"));
        }
        for feed in feeds.iter().filter(|f| f.folder.as_deref() == folder) {
            let title = escape(feed.title.as_str());
            out.push_str(&format!(
                "{indent}<outline type=\"rss\" text=\"{title}\" title=\"{title}\" xmlUrl=\"{}\"",
                escape(feed.url.as_str())
            ));
            if let Some(site) = &feed.site_url {
                out.push_str(&format!(" htmlUrl=\"{}\"", escape(site.as_str())));
            }
            out.push_str("/>\n");
        }
        if folder.is_some() {
            out.push_str("    </outline>\n");
        }
    }
    out.push_str("  </body>\n</opml>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_folders_and_ignores_other_urls() {
        let subs = parse(
            r#"<?xml version="1.0"?><opml version="1.0"><body>
              <outline text="Tech"><outline text="A &amp; B" xmlUrl="https://a.example/f?x=1&amp;y=2"/>
                <outline title="C" xmlurl="https://c.example/"></outline></outline>
              <outline text="Loose" xmlUrl="http://l.example/rss"/>
              <outline text="Bad" xmlUrl="file:///etc/passwd"/>
            </body></opml>"#,
        )
        .unwrap();
        let got: Vec<_> = subs
            .iter()
            .map(|s| (s.title.as_str(), s.url.as_str(), s.folder.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("A & B", "https://a.example/f?x=1&y=2", Some("Tech")),
                ("C", "https://c.example/", Some("Tech")),
                ("Loose", "http://l.example/rss", None),
            ]
        );
    }

    #[test]
    fn export_round_trips() {
        let feed = |title: &str, url: &str, folder: Option<&str>| Feed {
            id: 0,
            url: url.into(),
            site_url: Some("https://x.example/?a&b".into()),
            title: title.into(),
            folder: folder.map(Into::into),
            last_error: None,
            unread: 0,
        };
        let xml = export(&[
            feed("One \"<1>\"", "https://1.example/?a=1&b=2", Some("R&D")),
            feed("Two", "https://2.example/", None),
        ]);
        let subs = parse(&xml).unwrap();
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].title, "Two");
        assert_eq!(subs[1].title, "One \"<1>\"");
        assert_eq!(subs[1].url, "https://1.example/?a=1&b=2");
        assert_eq!(subs[1].folder.as_deref(), Some("R&D"));
    }

    #[test]
    fn rejects_non_opml() {
        assert!(parse("hello").is_err());
        assert!(parse("<html><body></body></html>").is_err());
    }
}
