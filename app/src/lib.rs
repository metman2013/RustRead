//! The desktop and Android app: a window on a RustRead server, which is either
//! one hosted elsewhere or one the app runs itself on this device.

mod connect;

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Url;
use rustread::users::People;
use rustread::{db, feed, server};
use serde::{Deserialize, Serialize};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;
use tokio::net::TcpListener;

/// By this the server's pages know to offer the way back to the setup page.
const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (compatible) AppleWebKit/537.36 RustReadApp/",
    env!("CARGO_PKG_VERSION")
);
/// Where that link leads. The name can never exist, so it cannot clash.
const SETUP_HOST: &str = "rustread.invalid";

/// Browsers can enlarge the text of any page, but a webview does not by itself.
/// Pages of a server may not call the app, so this asks by opening an address.
const ZOOM_KEYS: &str = r#"
addEventListener('keydown', event => {
  if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
  const zoom = { '+': 'in', '=': 'in', '-': 'out', '0': 'reset' }[event.key];
  if (!zoom) return;
  event.preventDefault();
  location.href = 'https://rustread.invalid/zoom/' + zoom;
});
"#;

/// Preferred, so that the page keeps its settings between launches.
const LOCAL_PORT: u16 = 7879;
const REFRESH_PERIOD: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Server,
    Device,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    /// `None` until the first choice.
    mode: Option<Mode>,
    /// The hosted server, remembered while running on this device.
    server: String,
    /// How much larger than normal to show everything.
    #[serde(default = "normal_size")]
    zoom: f64,
}

fn normal_size() -> f64 {
    1.0
}

impl Default for Settings {
    fn default() -> Self {
        // Builds can come with their owner's server filled in.
        let server = option_env!("RUSTREAD_DEFAULT_SERVER").unwrap_or_default();
        Self {
            mode: None,
            server: server.to_owned(),
            zoom: normal_size(),
        }
    }
}

struct Shell {
    settings_file: PathBuf,
    settings: Mutex<Settings>,
    /// The setup page's own address, which differs between systems.
    setup_page: Mutex<Option<Url>>,
    /// The server on screen; links to anywhere else open in the browser.
    server: Mutex<Option<Url>>,
    /// The server on this device, once started.
    device: tokio::sync::Mutex<Option<Url>>,
}

impl Shell {
    fn save(&self, settings: Settings) -> Result<()> {
        std::fs::write(&self.settings_file, serde_json::to_vec_pretty(&settings)?)
            .context("could not save the settings")?;
        *self.settings.lock().unwrap() = settings;
        Ok(())
    }
}

type CommandResult<T = ()> = Result<T, String>;

/// The first thing the setup page asks for. Only now is its address known: on
/// Android the window does not exist until the app has started, and it can only
/// be asked from another thread, hence `async`.
#[tauri::command]
async fn settings(window: WebviewWindow, shell: State<'_, Shell>) -> CommandResult<Settings> {
    let mut page = window.url().map_err(|e| e.to_string())?;
    page.set_fragment(None);
    *shell.setup_page.lock().unwrap() = Some(page);
    Ok(shell.settings.lock().unwrap().clone())
}

/// Opens a hosted server.
#[tauri::command]
async fn connect(server: String, window: WebviewWindow, shell: State<'_, Shell>) -> CommandResult {
    let open = async {
        let url = connect::find_server(&feed::client()?, &server).await?;
        let settings = shell.settings.lock().unwrap().clone();
        shell.save(Settings {
            mode: Some(Mode::Server),
            server: url.to_string(),
            ..settings
        })?;
        show(&window, &shell, url)
    };
    open.await.map_err(|e| e.to_string())
}

/// Opens the server on this device, starting it if necessary.
#[tauri::command]
async fn run_here(app: AppHandle, window: WebviewWindow, shell: State<'_, Shell>) -> CommandResult {
    let open = async {
        let mut device = shell.device.lock().await;
        let url = match &*device {
            Some(url) => url.clone(),
            None => device.insert(start_server(&app).await?).clone(),
        };
        let settings = shell.settings.lock().unwrap().clone();
        shell.save(Settings {
            mode: Some(Mode::Device),
            ..settings
        })?;
        show(&window, &shell, url)
    };
    open.await.map_err(|e| format!("{e:#}"))
}

fn show(window: &WebviewWindow, shell: &Shell, url: Url) -> Result<()> {
    *shell.server.lock().unwrap() = Some(url.clone());
    Ok(window.navigate(url)?)
}

async fn start_server(app: &AppHandle) -> Result<Url> {
    // On a computer, share the feeds with the stand-alone program.
    let path = if cfg!(mobile) {
        let folder = app.path().app_data_dir()?;
        std::fs::create_dir_all(&folder)?;
        folder.join("rustread.db")
    } else {
        db::default_path()?
    };
    let listener = match TcpListener::bind(("127.0.0.1", LOCAL_PORT)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind(("127.0.0.1", 0)).await?,
    };
    let url = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let people = People::open(&path, &[])?;
    if people.all().is_empty() {
        people.start_alone()?; // on a personal device, do not ask who is reading
    }
    let reader = server::App::new(feed::client()?, people, vec![], None);
    tauri::async_runtime::spawn(reader.clone().keep_refreshing(REFRESH_PERIOD));
    tauri::async_runtime::spawn(server::serve(listener, reader));
    Ok(url)
}

/// The next size after a [zoom key](ZOOM_KEYS).
fn zoomed(zoom: f64, change: &str) -> f64 {
    let step = match change {
        "in" => 0.1,
        "out" => -0.1,
        _ => return normal_size(),
    };
    ((zoom + step) * 10.0).round().clamp(5.0, 30.0) / 10.0
}

/// Decides whether a link may load in the window.
fn may_navigate(app: &AppHandle, url: &Url) -> bool {
    let shell = app.state::<Shell>();
    if url.host_str() == Some(SETUP_HOST) {
        if let Some(change) = url.path().strip_prefix("/zoom/") {
            let mut settings = shell.settings.lock().unwrap().clone();
            settings.zoom = zoomed(settings.zoom, change);
            let zoom = settings.zoom;
            if let Err(error) = shell.save(settings) {
                eprintln!("{error:#}");
            }
            if let Some(window) = app.get_webview_window("main") {
                tauri::async_runtime::spawn(async move { window.set_zoom(zoom) });
            }
            return false;
        }
        let page = shell.setup_page.lock().unwrap().clone();
        if let (Some(mut page), Some(window)) = (page, app.get_webview_window("main")) {
            page.set_fragment(Some("choose"));
            // Not from within the handler, which is still deciding on this link.
            tauri::async_runtime::spawn(async move { window.navigate(page) });
        }
        return false;
    }
    let same = |other: &Mutex<Option<Url>>| {
        let other = other.lock().unwrap();
        other.as_ref().is_some_and(|other| {
            (other.scheme(), other.host_str(), other.port())
                == (url.scheme(), url.host_str(), url.port())
        })
    };
    // Until the setup page's address is known, it is the only thing loading.
    let is_download = url.path().ends_with("/api/opml");
    if shell.setup_page.lock().unwrap().is_none()
        || same(&shell.setup_page)
        || (same(&shell.server) && !is_download)
        || url.scheme() == "about"
    {
        return true;
    }
    open_outside(app, url);
    false
}

fn open_outside(app: &AppHandle, url: &Url) {
    if matches!(url.scheme(), "http" | "https" | "mailto")
        && let Err(error) = app.opener().open_url(url.as_str(), None::<&str>)
    {
        eprintln!("could not open {url}: {error}");
    }
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let folder = app.path().app_config_dir()?;
    std::fs::create_dir_all(&folder)?;
    let settings_file = folder.join("settings.json");
    let saved = std::fs::read(&settings_file).ok();
    let settings = saved.and_then(|json| serde_json::from_slice(&json).ok());
    let settings: Settings = settings.unwrap_or_default();
    #[cfg(desktop)]
    let zoom = settings.zoom;
    app.manage(Shell {
        settings_file,
        settings: Mutex::new(settings),
        setup_page: Mutex::default(),
        server: Mutex::default(),
        device: Default::default(),
    });

    let (links, popups) = (app.handle().clone(), app.handle().clone());
    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .user_agent(USER_AGENT)
        .on_navigation(move |url| may_navigate(&links, url))
        .on_new_window(move |url, _| {
            open_outside(&popups, &url);
            NewWindowResponse::Deny
        });
    #[cfg(desktop)]
    let window = window
        .title("RustRead")
        .inner_size(1100.0, 760.0)
        .initialization_script(ZOOM_KEYS);
    let window = window.build()?;
    // Android enlarges text itself, following the system's setting.
    #[cfg(desktop)]
    window.set_zoom(zoom)?;
    #[cfg(mobile)]
    let _ = window;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(setup)
        .invoke_handler(tauri::generate_handler![settings, connect, run_here])
        .run(tauri::generate_context!())
        .expect("could not start RustRead");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_can_be_enlarged() {
        assert_eq!(zoomed(1.0, "in"), 1.1);
        assert_eq!(zoomed(1.1, "out"), 1.0);
        assert_eq!(zoomed(3.0, "in"), 3.0);
        assert_eq!(zoomed(0.5, "out"), 0.5);
        assert_eq!(zoomed(2.0, "reset"), 1.0);
        // Settings from before there was a zoom.
        let old: Settings = serde_json::from_str(r#"{"mode":"device","server":""}"#).unwrap();
        assert_eq!(old.zoom, 1.0);
    }
}
