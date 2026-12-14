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

/// Open `path` only if it is a regular file, or a link to one: the
/// repository's own config files may be shared by a link, and the tools
/// that read them follow it. On Unix the open does not block, so a named
/// pipe left in the file's place is refused at once instead of waiting for
/// a writer that never comes. The check is on the open handle, so the path
/// cannot be swapped between the check and the read.
pub fn open(path: &Path) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// The bytes of the regular file at `path`, when there are at most `cap`
/// of them; `None` for anything else.
pub fn read(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    open(path)?.take(cap + 1).read_to_end(&mut bytes).ok()?;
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
        assert_eq!(read(&path, 5).as_deref(), Some(&b"12345"[..]));
        assert_eq!(read(&path, 6).as_deref(), Some(&b"12345"[..]));
        assert_eq!(read(&path, 4), None, "one byte over the cap");
        assert_eq!(read(&scratch.path().join("missing"), 5), None);
        assert_eq!(read(scratch.path(), 5), None, "a directory");
        assert!(open(&path).is_some());
    }

    /// A named pipe is refused without waiting for a writer: the test
    /// would hang here otherwise.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_refused_without_blocking() {
        let scratch = Scratch::outside_repo("regular-file-fifo");
        let path = scratch.path().join("pipe");
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo only creates a filesystem entry at a valid C path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        assert!(open(&path).is_none());
        assert_eq!(read(&path, 5), None);
    }
}
