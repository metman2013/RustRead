//! The people sharing this reader. Each has a page and a database file of
//! their own. Picking a person is a convenience, not a login.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use anyhow::{Context, Result, bail};

use crate::db::Db;

const MAX_NAME_LENGTH: usize = 40;

pub struct User {
    /// As shown on screen. Addresses and file names ignore its case.
    pub name: String,
    pub db: Arc<Db>,
    /// Held while refreshing, so that runs do not overlap.
    pub refreshing: tokio::sync::Mutex<()>,
}

impl User {
    pub fn new(name: &str, db: impl Into<Arc<Db>>) -> Self {
        Self {
            name: name.to_owned(),
            db: db.into(),
            refreshing: Default::default(),
        }
    }

    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

/// Names become part of addresses and file names, so be strict about them.
fn check_name(name: &str) -> Result<()> {
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() {
        bail!("enter a name");
    }
    if !name.chars().all(valid) {
        bail!("names can only contain letters a-z, digits, '-' and '_', not {name:?}");
    }
    if name.len() > MAX_NAME_LENGTH {
        bail!("names can have at most {MAX_NAME_LENGTH} letters");
    }
    // These are addresses of our own.
    if ["api", "people"]
        .iter()
        .any(|r| r.eq_ignore_ascii_case(name))
    {
        bail!("the name {name:?} is reserved");
    }
    Ok(())
}

/// Parses `Name,Name`.
pub fn parse_names(list: &str) -> Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if name.contains(':') {
            // Formerly `name:password`; do not print it.
            bail!("list only the names of the users, without passwords");
        }
        check_name(name)?;
        if has(&names, name) {
            bail!("the user {name} is listed twice");
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn has(names: &[String], name: &str) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Where a person's feeds are kept: `rustread-alex.db` beside `rustread.db`.
fn db_path(main: &Path, name: &str) -> PathBuf {
    let stem = main.file_stem().unwrap_or_default().to_string_lossy();
    main.with_file_name(format!("{stem}-{}.db", name.to_lowercase()))
}

fn open_db(path: &Path) -> Result<Db> {
    Db::open(path).with_context(|| format!("could not open {}", path.display()))
}

/// Everyone who reads here. There are three situations:
///
/// - nobody yet: a new installation, whose first visitor is asked for a name
/// - a single person without a name, who uses the `main` database
/// - people with names, listed in a file beside it
pub struct People {
    users: RwLock<Vec<Arc<User>>>,
    /// The `main` database; `None` if people cannot be changed.
    main: Option<PathBuf>,
    /// Those named in the settings, who would be back after a restart.
    fixed: Vec<String>,
}

/// A fixed set of people, for tests.
impl From<Vec<User>> for People {
    fn from(users: Vec<User>) -> Self {
        Self {
            users: RwLock::new(users.into_iter().map(Arc::new).collect()),
            main: None,
            fixed: Vec::new(),
        }
    }
}

impl People {
    /// Opens everyone's database: those in `fixed` and those added before. When
    /// there are names for the first time, the first person takes over the
    /// `main` file, so they keep the feeds collected so far.
    pub fn open(main: &Path, fixed: &[String]) -> Result<Self> {
        let list = list_path(main);
        let saved: Vec<String> = match std::fs::read(&list) {
            Ok(json) => serde_json::from_slice(&json)
                .with_context(|| format!("could not understand {}", list.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read {}", list.display()));
            }
        };
        for name in &saved {
            check_name(name).with_context(|| format!("in {}", list.display()))?;
        }
        let mut names = fixed.to_vec();
        for name in &saved {
            if !has(&names, name) {
                names.push(name.clone());
            }
        }
        let mut users = Vec::new();
        if let Some(first) = names.first() {
            let first = db_path(main, first);
            if saved.is_empty() && main.exists() && !first.exists() {
                open_db(main)?.move_file(main, &first)?;
            }
            for name in &names {
                users.push(User::new(name, open_db(&db_path(main, name))?));
            }
            if names != saved {
                save(main, &names)?;
            }
        } else if main.exists() {
            users.push(User::new("", open_db(main)?));
        }
        Ok(Self {
            main: Some(main.to_owned()),
            fixed: fixed.to_vec(),
            ..users.into()
        })
    }

    pub fn all(&self) -> Vec<Arc<User>> {
        let users = self.users.read();
        users.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Finds a person whatever the case; the nameless one is called "".
    pub fn find(&self, name: &str) -> Option<Arc<User>> {
        self.all().into_iter().find(|user| user.is(name))
    }

    fn change<T>(&self, change: impl FnOnce(&Path, &mut Vec<Arc<User>>) -> Result<T>) -> Result<T> {
        let Some(main) = &self.main else {
            bail!("people cannot be changed here");
        };
        let users = self.users.write();
        change(main, &mut users.unwrap_or_else(PoisonError::into_inner))
    }

    /// Starts a new installation for a single person without a name.
    pub fn start_alone(&self) -> Result<()> {
        self.change(|main, users| {
            match users.first() {
                None => users.push(Arc::new(User::new("", open_db(main)?))),
                Some(first) if first.name.is_empty() => {}
                Some(_) => bail!("there are people with names already"),
            }
            Ok(())
        })
    }

    /// Adds a person, who gets back the feeds of anyone of that name removed
    /// earlier. If somebody has been reading without a name, this names them.
    pub fn add(&self, name: &str) -> Result<()> {
        let name = name.trim();
        check_name(name)?;
        self.change(|main, users| {
            if users.iter().any(|user| user.is(name)) {
                bail!("there is already someone called {name}");
            }
            let path = db_path(main, name);
            if let Some(nameless) = users.iter().position(|user| user.name.is_empty()) {
                let db = users[nameless].db.clone();
                db.move_file(main, &path)?;
                if let Err(error) = save(main, &[name.to_owned()]) {
                    db.move_file(&path, main)?;
                    return Err(error);
                }
                users[nameless] = Arc::new(User::new(name, db));
                return Ok(());
            }
            let user = User::new(name, open_db(&path)?);
            let mut names = names(users);
            names.push(name.to_owned());
            save(main, &names)?;
            users.push(Arc::new(user));
            Ok(())
        })
    }

    /// Takes a person off the list. Their feeds stay on disk.
    pub fn remove(&self, name: &str) -> Result<()> {
        self.change(|main, users| {
            let Some(index) = users.iter().position(|user| user.is(name)) else {
                bail!("there is nobody called {name}");
            };
            if has(&self.fixed, name) {
                bail!(
                    "{name} is listed in the RUSTREAD_USERS setting; take them out there, \
                     restart RustRead, and then remove them here"
                );
            }
            if users.len() == 1 {
                bail!("somebody has to stay");
            }
            let mut names = names(users);
            names.remove(index);
            save(main, &names)?;
            users.remove(index);
            Ok(())
        })
    }
}

fn names(users: &[Arc<User>]) -> Vec<String> {
    users.iter().map(|user| user.name.clone()).collect()
}

fn list_path(main: &Path) -> PathBuf {
    let stem = main.file_stem().unwrap_or_default().to_string_lossy();
    main.with_file_name(format!("{stem}-people.json"))
}

/// Replaces the list in one step, so that a crash cannot leave half of it.
fn save(main: &Path, names: &[String]) -> Result<()> {
    let path = list_path(main);
    let new = path.with_extension("json.new");
    std::fs::write(&new, serde_json::to_vec(names)?)
        .and_then(|()| std::fs::rename(&new, &path))
        .with_context(|| format!("could not save {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(people: &People, name: &str) -> usize {
        people.find(name).unwrap().db.feeds().unwrap().len()
    }

    fn follow_something(people: &People, name: &str) {
        let user = people.find(name).unwrap();
        user.db.add_feed("https://x.example/", "X", None).unwrap();
    }

    #[test]
    fn parses_names() {
        assert_eq!(parse_names(" Sam, alex,").unwrap(), ["Sam", "alex"]);
        assert!(parse_names("").unwrap().is_empty());
        let long = "x".repeat(41);
        for bad in ["../x", "a b", "alex,ALEX", "API", "people", "<b>", &long] {
            assert!(parse_names(bad).is_err(), "{bad}");
        }
        let error = parse_names("alex:secret").unwrap_err().to_string();
        assert!(!error.contains("secret"));
    }

    #[test]
    fn the_first_person_takes_over_existing_feeds_once() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("rustread.db");
        let open = |list| People::open(&main, &parse_names(list).unwrap()).unwrap();

        let alone = open("");
        alone.start_alone().unwrap();
        follow_something(&alone, "");
        drop(alone);

        let both = open("Sam,Alex");
        assert_eq!((count(&both, "Sam"), count(&both, "Alex")), (1, 0));
        drop(both);
        assert!(!main.exists());

        // Changing the order later does not mix people up.
        let both = open("alex,sam");
        assert_eq!((count(&both, "Sam"), count(&both, "Alex")), (1, 0));
        assert_eq!(names(&both.all()), ["alex", "sam"]);
    }

    #[test]
    fn people_can_be_added_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("rustread.db");
        let open = |list| People::open(&main, &parse_names(list).unwrap()).unwrap();

        // Nobody is there, and looking does not change that.
        assert!(open("").all().is_empty());
        let people = open("");
        assert!(people.all().is_empty());
        people.start_alone().unwrap();
        follow_something(&people, "");

        // The first name goes to whoever was reading, even while in use.
        let before = people.find("").unwrap();
        people.add(" Sam ").unwrap();
        assert!(people.find("").is_none());
        assert_eq!(before.db.feeds().unwrap().len(), 1);
        people.add("Alex").unwrap();
        for bad in ["SAM", "", "a/b"] {
            assert!(people.add(bad).is_err(), "{bad}");
        }
        assert!(people.start_alone().is_err());
        drop((people, before));

        let people = open("");
        assert_eq!(names(&people.all()), ["Sam", "Alex"]);
        assert_eq!((count(&people, "Sam"), count(&people, "Alex")), (1, 0));

        // Somebody added again finds their feeds.
        people.remove("sam").unwrap();
        assert!(people.remove("Alex").is_err());
        drop(people);
        let people = open("");
        assert_eq!(names(&people.all()), ["Alex"]);
        people.add("Sam").unwrap();
        assert_eq!(count(&people, "Sam"), 1);
        drop(people);

        // Those in the settings join the others, and stay as long as listed.
        let people = open("Kit");
        assert_eq!(names(&people.all()), ["Kit", "Alex", "Sam"]);
        let error = people.remove("Kit").unwrap_err().to_string();
        assert!(error.contains("RUSTREAD_USERS"));
        drop(people);
        let people = open("");
        people.remove("Kit").unwrap();
        assert_eq!(names(&people.all()), ["Alex", "Sam"]);
    }

    #[test]
    fn naming_yourself_never_overwrites_feeds() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("rustread.db");
        open_db(&db_path(&main, "sam")).unwrap();
        let people = People::open(&main, &[]).unwrap();
        people.start_alone().unwrap();
        follow_something(&people, "");
        assert!(people.add("Sam").is_err());
        assert_eq!(count(&people, ""), 1);
        people.add("Alex").unwrap();
        assert_eq!(count(&people, "Alex"), 1);
    }
}
