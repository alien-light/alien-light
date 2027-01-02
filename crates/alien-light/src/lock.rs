//! Lets only one copy of the program change the lights through each port of OpenRGB.
//!
//! This module owns every platform difference in that. The system lets go of a lock when the
//! program ends, even if it crashes or is killed, so there's nothing to clean up.

use std::{
    env,
    fs::{File, OpenOptions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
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
    let problem = match path(port) {
        Ok(path) => match open(&path).map(|file| (file.try_lock(), file)) {
            Ok((Ok(()), file)) => return Ok(Some(file)),
            Ok((Err(TryLockError::WouldBlock), _)) => bail!(
                "Another copy of Alien Light is already running on port {port}. To stop it, press \
                 Ctrl+C where it's running, or run `alien-light autostart off` if it starts at \
                 login."
            ),
            Ok((Err(TryLockError::Error(error)), _)) | Err(error) => {
                format!("It can't use its lock file, {}: {error}", path.display())
            }
        },
        Err(error) => {
            format!("Its lock file can't be used in the folder that {FOLDER} names: {error}")
        }
    };
    // The lights still work if standard error is closed.
    let _ = writeln!(
        io::stderr(),
        "Alien Light can't tell whether another copy is running, so check that none is. {problem}"
    );
    Ok(None)
}

/// Returns where the lock file goes. It's an error if the folder can't be trusted with it.
fn path(port: u16) -> io::Result<PathBuf> {
    let folder = PathBuf::from(env::var_os(FOLDER).unwrap_or_default());
    if !folder.is_absolute() {
        return Err(io::Error::other("it isn't set to a full path"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if folder.metadata()?.permissions().mode() & 0o022 != 0 {
            return Err(io::Error::other("other users can write to it"));
        }
    }
    Ok(folder.join(format!("alien-light-{port}.lock")))
}

/// Opens the lock file, and makes it if it isn't there. Nothing is written in it. It's never
/// deleted, because then a new copy could lock a new file while another still holds the old one.
fn open(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    // The sticky bit asks the system not to clear the file away while it's in use, as the XDG
    // Base Directory Specification says.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o1600);
    options.open(path)
}
