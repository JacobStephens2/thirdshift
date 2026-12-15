//! The fleet steward: `thirdshift steward --check` prints what a steward
//! tick needs to know about this machine's fleet. Its memory lives in the
//! machine's fleet directory, `~/.thirdshift/fleet/`.

use std::path::PathBuf;

use anyhow::Result;

pub(crate) mod check;

/// This machine's fleet directory, where the steward keeps `last-tick`.
fn fleet_directory() -> Result<PathBuf> {
    Ok(crate::config::home()?.join(".thirdshift/fleet"))
}
