//! Which edition this build is. One code base, two products, chosen at build
//! time (`cargo build --features pro`, or `build.ps1 -Edition internal`):
//!
//! * internal, "Doc2Excel Pro": Excel + SmartAcc DynaMod + send to AI ERP.
//!   Keeps the technical identity every earlier Pro release used (install
//!   folder, data folder, credential names, single-instance lock, update
//!   channel), so an installed Python Pro 1.x upgrades in place with its
//!   settings, keys and documents.
//! * public, "Doc2Excel": recognise, review, export to Excel. Installs and
//!   stores data beside, never over, the Pro edition; its identity matches the
//!   Python public build for the same reason.
//!
//! The public build carries none of the Pro destinations' code.

#[cfg(feature = "pro")]
mod e {
    pub const ID: &str = "internal";
    pub const NAME: &str = "Doc2Excel Pro";
    /// Folders, credential names, single-instance lock, uninstall key: unchanged since 1.0.
    pub const APP_ID: &str = "Doc2Excel";
    pub const REPO: &str = "weilun9/doc2excel";
    pub const DESTINATIONS: &[&str] = &["excel", "dynamod", "erp"];
}

#[cfg(not(feature = "pro"))]
mod e {
    pub const ID: &str = "public";
    pub const NAME: &str = "Doc2Excel";
    /// Folders, credential names, single-instance lock, uninstall key.
    pub const APP_ID: &str = "Doc2ExcelApp";
    pub const REPO: &str = "weilun9/doc2excel-app";
    pub const DESTINATIONS: &[&str] = &["excel"];
}

pub use e::{APP_ID, DESTINATIONS, ID, NAME, REPO};

/// Installer asset name: `<SETUP_PREFIX>-<version>.exe` (the same for both editions).
pub const SETUP_PREFIX: &str = "Doc2Excel-Setup";

/// "dev" for a source build; build.ps1 sets D2X_VERSION for releases.
pub const VERSION: &str = match option_env!("D2X_VERSION") {
    Some(v) => v,
    None => "dev",
};

pub fn has(destination: &str) -> bool {
    DESTINATIONS.contains(&destination)
}
