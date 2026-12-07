//! The image files a document names (F-031): read only when they are regular files, and at most once per
//! change. A frame asks [`ImageFiles::info`] for each on-screen image block and, on a graphics-capable
//! terminal, [`ImageFiles::take_png`] for the ones it transmits.
//!
//! - Only a regular file is opened for reading (#1920). The path is checked with `stat` first, so a FIFO
//!   or a device is never opened; the open itself is non-blocking and the type is checked again on the
//!   opened descriptor, so a swap between the check and the use cannot slip a FIFO in. Anything else
//!   leaves the placeholder.
//! - Each path's header dimensions and bytes are cached under its length and modification time. An
//!   unchanged file costs one `stat` per frame and no open; a changed one is read again.
//! - The bytes are kept only until the graphics pass takes them, or until [`ImageFiles::release`]; the
//!   dimensions stay.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

/// The largest image file read (16 MiB), a coarse guard against a runaway file.
pub const MAX_IMAGE_BYTES: u64 = 16 << 20;

/// What a path looked like when it was last read: a change to either field reads it again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    regular: bool,
}

impl Stamp {
    /// The file's version as one number, for the image id (#838): a rewritten file has another length or
    /// modification time, so another generation.
    fn generation(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self.len, self.modified).hash(&mut h);
        h.finish()
    }

    fn of(path: &Path) -> Option<Stamp> {
        let meta = fs::metadata(path).ok()?;
        Some(Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            regular: meta.is_file(),
        })
    }
}

/// One path's cached read.
struct Entry {
    stamp: Stamp,
    /// The PNG's pixel dimensions; `None` when the file is not a readable PNG.
    dims: Option<(u32, u32)>,
    /// The file's bytes, until they are taken or released.
    bytes: Option<Vec<u8>>,
}

/// What a frame knows of a readable PNG: its pixel size and the version of the file it was read from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImageInfo {
    pub dims: (u32, u32),
    /// The file's version: part of the image id, so a rewritten file is sent again (#838).
    pub generation: u64,
}

/// The per-path cache of image reads.
#[derive(Default)]
pub struct ImageFiles {
    entries: HashMap<String, Entry>,
    /// How many files this cache has opened (for the tests).
    opens: usize,
}

impl ImageFiles {
    /// The PNG dimensions and file version of the image at `path`, or `None` when it is missing, not a
    /// regular file, too large or not a PNG. Reads the file only when it is new or changed.
    pub fn info(&mut self, path: &str) -> Option<ImageInfo> {
        let entry = self.refresh(path)?;
        Some(ImageInfo {
            dims: entry.dims?,
            generation: entry.stamp.generation(),
        })
    }

    /// The bytes of the PNG at `path`, for transmitting it, when the file is still at version
    /// `generation` (the one the frame measured; a file changed since is sent next frame under its new
    /// id). They are handed out once; a later call reads the file again.
    pub fn take_png(&mut self, path: &str, generation: u64) -> Option<Vec<u8>> {
        let entry = self.refresh(path)?;
        entry.dims?;
        if entry.stamp.generation() != generation {
            return None;
        }
        if let Some(bytes) = entry.bytes.take() {
            return Some(bytes);
        }
        self.opens += 1;
        let bytes = read_regular(Path::new(path), MAX_IMAGE_BYTES).ok()?;
        crate::graphics::png_dimensions(&bytes)
            .is_some()
            .then_some(bytes)
    }

    /// Drop the bytes no transmit took this frame; the dimensions stay cached.
    pub fn release(&mut self) {
        for e in self.entries.values_mut() {
            e.bytes = None;
        }
    }

    /// How many files this cache has opened.
    #[cfg(test)]
    pub fn opens(&self) -> usize {
        self.opens
    }

    /// The entry for `path`, read again when the file changed since the last read. A missing path drops
    /// its entry.
    fn refresh(&mut self, path: &str) -> Option<&mut Entry> {
        let Some(stamp) = Stamp::of(Path::new(path)) else {
            self.entries.remove(path);
            return None;
        };
        let stale = self.entries.get(path).is_none_or(|e| e.stamp != stamp);
        if stale {
            let bytes = if stamp.regular && stamp.len <= MAX_IMAGE_BYTES {
                self.opens += 1;
                read_regular(Path::new(path), MAX_IMAGE_BYTES).ok()
            } else {
                None
            };
            let dims = bytes.as_deref().and_then(crate::graphics::png_dimensions);
            let bytes = bytes.filter(|_| dims.is_some());
            self.entries
                .insert(path.to_string(), Entry { stamp, dims, bytes });
        }
        self.entries.get_mut(path)
    }
}

/// Read the whole file at `path`, refusing anything but a regular file of at most `limit` bytes. The open
/// does not block on a FIFO (`O_NONBLOCK`, which a regular file ignores), and the type is checked on the
/// opened descriptor.
pub fn read_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let f: File = opts.open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "is not a regular file",
        ));
    }
    if meta.len() > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "is too large"));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    f.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "is too large"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    impl ImageFiles {
        fn dims(&mut self, path: &str) -> Option<(u32, u32)> {
            self.info(path).map(|i| i.dims)
        }
        fn take(&mut self, path: &str) -> Option<Vec<u8>> {
            let generation = self.info(path).map_or(0, |i| i.generation);
            self.take_png(path, generation)
        }
    }

    struct Dir(std::path::PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("ruse-img-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Dir(d)
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).to_string_lossy().into_owned()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A PNG signature and IHDR with the given size: enough for `png_dimensions`.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 13,
        ];
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b
    }

    #[test]
    fn a_png_is_read_once_while_unchanged() {
        let dir = Dir::new("once");
        let p = dir.path("a.png");
        fs::write(&p, png(64, 48)).unwrap();
        let mut files = ImageFiles::default();
        // Two frames: dimensions, transmit, release; then dimensions again.
        assert_eq!(files.dims(&p), Some((64, 48)));
        assert_eq!(files.take(&p), Some(png(64, 48)));
        files.release();
        assert_eq!(files.dims(&p), Some((64, 48)));
        assert_eq!(files.opens(), 1, "an unchanged file is opened once");
    }

    #[test]
    fn a_changed_png_is_read_again() {
        let dir = Dir::new("changed");
        let p = dir.path("a.png");
        fs::write(&p, png(64, 48)).unwrap();
        let mut files = ImageFiles::default();
        assert_eq!(files.dims(&p), Some((64, 48)));
        let mut longer = png(10, 20);
        longer.push(0);
        fs::write(&p, longer).unwrap();
        assert_eq!(files.dims(&p), Some((10, 20)));
        assert_eq!(files.opens(), 2);
    }

    /// #838: a rewritten file has a new generation, and the bytes of a version the frame did not measure
    /// are not handed out.
    #[test]
    fn a_rewritten_png_has_a_new_generation() {
        let dir = Dir::new("generation");
        let p = dir.path("a.png");
        fs::write(&p, png(64, 48)).unwrap();
        let mut files = ImageFiles::default();
        let old = files.info(&p).unwrap().generation;
        assert_eq!(
            files.info(&p).unwrap().generation,
            old,
            "stable while unchanged"
        );
        let mut longer = png(64, 48);
        longer.push(0);
        fs::write(&p, longer).unwrap();
        assert_eq!(files.take_png(&p, old), None, "the old version is gone");
        let new = files.info(&p).unwrap().generation;
        assert_ne!(new, old);
        assert!(files.take_png(&p, new).is_some());
    }

    #[test]
    fn a_missing_or_non_png_file_has_no_dimensions_and_is_not_retried() {
        let dir = Dir::new("bad");
        let mut files = ImageFiles::default();
        assert_eq!(files.dims(&dir.path("none.png")), None);
        let p = dir.path("text.png");
        fs::write(&p, b"not a png").unwrap();
        assert_eq!(files.dims(&p), None);
        assert_eq!(files.take(&p), None);
        assert_eq!(files.dims(&p), None);
        assert_eq!(files.opens(), 1, "a failed read is cached under its stamp");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_a_device_is_never_read() {
        let dir = Dir::new("fifo");
        let fifo = dir.path("pipe.png");
        let c = std::ffi::CString::new(fifo.clone()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let mut files = ImageFiles::default();
        for p in [fifo.as_str(), "/dev/null", "/dev/zero"] {
            assert_eq!(files.dims(p), None, "{p}");
            assert_eq!(files.take(p), None, "{p}");
        }
        assert_eq!(files.opens(), 0, "nothing but a regular file is opened");
        // The descriptor check alone refuses them too, without blocking.
        for p in [fifo.as_str(), "/dev/null"] {
            let err = read_regular(Path::new(p), MAX_IMAGE_BYTES).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{p}");
        }
    }

    #[test]
    fn a_file_over_the_limit_is_refused() {
        let dir = Dir::new("big");
        let p = dir.path("big.png");
        fs::write(&p, png(1, 1)).unwrap();
        assert!(read_regular(Path::new(&p), 8).is_err());
        assert!(read_regular(Path::new(&p), 64).is_ok());
    }
}
