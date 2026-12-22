# RustRead

A clean, simple feed reader in the spirit of Google Reader. It is a single
program you host with Docker, or run on your own computer (Linux, macOS or
Windows), and read in your browser. Your feeds live in one SQLite file.

- RSS, Atom and JSON Feed; just type a website's address and it finds the feed
- WEBTOON comics: paste the link of a series or any episode to follow it
- Several users, each with their own feeds
- Folders, stars, search, unread counts
- Google Reader's keyboard shortcuts (`j`, `k`, `s`, `m`, `v`, ... press `?`)
- OPML import and export, to move in from or out to other readers
- Light and dark, desktop and phone layouts

## Host it with Docker

```sh
echo "RUSTREAD_PASSWORD=pick-a-long-one" > .env
docker compose up -d
```

Open `http://<your server>:7878` and log in as `rustread` with that password.

To share it, add lines like these to `.env` and run `docker compose up -d`
again. Everyone gets their own feeds, stars and read items:

```
RUSTREAD_USER=sam
RUSTREAD_USERS=alex:another-long-one,kim:a-third-one
```

`RUSTREAD_USER` renames the first user, who keeps the existing feeds. Extra
users' passwords cannot contain commas. Renaming an extra user starts them
afresh; removing one keeps their feeds on disk.

Everything is kept in the `rustread-data` volume, so rebuilding is safe. To
update, run `git pull && docker compose up -d --build`.

On the internet, put it behind a reverse proxy that provides HTTPS; otherwise
the password travels unencrypted. With [Caddy](https://caddyserver.com) that is
all of:

```
feeds.example.com {
    reverse_proxy localhost:7878
}
```

and changing the port in `compose.yaml` to `127.0.0.1:7878:7878`, so that the
proxy is the only way in.

## Run it on your computer

With [Rust](https://rustup.rs) installed:

```sh
cargo run --release
```

or `cargo install --path .` and then `rustread`. It opens
<http://127.0.0.1:7878>; starting it again just reopens that page.

| Option | Meaning |
| --- | --- |
| `--port <PORT>` | Port to use (default 7878) |
| `--db <FILE>` | Database file (default: your user data directory) |
| `--refresh <MINUTES>` | Time between refreshes (default 30, 0 for never) |
| `--no-open` | Do not open the browser |
| `--host <IP>` | Address to listen on (default 127.0.0.1) |
| `--password <PASSWORD>` | Ask for a password; better set as `RUSTREAD_PASSWORD` |
| `--user <NAME>` | Name to log in with (default `rustread`) |
| `--users <LIST>` | More people; better set as `RUSTREAD_USERS` |
| `--allow-host <NAME>` | Without a password, also answer to this host name |

## Develop

```sh
cargo test
cargo clippy --all-targets
```

- `src/feed.rs`: fetching, parsing, sanitizing and discovering feeds
- `src/db.rs`: SQLite storage
- `src/opml.rs`: import and export
- `src/users.rs`: who can log in; each user has a database of their own
- `src/server.rs`: HTTP API
- `web/`: the interface, plain HTML, CSS and JavaScript compiled into the program
- `tests/app.rs`: end-to-end tests against a local website
