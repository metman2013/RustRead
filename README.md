# RustRead

A clean, simple feed reader in the spirit of Google Reader. It is a single
program that runs on your own computer (Linux, macOS or Windows) and opens in
your browser. No account, no cloud: your feeds live in one SQLite file.

- RSS, Atom and JSON Feed; just type a website's address and it finds the feed
- Folders, stars, search, unread counts
- Google Reader's keyboard shortcuts (`j`, `k`, `s`, `m`, `v`, ... press `?`)
- OPML import and export, to move in from or out to other readers
- Light and dark, desktop and phone layouts

## Run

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
| `--allow-host <NAME>` | Also answer to this host name |

### Reading on your phone

Start with `--host 0.0.0.0` and open `http://<your computer's IP>:7878` on the
phone. **There is no login**, so only do this on a network you trust, never on
the open internet.

## Develop

```sh
cargo test
cargo clippy --all-targets
```

- `src/feed.rs`: fetching, parsing, sanitizing and discovering feeds
- `src/db.rs`: SQLite storage
- `src/opml.rs`: import and export
- `src/server.rs`: HTTP API
- `web/`: the interface, plain HTML, CSS and JavaScript compiled into the program
- `tests/app.rs`: end-to-end tests against a local website
