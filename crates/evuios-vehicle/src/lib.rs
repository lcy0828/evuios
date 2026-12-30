//! The car: live signals, commands with answers, and undoing what apps changed.
//!
//! This service owns its state and never waits for installs, storage or the network, so a change of gear
//! is noticed whatever else the platform is busy with.

pub mod bus;
mod dbus;
pub mod ledger;
pub mod picked;
pub mod service;
pub mod snapshot;
pub mod table;

#[cfg(feature = "fake")]
pub use dbus::fake;
pub use ledger::{Ledger, LedgerEntry, WRITABLE_SIGNALS};
pub use service::{COMMAND_TIMEOUT, Hello, Outcome, RawCatalogEntry, RawReading, RawWriteOutcome, VehicleService};
pub use snapshot::{CabinFeed, Gear, GpsFix, STALE_AFTER, Snapshot};
