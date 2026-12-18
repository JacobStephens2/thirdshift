//! The fleet steward: `thirdshift steward` runs one steward tick, and
//! `thirdshift steward --check` prints what a tick needs to know about this
//! machine's fleet. Its memory lives in the machine's fleet directory,
//! `~/.thirdshift/fleet/`.

use std::path::{Path, PathBuf};

pub(crate) mod act;
mod activity;
pub(crate) mod check;
pub(crate) mod fleet;
pub(crate) mod memory;
pub(crate) mod missed;
pub(crate) mod output;
pub(crate) mod questions;
pub(crate) mod schedule;
pub(crate) mod tick;

/// The fleet directory under `home`, where the steward keeps its memory
/// and `last-tick`.
pub(crate) fn fleet_directory(home: &Path) -> PathBuf {
    home.join(".thirdshift/fleet")
}

/// The Open threads under `home`, where the Day shift answers a Steward
/// question.
pub(crate) fn open_threads(home: &Path) -> PathBuf {
    fleet_directory(home).join(memory::OPEN)
}

/// The fleet-steward skill's `fleet.conf` under `home`, whose `OWNERS` and
/// `IGNORE` Setup can copy into `[steward]`.
pub(crate) fn fleet_conf(home: &Path) -> PathBuf {
    fleet_directory(home).join("fleet.conf")
}
