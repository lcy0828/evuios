//! Installed apps and software sources: who published what, which version is current, and how to
//! change that without ever leaving a half-installed app behind.

pub mod installed;
pub mod sources;

pub use installed::{Apps, AppsState, InstallError, InstalledApp, InstalledVersion, Prepared, UNSIGNED, data_dir_name};
pub use sources::{Offer, Source, Sources};

pub fn newer(installed: &str, candidate: &str) -> bool {
    match (semver::Version::parse(installed), semver::Version::parse(candidate)) {
        (Ok(a), Ok(b)) => b > a,
        _ => false,
    }
}
