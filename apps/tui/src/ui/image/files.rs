//! The image files a document names (F-031): read only when they are regular files, and at most once per
//! change. A frame asks [`ImageFiles::probe`] for each image block and, on a graphics-capable terminal,
//! [`ImageFiles::take_png`] for the ones it transmits.
//!
//! - Only a regular file is opened for reading (#1920). The path is checked with `stat` first, so a FIFO
//!   or a device is never opened; the open itself is non-blocking and the type is checked again on the
//!   opened descriptor, so a swap between the check and the use cannot slip a FIFO in. Anything else
//!   leaves the placeholder, which says why ([`ImageFault`], #839).
//! - Each path's format, header dimensions and bytes are cached under the look ([`Look`]) that read them,
//!   and their content hash, which is the image's version. A stat that moved reads the file again; an equal
//!   one is trusted only once it is settled ([`Look::vouches_for`], #2548): a rewrite within the file's
//!   modification-time tick, of the same length, leaves the stat as it was. While it is not settled the
//!   bytes are read and hashed, and decoded again only when the hash moved. An unchanged, settled file
//!   costs one `stat` per frame and no open.
//! - The bytes (of a PNG, the one format sent) are kept only until the graphics pass takes them, or until
//!   [`ImageFiles::release`]; the format and dimensions stay.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

use crate::observe::cache::{CacheStats, Counters};
use crate::persist::disk::Look;

pub use crate::ui::image::format::ImageFormat;

/// The largest image file read (16 MiB), a coarse guard against a runaway file.
pub const MAX_IMAGE_BYTES: u64 = 16 << 20;

/// The version of an image's bytes: part of the image id (#838), so a rewritten file is sent again, and a
/// file rewritten to the same bytes is not.
fn content_hash(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(bytes);
    h.finish()
}

/// The fault a failed stat names.
fn stat_fault(e: &io::Error) -> ImageFault {
    match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => ImageFault::Missing,
        _ => ImageFault::Unreadable,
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
    /// The look the read was checked under: a later equal one vouches for the bytes once settled.
    look: Look,
    /// The hash of the bytes read ([`content_hash`]), `None` when none were (not a regular file, too large).
    hash: Option<u64>,
    /// The format and header dimensions, or why the file is no image.
    read: Result<(ImageFormat, Option<(u32, u32)>), ImageFault>,
    /// A PNG's bytes, until they are taken or released.
    bytes: Option<Vec<u8>>,
}

/// The per-path cache of image reads (inventory row C5, query-and-snapshot.md §8): keyed by the path, the
/// look that read it and the bytes' hash; an entry dropped when its path can no longer be stat'ed.
pub struct ImageFiles {
    entries: HashMap<String, Entry>,
    /// Hits: a lookup whose file is unchanged (a settled equal stat, or the same bytes again). Misses: a
    /// new or changed file, or one gone. Rebuilds: a file opened and read (the tests count them).
    counts: Counters,
    /// When a look is taken: [`SystemTime::now`], or a test's clock (#2548: the tests prove the settled
    /// rule by the clock they set, not by sleeping).
    clock: fn() -> SystemTime,
}

impl Default for ImageFiles {
    fn default() -> Self {
        ImageFiles {
            entries: HashMap::new(),
            counts: Counters::default(),
            clock: SystemTime::now,
        }
    }
}

impl ImageFiles {
    /// The format, pixel size and file version of the image at `path`, or why it shows none. Reads the
    /// file only when it is new or changed, or its stat is too recent to vouch for it.
    pub fn probe(&mut self, path: &str) -> ImageProbe {
        let entry = self.refresh(path)?;
        let (format, dims) = entry.read?;
        Ok(ImageInfo {
            format,
            dims,
            generation: entry.hash.unwrap_or_default(),
        })
    }

    /// The bytes of the PNG at `path`, for transmitting it, when the file is still at version
    /// `generation` (the one the frame measured; a file changed since is sent next frame under its new
    /// id). They are handed out once; a later call reads the file again, and hands it out only when its
    /// bytes are still that version.
    pub fn take_png(&mut self, path: &str, generation: u64) -> Option<Vec<u8>> {
        let entry = self.refresh(path).ok()?;
        if !matches!(entry.read, Ok((ImageFormat::Png, Some(_)))) || entry.hash != Some(generation)
        {
            return None;
        }
        if let Some(bytes) = entry.bytes.take() {
            return Some(bytes);
        }
        self.counts.rebuild();
        let bytes = read_regular(Path::new(path), MAX_IMAGE_BYTES).ok()?;
        (content_hash(&bytes) == generation).then_some(bytes)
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

    /// The entry for `path`, read again when the file changed since the last read or its stat cannot vouch
    /// that it did not ([`Look::vouches_for`]). A path that cannot be stat'ed drops its entry.
    fn refresh(&mut self, path: &str) -> Result<&mut Entry, ImageFault> {
        let (look, meta) = Look::with_meta(Path::new(path), (self.clock)());
        let meta = match meta {
            Ok(meta) => meta,
            Err(e) => {
                self.counts.miss();
                self.entries.remove(path);
                return Err(stat_fault(&e));
            }
        };
        if self
            .entries
            .get(path)
            .is_some_and(|e| e.look.vouches_for(&look))
        {
            self.counts.hit();
            return self.entries.get_mut(path).ok_or(ImageFault::Missing);
        }
        let got = if !meta.is_file() {
            Err(ImageFault::NotRegular)
        } else if meta.len() > MAX_IMAGE_BYTES {
            Err(ImageFault::TooLarge)
        } else {
            self.counts.rebuild();
            read_regular(Path::new(path), MAX_IMAGE_BYTES).map_err(|e| read_fault(&e))
        };
        let hash = got.as_ref().ok().map(|b| content_hash(b));
        // The same bytes as the last read (a recent stat, or one that moved without a change): the decode
        // stands, under the newer look.
        if let Some(e) = self
            .entries
            .get_mut(path)
            .filter(|e| hash.is_some() && e.hash == hash)
        {
            self.counts.hit();
            e.look = look;
            if matches!(e.read, Ok((ImageFormat::Png, Some(_)))) && e.bytes.is_none() {
                e.bytes = got.ok();
            }
            return self.entries.get_mut(path).ok_or(ImageFault::Missing);
        }
        self.counts.miss();
        let (read, bytes) = match got {
            Ok(bytes) => {
                let read = crate::ui::image::format::sniff(path, &bytes)
                    .map(|f| (f, crate::ui::image::format::dimensions(f, &bytes)))
                    .ok_or(ImageFault::NotImage);
                let png = matches!(read, Ok((ImageFormat::Png, Some(_))));
                (read, png.then_some(bytes))
            }
            Err(fault) => (Err(fault), None),
        };
        self.entries.insert(
            path.to_string(),
            Entry {
                look,
                hash,
                read,
                bytes,
            },
        );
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
    use std::fs;

    impl ImageFiles {
        fn dims(&mut self, path: &str) -> Option<(u32, u32)> {
            self.probe(path).ok().and_then(|i| i.shown_dims())
        }
        fn take(&mut self, path: &str) -> Option<Vec<u8>> {
            let generation = self.probe(path).map_or(0, |i| i.generation);
            self.take_png(path, generation)
        }
    }

    /// A cache whose looks are taken an hour from now: every stat of a file written by the test is
    /// settled, so an equal one vouches and the file is not read again (the open counts below).
    fn settled() -> ImageFiles {
        ImageFiles {
            clock: || SystemTime::now() + std::time::Duration::from_secs(3600),
            ..ImageFiles::default()
        }
    }

    thread_local! {
        /// The clock of [`at_clock`]'s caches, set by each test on its own thread.
        static NOW: std::cell::Cell<SystemTime> = const { std::cell::Cell::new(SystemTime::UNIX_EPOCH) };
    }

    /// A cache whose looks are taken at the time the test last set with [`set_clock`].
    fn at_clock() -> ImageFiles {
        ImageFiles {
            clock: || NOW.with(std::cell::Cell::get),
            ..ImageFiles::default()
        }
    }

    fn set_clock(t: SystemTime) {
        NOW.with(|n| n.set(t));
    }

    struct Dir(crate::TestDir);
    impl Dir {
        fn new(tag: &str) -> Dir {
            Dir(crate::TestDir::new(&format!("img-{tag}")))
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).to_string_lossy().into_owned()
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
        let mut files = settled();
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

    /// #2548: an image rewritten in place within its modification-time tick, with the same length, leaves
    /// the stat as it was. Until the stat is settled ([`Look::vouches_for`], `RACY` after the mtime) the
    /// bytes are compared: the new picture shows, under a new version, and the same bytes again keep the
    /// decode (a hit). Once settled, the stat vouches and the file is not read.
    #[test]
    fn an_image_rewritten_within_its_mtime_tick_shows_the_new_picture() {
        use crate::persist::disk::RACY;
        let dir = Dir::new("racy");
        let p = dir.path("a.png");
        fs::write(&p, png(64, 48)).unwrap();
        let mtime = fs::metadata(&p).unwrap().modified().unwrap();
        let mut files = at_clock();
        // The looks are taken within the tick's settling time: the stat cannot vouch.
        set_clock(mtime + RACY / 2);
        let old = files.probe(&p).unwrap();
        assert_eq!(old.dims, Some((64, 48)));
        // The same length, in place, the modification time put back: an equal stat.
        let new_bytes = png(10, 20);
        assert_eq!(new_bytes.len(), png(64, 48).len());
        let mut w = OpenOptions::new().write(true).open(&p).unwrap();
        std::io::Write::write_all(&mut w, &new_bytes).unwrap();
        w.set_modified(mtime).unwrap();
        drop(w);
        let new = files.probe(&p).unwrap();
        assert_eq!(new.dims, Some((10, 20)), "the new picture");
        assert_ne!(new.generation, old.generation, "under a new version");
        assert_eq!(
            files.take_png(&p, old.generation),
            None,
            "not the old bytes"
        );
        assert_eq!(files.take_png(&p, new.generation), Some(new_bytes));
        let misses = files.stats().counts.misses;
        assert_eq!(files.probe(&p).unwrap().generation, new.generation);
        assert_eq!(
            files.stats().counts.misses,
            misses,
            "the same bytes again keep the decode"
        );
        // Settled: one more read, under a look taken past the settling time; then the stat vouches.
        set_clock(mtime + RACY * 2);
        assert_eq!(files.probe(&p).unwrap().dims, Some((10, 20)));
        let opens = files.opens();
        assert_eq!(files.probe(&p).unwrap().dims, Some((10, 20)));
        assert_eq!(
            files.opens(),
            opens,
            "a settled equal stat is not read again"
        );
    }

    /// The bytes read for a transmit are handed out only as the version the frame measured: a rewrite that
    /// even a settled stat cannot see (same length, the old modification time put back long after) sends
    /// nothing under the old id.
    #[test]
    fn a_transmit_reads_only_the_version_measured() {
        let dir = Dir::new("version");
        let p = dir.path("a.png");
        fs::write(&p, png(64, 48)).unwrap();
        let mtime = fs::metadata(&p).unwrap().modified().unwrap();
        let mut files = settled();
        let old = files.probe(&p).unwrap().generation;
        files.release();
        let mut w = OpenOptions::new().write(true).open(&p).unwrap();
        std::io::Write::write_all(&mut w, &png(10, 20)).unwrap();
        w.set_modified(mtime).unwrap();
        drop(w);
        assert_eq!(files.take_png(&p, old), None);
    }

    #[test]
    fn a_missing_or_non_png_file_has_no_dimensions_and_is_not_retried() {
        let dir = Dir::new("bad");
        let mut files = settled();
        assert_eq!(files.dims(&dir.path("none.png")), None);
        let p = dir.path("text.png");
        fs::write(&p, b"not a png").unwrap();
        assert_eq!(files.dims(&p), None);
        assert_eq!(files.take(&p), None);
        assert_eq!(files.dims(&p), None);
        assert_eq!(files.opens(), 1, "a failed read is cached under its look");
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
