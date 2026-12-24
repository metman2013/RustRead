//! RustRead: a small, self-hosted feed reader in the spirit of Google Reader.

/// The number of this build, as published from the main branch.
pub const BUILD: &str = match option_env!("RUSTREAD_BUILD") {
    Some(build) if !build.is_empty() => build,
    _ => "dev",
};

pub mod db;
pub mod feed;
pub mod opml;
pub mod server;
pub mod users;
