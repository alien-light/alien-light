//! Lets only one copy of the program change the lights through each port of OpenRGB.
//!
//! This module owns every platform difference in that. The system lets go of a lock when the
//! program ends, even if it crashes or is killed, so there's nothing to clean up.

use std::{
    env,
    fs::{File, OpenOptions, TryLockError},
    io::{self, Write},
    path::PathBuf,
};

use anyhow::{Result, bail};

/// The variable that names a folder only the user can write to. In a shared one, such as `/tmp`,
/// another user could hold the lock, or plant a link there.
const FOLDER: &str = if cfg!(windows) {
    "LOCALAPPDATA"
} else {
    "XDG_RUNTIME_DIR"
};

/// Takes the lock for this port, which lasts until the file is dropped. It's an error if another
/// copy has it. If it can't be made, this says so and returns `None`, because the lights matter
/// more than the guard.
pub(crate) fn take(port: u16) -> Result<Option<File>> {
    let error = match open(port) {
        Ok(file) => match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => bail!(
                "Another copy of Alien Light is already running on port {port}, so nothing has \
                 changed. To stop it, press Ctrl+C where it's running. Then start this again."
            ),
            Err(TryLockError::Error(error)) => error,
        },
        Err(error) => error,
    };
    // The lights still work if standard error is closed.
    let _ = writeln!(
        io::stderr(),
        "Alien Light can't tell whether another copy is running, so check that none is. Its lock \
         file can't be used in the folder that {FOLDER} names: {error}"
    );
    Ok(None)
}

/// Opens the lock file, and makes it if it isn't there. Nothing is written in it. It's never
/// deleted, because then a new copy could lock a new file while another still holds the old one.
fn open(port: u16) -> io::Result<File> {
    let folder = PathBuf::from(env::var_os(FOLDER).unwrap_or_default());
    if !folder.is_absolute() {
        return Err(io::Error::other("it isn't set to a full path"));
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if folder.metadata()?.permissions().mode() & 0o022 != 0 {
            return Err(io::Error::other("other users can write to it"));
        }
        // The sticky bit asks the system not to clear the file away while it's in use, as the XDG
        // Base Directory Specification says.
        options.mode(0o1600);
    }
    options.open(folder.join(format!("alien-light-{port}.lock")))
}
