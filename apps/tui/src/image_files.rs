//! The image files a document names (F-031): read only when they are regular files, and at most once per
//! change. A frame asks [`ImageFiles::probe`] for each image block and, on a graphics-capable terminal,
//! [`ImageFiles::take_png`] for the ones it transmits.
//!
//! - Only a regular file is opened for reading (#1920). The path is checked with `stat` first, so a FIFO
//!   or a device is never opened; the open itself is non-blocking and the type is checked again on the
//!   opened descriptor, so a swap between the check and the use cannot slip a FIFO in. Anything else
//!   leaves the placeholder, which says why ([`ImageFault`], #839).
//! - Each path's format, header dimensions and bytes are cached under its length and modification time.
//!   An unchanged file costs one `stat` per frame and no open; a changed one is read again.
//! - The bytes (of a PNG, the one format sent) are kept only until the graphics pass takes them, or until
//!   [`ImageFiles::release`]; the format and dimensions stay.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

use crate::cache::{CacheStats, Counters};

pub use crate::image_format::ImageFormat;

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

    fn of(path: &Path) -> Result<Stamp, ImageFault> {
        let meta = fs::metadata(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => ImageFault::Missing,
            _ => ImageFault::Unreadable,
        })?;
        Ok(Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            regular: meta.is_file(),
        })
    }
}

/// Why an image block shows no image (#839): the reason its placeholder names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageFault {
    /// No file at the path.
    Missing,
    /// A directory, FIFO or device.
    NotRegular,
    /// Over [`MAX_IMAGE_BYTES`].
    TooLarge,
    /// The file could not be read (permissions, an IO error).
    Unreadable,
    /// The bytes are no image format ruse knows.
    NotImage,
}

impl ImageFault {
    /// The reason as the placeholder shows it.
    pub fn reason(self) -> &'static str {
        match self {
            ImageFault::Missing => "not found",
            ImageFault::NotRegular => "not a regular file",
            ImageFault::TooLarge => "over 16 MiB",
            ImageFault::Unreadable => "unreadable",
            ImageFault::NotImage => "not an image",
        }
    }
}

/// What a frame knows of an image file: its format, its pixel size when the header gives one, and the
/// version of the file it was read from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub dims: Option<(u32, u32)>,
    /// The file's version: part of the image id, so a rewritten file is sent again (#838).
    pub generation: u64,
}

impl ImageInfo {
    /// The pixel size to show the image at, when a graphics terminal can show it: only a PNG (Kitty
    /// decodes it, `f=100`) with a readable header. Any other format waits for a decoder.
    pub fn shown_dims(&self) -> Option<(u32, u32)> {
        self.dims.filter(|_| self.format == ImageFormat::Png)
    }
}

/// One path's read: the image, or why there is none.
pub type ImageProbe = Result<ImageInfo, ImageFault>;

/// One path's cached read.
struct Entry {
    stamp: Stamp,
    /// The format and header dimensions, or why the file is no image.
    read: Result<(ImageFormat, Option<(u32, u32)>), ImageFault>,
    /// A PNG's bytes, until they are taken or released.
    bytes: Option<Vec<u8>>,
}

/// The per-path cache of image reads (inventory row C5, query-and-snapshot.md §8): keyed by the path and
/// the file's stamp, an entry dropped when its path can no longer be stat'ed.
#[derive(Default)]
pub struct ImageFiles {
    entries: HashMap<String, Entry>,
    /// Hits: a lookup whose file is unchanged. Misses: a new or changed file, or one gone. Rebuilds: a
    /// file opened and read (the tests count them).
    counts: Counters,
}

impl ImageFiles {
    /// The format, pixel size and file version of the image at `path`, or why it shows none. Reads the
    /// file only when it is new or changed.
    pub fn probe(&mut self, path: &str) -> ImageProbe {
        let entry = self.refresh(path)?;
        let (format, dims) = entry.read?;
        Ok(ImageInfo {
            format,
            dims,
            generation: entry.stamp.generation(),
        })
    }

    /// The bytes of the PNG at `path`, for transmitting it, when the file is still at version
    /// `generation` (the one the frame measured; a file changed since is sent next frame under its new
    /// id). They are handed out once; a later call reads the file again.
    pub fn take_png(&mut self, path: &str, generation: u64) -> Option<Vec<u8>> {
        let entry = self.refresh(path).ok()?;
        if !matches!(entry.read, Ok((ImageFormat::Png, Some(_))))
            || entry.stamp.generation() != generation
        {
            return None;
        }
        if let Some(bytes) = entry.bytes.take() {
            return Some(bytes);
        }
        self.counts.rebuild();
        let bytes = read_regular(Path::new(path), MAX_IMAGE_BYTES).ok()?;
        crate::graphics::png_dimensions(&bytes)
            .is_some()
            .then_some(bytes)
    }

    /// Drop the bytes no transmit took this frame; the formats and dimensions stay cached.
    pub fn release(&mut self) {
        for e in self.entries.values_mut() {
            e.bytes = None;
        }
    }

    /// How many files this cache has opened.
    #[cfg(test)]
    pub fn opens(&self) -> usize {
        usize::try_from(self.counts.rebuilds).unwrap_or(usize::MAX)
    }

    /// What this cache holds and how its lookups went: an entry per path, and the bytes of its paths and
    /// of the PNG bytes it still holds (released after each frame).
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        let bytes = self
            .entries
            .iter()
            .map(|(p, e)| {
                p.capacity()
                    + std::mem::size_of::<Entry>()
                    + e.bytes.as_ref().map_or(0, Vec::capacity)
            })
            .sum();
        CacheStats {
            entries: self.entries.len(),
            bytes,
            counts: self.counts,
        }
    }

    /// The entry for `path`, read again when the file changed since the last read. A path that cannot be
    /// stat'ed drops its entry.
    fn refresh(&mut self, path: &str) -> Result<&mut Entry, ImageFault> {
        let stamp = match Stamp::of(Path::new(path)) {
            Ok(stamp) => stamp,
            Err(fault) => {
                self.counts.miss();
                self.entries.remove(path);
                return Err(fault);
            }
        };
        let stale = self.entries.get(path).is_none_or(|e| e.stamp != stamp);
        if stale {
            self.counts.miss();
            let (read, bytes) = if !stamp.regular {
                (Err(ImageFault::NotRegular), None)
            } else if stamp.len > MAX_IMAGE_BYTES {
                (Err(ImageFault::TooLarge), None)
            } else {
                self.counts.rebuild();
                match read_regular(Path::new(path), MAX_IMAGE_BYTES) {
                    Ok(bytes) => {
                        let read = crate::image_format::sniff(path, &bytes)
                            .map(|f| (f, crate::image_format::dimensions(f, &bytes)))
                            .ok_or(ImageFault::NotImage);
                        let png = matches!(read, Ok((ImageFormat::Png, Some(_))));
                        (read, png.then_some(bytes))
                    }
                    Err(e) => (Err(read_fault(&e)), None),
                }
            };
            self.entries
                .insert(path.to_string(), Entry { stamp, read, bytes });
        } else {
            self.counts.hit();
        }
        self.entries.get_mut(path).ok_or(ImageFault::Missing)
    }
}

/// The fault a failed [`read_regular`] names.
fn read_fault(e: &io::Error) -> ImageFault {
    match e.kind() {
        io::ErrorKind::NotFound => ImageFault::Missing,
        io::ErrorKind::InvalidInput => ImageFault::NotRegular,
        io::ErrorKind::InvalidData => ImageFault::TooLarge,
        _ => ImageFault::Unreadable,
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
            self.probe(path).ok().and_then(|i| i.shown_dims())
        }
        fn take(&mut self, path: &str) -> Option<Vec<u8>> {
            let generation = self.probe(path).map_or(0, |i| i.generation);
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
        let old = files.probe(&p).unwrap().generation;
        assert_eq!(
            files.probe(&p).unwrap().generation,
            old,
            "stable while unchanged"
        );
        let mut longer = png(64, 48);
        longer.push(0);
        fs::write(&p, longer).unwrap();
        assert_eq!(files.take_png(&p, old), None, "the old version is gone");
        let new = files.probe(&p).unwrap().generation;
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

    /// #839: each way an image fails has its own reason, and a non-PNG image is an image of its format
    /// with its header's size, which a graphics terminal does not show (no decoder).
    #[test]
    fn a_probe_names_the_format_or_the_fault() {
        let dir = Dir::new("probe");
        let mut files = ImageFiles::default();
        assert_eq!(files.probe(&dir.path("none.png")), Err(ImageFault::Missing));
        assert_eq!(
            files.probe(&dir.path("none/x.png")),
            Err(ImageFault::Missing)
        );
        assert_eq!(
            files.probe(&dir.0.to_string_lossy()),
            Err(ImageFault::NotRegular)
        );
        let text = dir.path("text.png");
        fs::write(&text, b"not a png").unwrap();
        assert_eq!(files.probe(&text), Err(ImageFault::NotImage));
        let big = dir.path("big.png");
        let f = File::create(&big).unwrap();
        f.set_len(MAX_IMAGE_BYTES + 1).unwrap();
        assert_eq!(files.probe(&big), Err(ImageFault::TooLarge));
        let jpeg = dir.path("x.jpg");
        fs::write(&jpeg, [0xFF, 0xD8, 0xFF, 0xC0, 0, 0x11, 8, 0, 48, 0, 64, 3]).unwrap();
        let info = files.probe(&jpeg).unwrap();
        assert_eq!(
            (info.format, info.dims, info.shown_dims()),
            (ImageFormat::Jpeg, Some((64, 48)), None)
        );
        assert_eq!(files.take(&jpeg), None, "only a PNG is sent");
        let p = dir.path("a.png");
        fs::write(&p, png(64, 48)).unwrap();
        let info = files.probe(&p).unwrap();
        assert_eq!(info.shown_dims(), Some((64, 48)));
        assert_eq!(ImageFault::Missing.reason(), "not found");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new("perm");
        let p = dir.path("a.png");
        fs::write(&p, png(1, 1)).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
        let mut files = ImageFiles::default();
        // Root reads it anyway; anyone else is refused.
        if File::open(&p).is_err() {
            assert_eq!(files.probe(&p), Err(ImageFault::Unreadable));
        }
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
