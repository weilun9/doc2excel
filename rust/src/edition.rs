//! The public edition, "Doc2Excel": recognise, review, export to Excel.
//!
//! The Python code base builds two editions; this Rust port is the public one
//! only. Its identity must match the Python public build (folders, credential
//! names, lock, update channel) so an installed Python 1.0.x upgrades in place.

pub const ID: &str = "public";
pub const NAME: &str = "Doc2Excel";
/// Folders, credential names, single-instance lock, uninstall key.
pub const APP_ID: &str = "Doc2ExcelApp";
pub const REPO: &str = "weilun9/doc2excel-app";
/// Installer asset name: `<SETUP_PREFIX>-<version>.exe`.
pub const SETUP_PREFIX: &str = "Doc2Excel-Setup";
pub const DESTINATIONS: &[&str] = &["excel"];

/// "dev" for a source build; build.ps1 sets D2X_VERSION for releases.
pub const VERSION: &str = match option_env!("D2X_VERSION") {
    Some(v) => v,
    None => "dev",
};
