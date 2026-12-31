//! SQLite storage for feeds and items.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params, params_from_iter};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::feed::{ParsedFeed, cover, has_login, public_address};

const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE feeds (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    url           TEXT NOT NULL UNIQUE,
    site_url      TEXT,
    title         TEXT NOT NULL,
    custom_title  TEXT,
    folder        TEXT,
    etag          TEXT,
    last_modified TEXT,
    last_error    TEXT
);
CREATE TABLE items (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    feed_id   INTEGER NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
    guid      TEXT NOT NULL,
    url       TEXT,
    title     TEXT NOT NULL,
    author    TEXT,
    content   TEXT NOT NULL,
    text      TEXT NOT NULL,
    published INTEGER NOT NULL,
    read      INTEGER NOT NULL DEFAULT 0,
    starred   INTEGER NOT NULL DEFAULT 0,
    UNIQUE (feed_id, guid)
);
CREATE INDEX items_by_date ON items (published DESC, id DESC);
CREATE INDEX items_by_feed ON items (feed_id, read);
CREATE INDEX items_starred ON items (starred) WHERE starred = 1;
";

/// Came later. Versions that do not know these tables can still use the database.
const LATER_TABLES: &str = "
    CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS panels (url TEXT PRIMARY KEY, blank INTEGER NOT NULL) WITHOUT ROWID;
";

/// The database in the user's data directory, which is created if necessary.
pub fn default_path() -> Result<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", "rustread")
        .context("could not find your user data directory")?;
    std::fs::create_dir_all(dirs.data_dir())?;
    Ok(dirs.data_dir().join("rustread.db"))
}

pub struct Db(Mutex<Connection>);

#[derive(Debug, Clone, Serialize)]
pub struct Feed {
    pub id: i64,
    /// Without any login, which only [`Db::sources`] gives away.
    pub url: String,
    pub site_url: Option<String>,
    pub title: String,
    pub folder: Option<String>,
    pub last_error: Option<String>,
    pub unread: i64,
}

/// What the fetcher needs to know to refresh a feed.
#[derive(Debug, Clone)]
pub struct FeedSource {
    pub id: i64,
    pub url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemSummary {
    pub id: i64,
    pub feed_id: i64,
    pub feed_title: String,
    pub url: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub snippet: String,
    /// The address of a picture in it.
    pub image: Option<String>,
    pub published: i64,
    pub read: bool,
    pub starred: bool,
}

/// Selects a set of items. Shared by listing and "mark all as read", so both
/// always agree on what is in view.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub feed: Option<i64>,
    pub folder: Option<String>,
    pub starred: bool,
    pub unread: bool,
    pub q: Option<String>,
}

impl Filter {
    fn to_sql(&self) -> (String, Vec<Box<dyn ToSql>>) {
        let mut sql = String::from("1 = 1");
        let mut args: Vec<Box<dyn ToSql>> = Vec::new();
        if let Some(feed) = self.feed {
            sql.push_str(" AND i.feed_id = ?");
            args.push(Box::new(feed));
        }
        if let Some(folder) = &self.folder {
            sql.push_str(" AND i.feed_id IN (SELECT id FROM feeds WHERE folder = ?)");
            args.push(Box::new(folder.clone()));
        }
        if self.starred {
            sql.push_str(" AND i.starred = 1");
        }
        if self.unread {
            sql.push_str(" AND i.read = 0");
        }
        for word in self.q.as_deref().unwrap_or("").split_whitespace() {
            sql.push_str(" AND (i.title LIKE ? ESCAPE '\\' OR i.text LIKE ? ESCAPE '\\')");
            let escaped = word
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let pattern = format!("%{escaped}%");
            args.push(Box::new(pattern.clone()));
            args.push(Box::new(pattern));
        }
        (sql, args)
    }
}

/// Position of the last item of a page: `(published, id)`. Unlike an offset it
/// stays correct when items are marked read or arrive while scrolling.
pub type Cursor = (i64, i64);

fn feed_from_row(row: &Row) -> rusqlite::Result<Feed> {
    Ok(Feed {
        id: row.get(0)?,
        url: public_address(&row.get::<_, String>(1)?),
        site_url: row.get(2)?,
        title: row.get(3)?,
        folder: row.get(4)?,
        last_error: row.get(5)?,
        unread: row.get(6)?,
    })
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self(Mutex::new(Self::connect(path)?)))
    }

    /// Moves the file while others keep using it; they wait until it is done.
    pub fn move_file(&self, from: &Path, to: &Path) -> Result<()> {
        if to.exists() {
            bail!("{} already exists", to.display());
        }
        let mut conn = self.conn();
        // Closing merges the write-ahead log into the file. An open file could
        // not be moved on Windows.
        let open = std::mem::replace(&mut *conn, Connection::open_in_memory()?);
        if let Err((open, error)) = open.close() {
            *conn = open;
            return Err(error.into());
        }
        let moved = std::fs::rename(from, to);
        *conn = Self::connect(if moved.is_ok() { to } else { from })?;
        moved.with_context(|| format!("could not rename {}", from.display()))
    }

    fn connect(path: &Path) -> Result<Connection> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self> {
        Ok(Self(Mutex::new(Self::init(Connection::open_in_memory()?)?)))
    }

    fn init(mut conn: Connection) -> Result<Connection> {
        conn.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            SCHEMA_VERSION => {}
            0 => {
                let tx = conn.transaction()?;
                tx.execute_batch(SCHEMA)?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
                tx.commit()?;
            }
            v => bail!("the database was created by a newer version of RustRead (schema {v})"),
        }
        conn.execute_batch(LATER_TABLES)?;
        Ok(conn)
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic mid-transaction rolls back, so a poisoned lock is still usable.
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn feeds(&self) -> Result<Vec<Feed>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT f.id, f.url, f.site_url, COALESCE(f.custom_title, f.title) AS name,
                    f.folder, f.last_error,
                    (SELECT COUNT(*) FROM items i WHERE i.feed_id = f.id AND i.read = 0)
             FROM feeds f ORDER BY name COLLATE NOCASE, f.id",
        )?;
        let feeds = stmt.query_map([], feed_from_row)?;
        Ok(feeds.collect::<rusqlite::Result<_>>()?)
    }

    /// Adds a feed. Returns its id and whether it is new. One that exists takes
    /// over the login in the address, if any.
    pub fn add_feed(&self, url: &str, title: &str, folder: Option<&str>) -> Result<(i64, bool)> {
        let conn = self.conn();
        let same = {
            let mut stmt = conn.prepare_cached("SELECT id, url FROM feeds")?;
            let known = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
            let known: Vec<(i64, String)> = known.collect::<rusqlite::Result<_>>()?;
            let wanted = public_address(url);
            known.into_iter().find(|(_, u)| public_address(u) == wanted)
        };
        if let Some((id, _)) = same {
            if Url::parse(url).is_ok_and(|url| has_login(&url)) {
                conn.execute("UPDATE feeds SET url = ?2 WHERE id = ?1", params![id, url])?;
            }
            return Ok((id, false));
        }
        let added = conn.execute(
            "INSERT INTO feeds (url, title, folder) VALUES (?1, ?2, ?3) ON CONFLICT (url) DO NOTHING",
            params![url, title, non_empty(folder)],
        )?;
        let id = conn.query_row("SELECT id FROM feeds WHERE url = ?1", [url], |r| r.get(0))?;
        Ok((id, added == 1))
    }

    /// Renames or moves a feed. `None` leaves a field alone; an empty title
    /// restores the feed's own title and an empty folder means "no folder".
    pub fn edit_feed(&self, id: i64, title: Option<&str>, folder: Option<&str>) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE feeds SET custom_title = CASE WHEN ?2 THEN ?3 ELSE custom_title END,
                              folder = CASE WHEN ?4 THEN ?5 ELSE folder END
             WHERE id = ?1",
            params![
                id,
                title.is_some(),
                non_empty(title),
                folder.is_some(),
                non_empty(folder)
            ],
        )?;
        Ok(changed == 1)
    }

    pub fn delete_feed(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM feeds WHERE id = ?1", [id])?
            == 1)
    }

    /// Deletes all of these feeds that exist, or none if something goes wrong.
    pub fn delete_feeds(&self, ids: &[i64]) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut deleted = 0;
        for id in ids {
            deleted += tx.execute("DELETE FROM feeds WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(deleted)
    }

    pub fn sources(&self) -> Result<Vec<FeedSource>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached("SELECT id, url, etag, last_modified FROM feeds")?;
        let rows = stmt.query_map([], |r| {
            Ok(FeedSource {
                id: r.get(0)?,
                url: r.get(1)?,
                etag: r.get(2)?,
                last_modified: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records the outcome of a refresh that brought no new content.
    pub fn set_feed_error(&self, id: i64, error: Option<&str>) -> Result<()> {
        self.conn().execute(
            "UPDATE feeds SET last_error = ?2 WHERE id = ?1",
            params![id, error],
        )?;
        Ok(())
    }

    /// Stores a freshly fetched feed. Returns the number of new items. Items
    /// already known are updated in place and keep their read/starred state.
    pub fn store(
        &self,
        feed_id: i64,
        feed: &ParsedFeed,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE feeds SET title = COALESCE(?2, title), site_url = ?3, etag = ?4,
                              last_modified = ?5, last_error = NULL WHERE id = ?1",
            params![feed_id, feed.title, feed.site_url, etag, last_modified],
        )?;
        if updated == 0 {
            return Ok(0); // unsubscribed while the fetch was in flight
        }
        let mut new = 0;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO items (feed_id, guid, url, title, author, content, text, published)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT (feed_id, guid) DO NOTHING",
            )?;
            let mut update = tx.prepare_cached(
                "UPDATE items SET url = ?3, title = ?4, author = ?5, content = ?6, text = ?7
                 WHERE feed_id = ?1 AND guid = ?2 AND (title <> ?4 OR content <> ?6 OR url IS NOT ?3)",
            )?;
            for i in &feed.items {
                let inserted = insert.execute(params![
                    feed_id,
                    i.guid,
                    i.url,
                    i.title,
                    i.author,
                    i.content,
                    i.text,
                    i.published
                ])?;
                if inserted == 0 {
                    update.execute(params![
                        feed_id, i.guid, i.url, i.title, i.author, i.content, i.text
                    ])?;
                }
                new += inserted;
            }
        }
        tx.commit()?;
        Ok(new)
    }

    pub fn items(
        &self,
        filter: &Filter,
        before: Option<Cursor>,
        limit: u32,
    ) -> Result<Vec<ItemSummary>> {
        let (mut clause, mut args) = filter.to_sql();
        if let Some((published, id)) = before {
            clause.push_str(" AND (i.published, i.id) < (?, ?)");
            args.push(Box::new(published));
            args.push(Box::new(id));
        }
        args.push(Box::new(limit));
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT i.id, i.feed_id, COALESCE(f.custom_title, f.title), i.url, i.title, i.author,
                    substr(i.text, 1, 200), i.published, i.read, i.starred,
                    i.content
             FROM items i JOIN feeds f ON f.id = i.feed_id
             WHERE {clause} ORDER BY i.published DESC, i.id DESC LIMIT ?"
        ))?;
        let mut panel = conn.prepare_cached("SELECT 1 FROM panels WHERE url = ?1 AND blank")?;
        let blank = std::cell::RefCell::new(&mut panel);
        let blank = |url: &str| blank.borrow_mut().exists([url]).unwrap_or(false);
        let rows = stmt.query_map(params_from_iter(args), |r| {
            Ok(ItemSummary {
                id: r.get(0)?,
                feed_id: r.get(1)?,
                feed_title: r.get(2)?,
                url: r.get(3)?,
                title: r.get(4)?,
                author: r.get(5)?,
                snippet: r.get(6)?,
                image: cover(r.get_ref(10)?.as_str()?, blank),
                published: r.get(7)?,
                read: r.get(8)?,
                starred: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What the latest episodes on WEBTOON contain.
    pub fn webtoon_contents(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT content FROM items WHERE url LIKE 'https://www.webtoons.com/%'
             ORDER BY published DESC LIMIT 500",
        )?;
        let contents = stmt.query_map([], |r| r.get(0))?;
        Ok(contents.collect::<rusqlite::Result<_>>()?)
    }

    pub fn unchecked_panels(&self, mut panels: Vec<String>) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut known = conn.prepare_cached("SELECT 1 FROM panels WHERE url = ?1")?;
        panels.sort();
        panels.dedup();
        let mut unchecked = Vec::new();
        for panel in panels {
            if !known.exists([&panel])? {
                unchecked.push(panel);
            }
        }
        Ok(unchecked)
    }

    pub fn set_panel(&self, url: &str, blank: bool) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO panels (url, blank) VALUES (?1, ?2)",
            params![url, blank],
        )?;
        Ok(())
    }

    pub fn item_content(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .conn()
            .query_row("SELECT content FROM items WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn newest_item_id(&self) -> Result<i64> {
        Ok(self
            .conn()
            .query_row("SELECT COALESCE(MAX(id), 0) FROM items", [], |r| r.get(0))?)
    }

    pub fn set_item(&self, id: i64, read: Option<bool>, starred: Option<bool>) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE items SET read = COALESCE(?2, read), starred = COALESCE(?3, starred)
             WHERE id = ?1",
            params![id, read, starred],
        )?;
        Ok(changed == 1)
    }

    /// Marks everything matching `filter` as read, except items newer than
    /// `up_to`, which the user has not been shown yet.
    pub fn mark_read(&self, filter: &Filter, up_to: i64) -> Result<usize> {
        let (clause, mut args) = filter.to_sql();
        args.push(Box::new(up_to));
        Ok(self.conn().execute(
            &format!("UPDATE items AS i SET read = 1 WHERE {clause} AND i.read = 0 AND i.id <= ?"),
            params_from_iter(args),
        )?)
    }
}
