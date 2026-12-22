//! The people sharing this reader. Each has a page and a database file of
//! their own. Picking a person is a convenience, not a login.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::db::Db;

pub struct User {
    /// As shown on screen. Addresses and file names ignore its case.
    pub name: String,
    pub db: Db,
    /// Held while refreshing, so that runs do not overlap.
    pub refreshing: tokio::sync::Mutex<()>,
}

impl User {
    pub fn new(name: &str, db: Db) -> Self {
        Self {
            name: name.to_owned(),
            db,
            refreshing: Default::default(),
        }
    }
}

/// Parses `Name,Name`. Names become part of addresses and file names, so be
/// strict about them.
pub fn parse_names(list: &str) -> Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if name.contains(':') {
            // Formerly `name:password`; do not print it.
            bail!("list only the names of the users, without passwords");
        }
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if !name.chars().all(valid) {
            bail!("user names can only contain letters a-z, digits, '-' and '_', not {name:?}");
        }
        if name.eq_ignore_ascii_case("api") {
            bail!("the user name {name:?} is reserved");
        }
        if names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
            bail!("the user {name} is listed twice");
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

/// Where a person's feeds are kept: `rustread-alex.db` beside `rustread.db`.
fn db_path(main: &Path, name: &str) -> PathBuf {
    let stem = main.file_stem().unwrap_or_default().to_string_lossy();
    main.with_file_name(format!("{stem}-{}.db", name.to_lowercase()))
}

/// Opens everyone's database. Without names there is a single nameless user
/// of the `main` file. When names are first given, that file becomes the first
/// person's, so they keep the feeds collected so far.
pub fn open(main: &Path, names: &[String]) -> Result<Vec<User>> {
    let open =
        |path: &Path| Db::open(path).with_context(|| format!("could not open {}", path.display()));
    let Some(first) = names.first() else {
        return Ok(vec![User::new("", open(main)?)]);
    };
    let first = db_path(main, first);
    if main.exists() && !first.exists() {
        drop(open(main)?); // merges the write-ahead log into the file
        std::fs::rename(main, &first)
            .with_context(|| format!("could not rename {}", main.display()))?;
    }
    names
        .iter()
        .map(|name| Ok(User::new(name, open(&db_path(main, name))?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names() {
        assert_eq!(parse_names(" Sam, alex,").unwrap(), ["Sam", "alex"]);
        assert!(parse_names("").unwrap().is_empty());
        for bad in ["../x", "a b", "alex,ALEX", "API", "<b>"] {
            assert!(parse_names(bad).is_err(), "{bad}");
        }
        let error = parse_names("alex:secret").unwrap_err().to_string();
        assert!(!error.contains("secret"));
    }

    #[test]
    fn the_first_person_takes_over_existing_feeds_once() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("rustread.db");
        let names = |list| parse_names(list).unwrap();
        let count = |user: &User| user.db.feeds().unwrap().len();

        let alone = open(&main, &[]).unwrap();
        alone[0]
            .db
            .add_feed("https://x.example/", "X", None)
            .unwrap();
        drop(alone);

        let both = open(&main, &names("Sam,Alex")).unwrap();
        assert_eq!((count(&both[0]), count(&both[1])), (1, 0));
        drop(both);
        assert!(!main.exists());

        // Changing the order later does not mix people up.
        let both = open(&main, &names("alex,sam")).unwrap();
        assert_eq!((count(&both[0]), count(&both[1])), (0, 1));
    }
}
