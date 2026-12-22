use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;
use rustread::db::Db;
use rustread::users::{self, User};
use rustread::{feed, server};
use tokio::net::TcpListener;

/// A clean, simple feed reader that runs on your own computer.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Port to serve the reader on
    #[arg(long, default_value_t = 7878)]
    port: u16,

    /// Address to listen on. Set a password if others can reach it
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
    host: IpAddr,

    /// User name to log in with
    #[arg(long, env = "RUSTREAD_USER", default_value = "rustread")]
    user: String,

    /// Ask for this password. Better set through
    /// the environment, as other programs can see command lines
    #[arg(long, env = "RUSTREAD_PASSWORD", hide_env_values = true)]
    password: Option<String>,

    /// More people, as "name:password,name:password". Each gets their own feeds
    #[arg(
        long,
        env = "RUSTREAD_USERS",
        hide_env_values = true,
        default_value = ""
    )]
    #[arg(hide_default_value = true)]
    users: String,

    /// Without a password, a host name to accept besides localhost and IP addresses (repeatable)
    #[arg(long, value_name = "NAME")]
    allow_host: Vec<String>,

    /// Database file [default: in your user data directory]
    #[arg(long, value_name = "FILE")]
    db: Option<PathBuf>,

    /// Minutes between automatic refreshes; 0 turns them off
    #[arg(long, default_value_t = 30, value_name = "MINUTES")]
    refresh: u64,

    /// Do not open the browser on start
    #[arg(long)]
    no_open: bool,
}

fn default_db() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "rustread")
        .context("could not find your user data directory; use --db")?;
    std::fs::create_dir_all(dirs.data_dir())?;
    Ok(dirs.data_dir().join("rustread.db"))
}

/// Whether the port is taken by another copy of RustRead.
async fn already_running(url: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return false;
    };
    let Ok(response) = client.get(format!("{url}/api/ping")).send().await else {
        return false;
    };
    response.text().await.is_ok_and(|text| text == "rustread")
}

fn open_browser(url: &str) {
    if let Err(error) = open::that_detached(url) {
        eprintln!("Could not open a browser ({error}); go to {url} yourself.");
    }
}

/// Waits for Ctrl+C or, on Unix, for the SIGTERM that `docker stop` sends.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    // An empty variable means "not set", not "the empty password".
    let password = args.password.filter(|p| !p.is_empty());
    let name = users::check_name(args.user.trim())?;
    let others = users::parse_logins(&args.users)?;
    if !others.is_empty() && password.is_none() {
        bail!("with several users, {name} needs a password too");
    }
    if others.iter().any(|login| login.name == name) {
        bail!("the user {name} is listed twice");
    }

    let address = SocketAddr::new(args.host, args.port);
    let browse_ip = match args.host {
        ip if !ip.is_unspecified() => ip,
        IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
    };

    // Bind before touching the database, so a second launch changes nothing.
    let listener = match TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            let url = format!("http://{}", SocketAddr::new(browse_ip, args.port));
            if error.kind() == std::io::ErrorKind::AddrInUse && already_running(&url).await {
                println!("RustRead is already running at {url}");
                if !args.no_open {
                    open_browser(&url);
                }
                return Ok(());
            }
            return Err(error).with_context(|| format!("could not listen on {address}"));
        }
    };
    let url = format!(
        "http://{}",
        SocketAddr::new(browse_ip, listener.local_addr()?.port())
    );

    let path = args.db.map_or_else(default_db, Ok)?;
    let db = Db::open(&path).with_context(|| format!("could not open {}", path.display()))?;
    let mut people = vec![User::new(&name, password.clone(), db)];
    for login in others {
        let path = users::db_path(&path, &login.name);
        let db = Db::open(&path).with_context(|| format!("could not open {}", path.display()))?;
        people.push(User::new(&login.name, Some(login.password), db));
    }
    let app = server::App::new(feed::client()?, people, args.allow_host);
    let open_to_all = password.is_none() && !args.host.is_loopback();

    if args.refresh > 0 {
        let app = app.clone();
        let period = Duration::from_secs(args.refresh.saturating_mul(60));
        tokio::spawn(async move {
            loop {
                for user in &app.users {
                    match app.refresh(user).await {
                        Ok(done) if done.new_items > 0 => println!("{} new items", done.new_items),
                        Ok(_) => {}
                        Err(error) => eprintln!("refresh failed: {error:#}"),
                    }
                }
                tokio::time::sleep(period).await;
            }
        });
    }

    println!("RustRead is running at {url} (press Ctrl+C to stop)");
    println!("Your feeds are stored in {}", path.display());
    if open_to_all {
        println!(
            "Warning: no password is set; anyone who can reach {address} can use this reader."
        );
    }
    if !args.no_open {
        open_browser(&url);
    }

    tokio::select! {
        result = axum::serve(listener, server::router(app)) => result?,
        _ = stop_signal() => println!("Bye!"),
    }
    Ok(())
}
