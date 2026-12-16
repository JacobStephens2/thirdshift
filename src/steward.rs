//! The fleet steward: `thirdshift steward --check` prints what a steward
//! tick needs to know about this machine's fleet. Its memory lives in the
//! machine's fleet directory, `~/.thirdshift/fleet/`.

use std::path::{Path, PathBuf};

pub(crate) mod check;

/// The fleet directory under `home`, where the steward keeps `last-tick`.
fn fleet_directory(home: &Path) -> PathBuf {
    home.join(".thirdshift/fleet")
}

/// The fleet-steward skill's `fleet.conf` under `home`, whose `OWNERS` and
/// `IGNORE` Setup can copy into `[steward]`.
pub(crate) fn fleet_conf(home: &Path) -> PathBuf {
    fleet_directory(home).join("fleet.conf")
}
