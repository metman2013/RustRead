# RustRead

A clean, simple feed reader in the spirit of Google Reader. It is a single
program you host with Docker, or run on your own computer (Linux or
Windows), and read in your browser. Your feeds live in one SQLite file.

- RSS, Atom and JSON Feed; just type a website's address and it finds the feed
- WEBTOON comics: paste the link of a series or any episode to follow it
- Several people, each with their own page and feeds
- Folders, stars, search, unread counts
- Google Reader's keyboard shortcuts (`j`, `k`, `s`, `m`, `v`, ... press `?`)
- OPML import and export, to move in from or out to other readers
- Import of bookmarks: export them from your browser as HTML, and choose from the
  feeds that RustRead finds on those websites
- Light and dark, chosen per person or following the device; desktop and phone layouts

## Host it with Docker

Download [`compose.yaml`](compose.yaml) and put the settings you want in a file
named `.env` beside it, all of them optional:

```
RUSTREAD_USERS=Sam,Alex
RUSTREAD_HOSTS=rss.example.com
RUSTREAD_PASSWORD=pick-a-long-one
```

Then run `docker compose up -d` and open `http://<your server>:7878`.

- **`RUSTREAD_USERS`**: people to have from the start; more can be added in the
  browser at any time. Taking someone out here does not remove them; it only
  allows removing them in the browser.
- **`RUSTREAD_HOSTS`**: the name you reach it by, if not an IP address.
- **`RUSTREAD_PASSWORD`**: one password for everybody. **Without it, anyone who
  can reach the server can read and change everything**, so keep it to a network
  you trust.

### Who is reading

The first visit asks for your name, or lets you read alone without one. After
that the start page asks who is reading, and is also where people are added and
removed. Everyone has their own feeds at `/Sam/`, `/Alex/` and so on, but
**anyone can open anyone's page and add or remove people**. Someone removed gets
their feeds back when added again by the same name. If you started alone, **Share**
at the top of the sidebar gives you a name and keeps your feeds.

### Install it like an app

RustRead can be installed from the browser, with its own icon and window. Open
your own page first, as that is where the app will start.

- **Android, Windows and Linux** (Chrome or Edge): choose **Install app** at the
  bottom of the sidebar, or in the browser's menu. This needs an `https://`
  address; see [A proper address](#a-proper-address). `http://localhost` works too.
- **iPhone and iPad**: in the Share menu, choose **Add to Home Screen**.

It updates together with the server, and needs to reach it to work.

### Deleting feeds

Point at a feed or folder in the sidebar and press the **✕** beside it, or open it
and choose **Delete** at the top. Deleting a folder deletes all feeds in it.

### Private feeds

For a feed that needs a login, put it in the address when subscribing, such as
`https://name:token@git.example.com/name/project.rss` for a private repository on
Gitea. Use an access token that can only read, as it is stored in the database.
RustRead sends it to that server only, and leaves it out of what it shows and
exports. Subscribing again with another token replaces it.

### Updating

Everything is kept in the `rustread-data` volume, so updating is safe:
`docker compose pull && docker compose up -d`.

### Portainer

Under **Stacks > Add stack**, name the stack `rustread`, choose **Web editor**,
paste this with your own host name if you have one, and deploy:

```yaml
services:
  rustread:
    image: ghcr.io/metman2013/rustread:latest
    ports:
      - "7878:7878"
    environment:
      RUSTREAD_HOSTS: rss.example.com
    volumes:
      - rustread-data:/data
    restart: unless-stopped

volumes:
  rustread-data:
```

To update, open the stack's **Editor** tab and choose **Update the stack** with
**Re-pull image** turned on.

### A proper address

Put a reverse proxy such as [Caddy](https://caddyserver.com)
in front. This one only lets the local network in:

```
rss.example.com {
    @outside not remote_ip private_ranges
    abort @outside
    reverse_proxy <your server>:7878
}
```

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
| `--users <NAMES>` | People to have from the start, as `Name,Name` |
| `--allow-host <NAME>` | Without a password, also answer to this host name |

## Desktop and Android app

The app in `app/` is a window on RustRead. On first start it asks for the
address of your server, such as `rss.example.com` or `rss.example.com/Sam`, and
from then on opens it directly. It can also run its own reader on the device,
separate from the server. **Server** in the sidebar switches between the two.

Download it for Linux, Windows and Android from the
[releases](https://github.com/metman2013/RustRead/releases). To build it with your
server filled in, set the repository variable `RUSTREAD_DEFAULT_SERVER` in the
GitHub Actions settings; it ends up readable in the app.

Servers with a `RUSTREAD_PASSWORD` do not work in the app yet.

## Accessibility

RustRead aims to meet [WCAG 2.2](https://www.w3.org/TR/WCAG22/) level AA, which
includes WCAG 2.1 AA, the standard used for the ADA. Everything works with the
keyboard alone, and with screen readers in mind: items are headings, so they can
be skipped through.

- **Shortcuts** in the sidebar lists the keys, and can turn them off if they get
  in the way of speech input.
- Text can be enlarged in the browser, and in the desktop app with `Ctrl` or
  `Cmd` and `+`, `-` or `0`. On Android, pinch or use the system's font size.
- Articles are shown as their authors wrote them, so pictures may lack a
  description. RustRead then says so.

Every change is checked automatically, but that cannot find everything. Please
[report](https://github.com/metman2013/RustRead/issues) what gets in your way.

## Use it from other programs

A dashboard or script can read what the page itself uses, for example
`http://<your server>:7878/Sam/api/items?unread=true`:

- **`api/items`** lists the newest items: `title`, `feed_title`, `url`, `published`
  and so on. `image` is a picture from the item, or `null`. Narrow it down
  with `unread=true`, `starred=true`, `feed=<id>`, `folder=<name>` or `q=<words>`.
- **`api/feeds`** lists the feeds.
- **`api/webtoon-image?url=<image>`** passes on images of WEBTOON, which browsers may
  block on other websites. Add `?type=f218_218` to the image's address for a small
  square one. Other images can be used directly.

With a password, send it as HTTP Basic authentication with any user name, from the
program's own server so that it never reaches the browser. If you read alone, leave
out the name. These addresses may change between builds.

## Develop

```sh
cargo test
cargo clippy --all-targets
```

- `src/feed.rs`: fetching, parsing, sanitizing and discovering feeds
- `src/db.rs`: SQLite storage
- `src/opml.rs`: import and export
- `src/users.rs`: the people sharing it; each has a database of their own
- `src/server.rs`: HTTP API
- `web/`: the interface, plain HTML, CSS and JavaScript compiled into the program
- `app/`: the desktop and Android app, a separate [Tauri](https://tauri.app) project
- `tests/app.rs`: end-to-end tests against a local website
- `tests/accessibility/`: checks all pages in Chrome, after `cargo build`, with
  `npm ci` and `npm test`

### Releasing

Every change on `main` is tested and published as the next build: the container
image and a release with the apps. There are no versions to choose. The bottom of
the sidebar shows which build is running.

The Android app is signed with a key of its own, made once with `keytool`, which
comes with any Java JDK:

```bash
keytool -genkeypair -keystore rustread-release.jks -alias rustread -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=RustRead"
```

It is only included in builds if there are two repository secrets:
`ANDROID_KEYSTORE_BASE64`, that file in base64, and `ANDROID_KEYSTORE_PASSWORD`.
Keep the file and password safe: without them everyone has to reinstall the app.
