//! The reason text a failed file operation reports, as nvim prints it: libuv's `uv_strerror` wording
//! (lower case, no `(os error N)` suffix), e.g. `E212: Can't open file for writing: permission denied`
//! (measured on nvim v0.13.0; #2163). The table is the file-related subset of libuv's `UV_ERRNO_MAP`.

use std::io;

/// The reason text for `e`: libuv's wording for an OS error it names; otherwise the OS's own text with a
/// lower-case first letter and without the `(os error N)` suffix; a non-OS error's own text unchanged.
/// For an errno libuv does not map (EDQUOT, ESTALE) nvim prints `Unknown system error -N`; the OS text
/// is a deliberate divergence, since it names the cause.
pub fn reason(e: &io::Error) -> String {
    let Some(code) = e.raw_os_error() else {
        return e.to_string();
    };
    if let Some(text) = uv_text(code) {
        return text.to_string();
    }
    let full = io::Error::from_raw_os_error(code).to_string();
    let bare = full
        .strip_suffix(&format!(" (os error {code})"))
        .unwrap_or(&full);
    let mut chars = bare.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_lowercase().chain(chars).collect::<String>()
    })
}

/// libuv's `uv_strerror` text for the errno values a file write or open can give.
#[cfg(unix)]
fn uv_text(code: i32) -> Option<&'static str> {
    Some(match code {
        libc::EACCES => "permission denied",
        libc::EAGAIN => "resource temporarily unavailable",
        libc::EBADF => "bad file descriptor",
        libc::EBUSY => "resource busy or locked",
        libc::EEXIST => "file already exists",
        libc::EFBIG => "file too large",
        libc::EINTR => "interrupted system call",
        libc::EINVAL => "invalid argument",
        libc::EIO => "i/o error",
        libc::EISDIR => "illegal operation on a directory",
        libc::ELOOP => "too many symbolic links encountered",
        libc::EMFILE => "too many open files",
        libc::EMLINK => "too many links",
        libc::ENAMETOOLONG => "name too long",
        libc::ENFILE => "file table overflow",
        libc::ENODEV => "no such device",
        libc::ENOENT => "no such file or directory",
        libc::ENOMEM => "not enough memory",
        libc::ENOSPC => "no space left on device",
        libc::ENOSYS => "function not implemented",
        libc::ENOTDIR => "not a directory",
        libc::ENOTEMPTY => "directory not empty",
        libc::ENXIO => "no such device or address",
        libc::EOVERFLOW => "value too large for defined data type",
        libc::EPERM => "operation not permitted",
        libc::EROFS => "read-only file system",
        libc::ETXTBSY => "text file is busy",
        libc::EXDEV => "cross-device link not permitted",
        _ => return None,
    })
}

#[cfg(not(unix))]
fn uv_text(_: i32) -> Option<&'static str> {
    None
}

#[cfg(test)]
mod tests {
    use super::reason;
    use std::io;

    #[cfg(unix)]
    #[test]
    fn os_errors_read_as_libuv_words() {
        let r = |c| reason(&io::Error::from_raw_os_error(c));
        assert_eq!(r(libc::EACCES), "permission denied");
        assert_eq!(r(libc::ENOENT), "no such file or directory");
        assert_eq!(r(libc::ENOSPC), "no space left on device");
        assert_eq!(r(libc::EROFS), "read-only file system");
    }

    #[cfg(unix)]
    #[test]
    fn an_unlisted_os_error_drops_its_number() {
        let r = reason(&io::Error::from_raw_os_error(libc::ECHILD));
        assert!(!r.contains("os error"), "{r}");
        assert!(r.starts_with(|c: char| c.is_lowercase()), "{r}");
    }

    #[test]
    fn a_non_os_error_keeps_its_text() {
        assert_eq!(
            reason(&io::Error::other("injected failure")),
            "injected failure"
        );
    }
}
