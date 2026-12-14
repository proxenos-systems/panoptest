// SPDX-License-Identifier: MIT OR Apache-2.0
//! Reading a file panoptest did not write, without trusting what sits at
//! its path.
//!
//! Some files are read outside any suite's timeout: a declared counts file
//! after its command exits, a mutants config before the sweep starts,
//! `outcomes.json` after it ends. A named pipe in such a file's place would
//! block a plain open until a writer came, and a device such as
//! `/dev/zero` never ends. So these reads take only a regular file, and
//! stop at a cap.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Whether a symbolic link in a file's place is read through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Links {
    /// Read through a link, as the tool that reads the file does: a
    /// repository's own config files may be shared by a link.
    Follow,
    /// Refuse a link: a run's evidence must stay put, and a link can point
    /// at a file that outlives the run or changes after it.
    Refuse,
}

/// Open `path` only if it is a regular file, or under [`Links::Follow`] a
/// link to one. On Unix the open does not block, so a named pipe left in
/// the file's place is refused at once instead of waiting for a writer
/// that never comes, and under [`Links::Refuse`] a link fails to open. On
/// Windows the open then takes a link itself, which is not a file. The
/// check is on the open handle, so the path cannot be swapped between the
/// check and the read.
///
/// Recorded, not proven (AGENTS.md, code for another OS): on Windows only
/// a regular file, a missing one and a directory are tested. The
/// named-pipe tests are Unix-only, the link tests stop where the OS will
/// not make a link, and no mutation sweep has run on Windows.
pub fn open_regular(path: &Path, links: Links) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(match links {
            Links::Follow => libc::O_NONBLOCK,
            Links::Refuse => libc::O_NONBLOCK | libc::O_NOFOLLOW,
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        if let Links::Refuse = links {
            // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself, not its target.
            options.custom_flags(0x0020_0000);
        }
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// The bytes of the regular file at `path` ([`open_regular`]), when there
/// are at most `cap` of them; `None` for anything else.
pub fn read(path: &Path, cap: u64, links: Links) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path, links)?
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch::Scratch;

    #[test]
    fn a_regular_file_reads_up_to_its_cap_and_no_further() {
        let scratch = Scratch::outside_repo("regular-file-cap");
        let path = scratch.path().join("f");
        std::fs::write(&path, b"12345").unwrap();
        for links in [Links::Follow, Links::Refuse] {
            assert_eq!(read(&path, 5, links).as_deref(), Some(&b"12345"[..]));
            assert_eq!(read(&path, 6, links).as_deref(), Some(&b"12345"[..]));
            assert_eq!(read(&path, 4, links), None, "one byte over the cap");
            assert_eq!(read(&scratch.path().join("missing"), 5, links), None);
            assert_eq!(read(scratch.path(), 5, links), None, "a directory");
            assert!(open_regular(&path, links).is_some());
        }
    }

    /// A link to a regular file reads as its target under `Follow`, and is
    /// refused under `Refuse`. Windows makes links only with a privilege,
    /// so the test stops where the OS will not make one.
    #[test]
    fn a_link_is_read_through_or_refused_as_asked() {
        let scratch = Scratch::outside_repo("regular-file-link");
        let target = scratch.path().join("target");
        std::fs::write(&target, b"12345").unwrap();
        let link = scratch.path().join("link");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&target, &link);
        if let Err(e) = made {
            eprintln!("skipped: the OS refused to make a link ({e})");
            return;
        }
        assert_eq!(
            read(&link, 5, Links::Follow).as_deref(),
            Some(&b"12345"[..])
        );
        assert_eq!(read(&link, 5, Links::Refuse), None);
        assert!(open_regular(&link, Links::Refuse).is_none());
    }

    /// A named pipe is refused without waiting for a writer, under either
    /// setting: the test would hang here otherwise.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_refused_without_blocking() {
        let scratch = Scratch::outside_repo("regular-file-fifo");
        let path = scratch.path().join("pipe");
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo only creates a filesystem entry at a valid C path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        for links in [Links::Follow, Links::Refuse] {
            assert!(open_regular(&path, links).is_none());
            assert_eq!(read(&path, 5, links), None);
        }
    }
}
