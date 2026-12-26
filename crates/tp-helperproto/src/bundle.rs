//! The menu takes an exclusive flock on the app directory before stopping its services.
//! Each session takes a shared lock on the same inode, independent of user and socket.

use std::fs::{File, TryLockError};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use tp_contract::error::{conflict, ErrorBody, ErrorCode};

#[derive(Debug)]
pub struct AppBundle(Option<(PathBuf, File)>);

impl AppBundle {
    /// Guard startup recovery before the service starts accepting requests.
    pub fn startup() -> Result<(Self, Option<File>), ErrorBody> {
        if !cfg!(target_os = "macos") {
            return Ok((Self(None), None));
        }
        let bundle = Self::for_executable(&std::env::current_exe().map_err(io_error)?)?;
        let guard = bundle.try_lock_shared()?;
        Ok((bundle, guard))
    }

    pub fn for_executable(exe: &Path) -> Result<Self, ErrorBody> {
        let Some(dir) = exe.parent() else {
            return Ok(Self(None));
        };
        // Even a manually started copy of the bundled daemon can use the installed helper.
        if !dir.ends_with("Contents/Resources") && !dir.ends_with("Contents/MacOS") {
            return Ok(Self(None));
        }
        let root = dir.ancestors().nth(2).expect("matched two path components");
        Ok(Self(Some((root.to_owned(), open_directory(root)?))))
    }

    /// Use a fresh descriptor for each guard. A daemon left running in another login
    /// session must not start a new connection using a replacement bundle's binaries.
    pub fn try_lock_shared(&self) -> Result<Option<File>, ErrorBody> {
        let Some((root, original)) = &self.0 else {
            return Ok(None);
        };
        let guard = open_directory(root)?;
        guard.try_lock_shared().map_err(|error| match error {
            TryLockError::WouldBlock => conflict("Teleport is being updated"),
            TryLockError::Error(error) => io_error(error),
        })?;
        let before = original.metadata().map_err(io_error)?;
        let now = guard.metadata().map_err(io_error)?;
        if (before.dev(), before.ino()) != (now.dev(), now.ino()) {
            return Err(conflict(
                "Teleport was replaced. Restart the background service",
            ));
        }
        // The menu exits before Sparkle swaps the bundle. The old directory stays
        // marked across that gap, including for services in another login session.
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor is live and a null buffer requests only the size.
            let size = unsafe {
                libc::fgetxattr(
                    guard.as_raw_fd(),
                    c"dev.bespoke.teleport.updating".as_ptr(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                )
            };
            if size >= 0 {
                return Err(conflict("Teleport is being updated"));
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENOATTR) {
                return Err(io_error(error));
            }
        }
        Ok(Some(guard))
    }
}

fn open_directory(path: &Path) -> Result<File, ErrorBody> {
    File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(io_error)
}

fn io_error(error: std::io::Error) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Io,
        format!("Cannot lock the Teleport app: {error}"),
    )
}
