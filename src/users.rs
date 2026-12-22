//! The people sharing this reader. Each has a database file of their own, so
//! nobody's subscriptions or read items can end up in front of someone else.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::db::Db;

#[derive(Debug, Clone, PartialEq)]
pub struct Login {
    /// Lowercase; phones like to capitalize what people type.
    pub name: String,
    pub password: String,
}

pub struct User {
    pub name: String,
    /// Without a password there is no login. Only possible for a single user.
    pub password: Option<String>,
    pub db: Db,
    /// Held while refreshing, so that runs do not overlap.
    pub refreshing: tokio::sync::Mutex<()>,
}

impl User {
    pub fn new(name: &str, password: Option<String>, db: Db) -> Self {
        Self {
            name: name.to_lowercase(),
            password,
            db,
            refreshing: Default::default(),
        }
    }
}

/// Names become part of a file name, so be strict about them.
pub fn check_name(name: &str) -> Result<String> {
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || !name.chars().all(valid) {
        bail!("user names can only contain letters a-z, digits, '-' and '_', not {name:?}");
    }
    Ok(name.to_lowercase())
}

/// Parses `name:password,name:password`. Errors never repeat a password.
pub fn parse_logins(list: &str) -> Result<Vec<Login>> {
    let mut logins: Vec<Login> = Vec::new();
    for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let (name, password) = entry
            .split_once(':')
            .context("extra users must be written as name:password,name:password")?;
        let name = check_name(name.trim())?;
        if password.is_empty() {
            bail!("the user {name} needs a password");
        }
        if logins.iter().any(|l| l.name == name) {
            bail!("the user {name} is listed twice");
        }
        logins.push(Login {
            name,
            password: password.to_owned(),
        });
    }
    Ok(logins)
}

/// Where an extra user's feeds are kept: `rustread-alex.db` beside `rustread.db`.
pub fn db_path(main: &Path, name: &str) -> PathBuf {
    let stem = main.file_stem().unwrap_or_default().to_string_lossy();
    main.with_file_name(format!("{stem}-{name}.db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_logins() {
        let logins = parse_logins("Alex:a:b, sam:pw,").unwrap();
        let got: Vec<_> = logins
            .iter()
            .map(|l| (l.name.as_str(), l.password.as_str()))
            .collect();
        assert_eq!(got, [("alex", "a:b"), ("sam", "pw")]);
        assert!(parse_logins("").unwrap().is_empty());
    }

    #[test]
    fn rejects_bad_logins_without_leaking_passwords() {
        for bad in [
            "../x:secret",
            ":secret",
            "alex:secret,ALEX:secret",
            "secret",
        ] {
            let error = format!("{:#}", parse_logins(bad).unwrap_err());
            assert!(!error.contains("secret"), "{error}");
        }
        assert!(parse_logins("alex:").is_err());
    }

    #[test]
    fn each_user_has_a_file() {
        let path = db_path(Path::new("/data/rustread.db"), "alex");
        assert_eq!(path, Path::new("/data/rustread-alex.db"));
    }
}
