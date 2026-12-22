//! Finding the RustRead server somebody means by what they typed.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{Client, StatusCode, Url};

/// Addresses to try, best first.
fn candidates(input: &str) -> Result<Vec<Url>> {
    let input = input.trim();
    if input.is_empty() {
        bail!("enter the address of your server");
    }
    let schemes: &[&str] = match input.contains("://") {
        true => &[""],
        false => &["https://", "http://"],
    };
    let mut urls = Vec::new();
    for scheme in schemes {
        let mut url = Url::parse(&format!("{scheme}{input}"))
            .context("that does not look like a web address")?;
        if !matches!(url.scheme(), "http" | "https") {
            bail!("only http and https addresses are supported");
        }
        url.set_query(None);
        url.set_fragment(None);
        urls.push(url);
    }
    Ok(urls)
}

/// Returns the address to open, once a RustRead server has answered there.
pub async fn find_server(client: &Client, input: &str) -> Result<Url> {
    let mut problem = None;
    for url in candidates(input)? {
        match check(client, url).await {
            Ok(url) => return Ok(url),
            Err(error) => problem = problem.or(Some(error)),
        }
    }
    Err(problem.expect("there is at least one candidate"))
}

async fn check(client: &Client, mut url: Url) -> Result<Url> {
    let timeout = Duration::from_secs(8);
    let ping = client.get(url.join("/api/ping")?).timeout(timeout);
    let Ok(ping) = ping.send().await else {
        bail!("could not reach {}", url.host_str().unwrap_or_default());
    };
    // Follow a redirect to HTTPS, or the app would treat it as another site.
    let answered = ping.url().clone();
    if ping.text().await.unwrap_or_default() != "rustread" {
        bail!("there is no RustRead server at that address");
    }
    let path = url.path().to_owned();
    url = answered;
    url.set_path(&path);

    let page = client.get(url.clone()).timeout(timeout).send().await?;
    match page.status() {
        status if status.is_success() => Ok(url),
        StatusCode::UNAUTHORIZED => bail!("the app cannot log in to servers with a password yet"),
        StatusCode::FORBIDDEN => bail!("add this address to RUSTREAD_HOSTS on the server"),
        StatusCode::NOT_FOUND => bail!("the server does not know that page"),
        status => bail!("the server answered {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustread::{db::Db, feed, server, users::User};

    #[test]
    fn prefers_https_unless_told_otherwise() {
        let urls = |input| -> Vec<String> {
            let urls = candidates(input).unwrap();
            urls.into_iter().map(Into::into).collect()
        };
        assert_eq!(
            urls(" rss.example/Sam "),
            ["https://rss.example/Sam", "http://rss.example/Sam"]
        );
        assert_eq!(urls("http://10.0.0.2:7878"), ["http://10.0.0.2:7878/"]);
        assert!(candidates("").is_err());
        assert!(candidates("file:///etc/passwd").is_err());
    }

    async fn serve(password: Option<String>) -> String {
        let people = vec![User::new("Sam", Db::in_memory().unwrap())];
        let app = server::App::new(feed::client().unwrap(), people, vec![], password);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tauri::async_runtime::spawn(server::serve(listener, app));
        address
    }

    #[test]
    fn checks_the_server() {
        tauri::async_runtime::block_on(async {
            let client = Client::builder().no_proxy().build().unwrap();
            let find = async |input: String| {
                let found = find_server(&client, &input).await;
                found.map(String::from).map_err(|e| e.to_string())
            };
            let open = serve(None).await;
            let sam = format!("http://{open}/Sam");
            assert_eq!(find(format!("{open}/Sam")).await.unwrap(), sam);
            let error = find(format!("{open}/Nobody")).await.unwrap_err();
            assert!(!error.is_empty());
            let locked = serve(Some("pw".into())).await;
            let error = find(format!("http://{locked}")).await.unwrap_err();
            assert!(error.contains("password"), "{error}");
            let error = find("http://127.0.0.1:1".into()).await.unwrap_err();
            assert!(error.contains("could not reach"), "{error}");
        });
    }
}
