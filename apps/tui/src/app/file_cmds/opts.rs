//! The `++opt` arguments of the file commands (`++ff`, `++bin`, `++enc`, `++bad`): how they change the
//! format a read or write uses.

use crate::input::{BadOpt, FileFormatOpt, FileOpts};
use crate::persist;
use crate::persist::encoding::{Eol, FileFormat};

/// A file command's `++opt`s with its `++enc=` name looked up (#2495). Every read and write format is built
/// from one, and [`FileArgs::check`] is the only way to make one from typed options, so a format is never
/// built from a name the encoding table lacks: the E474 cannot be skipped by a caller that forgot to ask.
#[derive(Clone, Copy, Default)]
pub(crate) struct FileArgs {
    opts: FileOpts,
    enc: Option<persist::codec::FileEncoding>,
}

impl FileArgs {
    /// `opts` with its `++enc=` looked up, or nvim's E474 for a name ruse's table lacks (RFC-0025 §2.2:
    /// nvim takes any name and hands it to iconv). Every file command checks it before it reads or writes
    /// anything.
    pub(crate) fn check(opts: FileOpts) -> Result<FileArgs, UnknownEncoding> {
        let enc = opts
            .enc
            .map(|n| {
                persist::codec::FileEncoding::from_name(n.as_str())
                    .map_err(|_| UnknownEncoding(n.as_str().to_string()))
            })
            .transpose()?;
        Ok(FileArgs { opts, enc })
    }

    /// No `++opt` but `++bin` when `on` (Emacs `find-file-literally`); there is no name to look up.
    pub(crate) fn literally(on: bool) -> FileArgs {
        FileArgs {
            opts: FileOpts {
                bin: on.then_some(true),
                ..FileOpts::default()
            },
            enc: None,
        }
    }

    /// The encoding `++enc=` named, looked up.
    pub(crate) fn enc(self) -> Option<persist::codec::FileEncoding> {
        self.enc
    }

    /// What `++bad=` asks a read to do with a byte it cannot decode; `keep` without one (RFC-0025 §3.1).
    pub(crate) fn bad(self) -> persist::codec::Bad {
        match self.opts.bad {
            None | Some(BadOpt::Keep) => persist::codec::Bad::Keep,
            Some(BadOpt::Drop) => persist::codec::Bad::Drop,
            Some(BadOpt::Char(c)) => persist::codec::Bad::Char(c),
        }
    }
}

/// `fmt` with the line ending a `++ff=` forces and the `'binary'` a `++bin` / `++nobin` sets. A read's
/// `++enc` is chosen before the line endings are found ([`persist::fenc::read`]); a write's is
/// [`with_write_opts`]'s.
pub(crate) fn with_ff(fmt: FileFormat, args: FileArgs) -> FileFormat {
    let opts = args.opts;
    let fmt = match opts.bin {
        // `++bin` reads with no conversion: the line ending, BOM and encoding detection do not apply (nvim's
        // `'fenc'` is empty after `:e ++bin`).
        Some(true) => FileFormat {
            eol: Eol::Lf,
            bom: false,
            eof: false,
            binary: true,
            encoding: persist::codec::FileEncoding::default(),
            ..fmt
        },
        Some(false) => FileFormat {
            binary: false,
            ..fmt
        },
        None => fmt,
    };
    match opts.ff {
        Some(FileFormatOpt::Mac) => FileFormat {
            eol: Eol::Cr,
            ..fmt
        },
        Some(FileFormatOpt::Unix) => FileFormat {
            eol: Eol::Lf,
            ..fmt
        },
        Some(FileFormatOpt::Dos) => FileFormat {
            eol: Eol::Crlf,
            ..fmt
        },
        None => fmt,
    }
}

/// The format a write uses: `fmt` with the command's `++ff`, `++bin` and `++enc` (`:w ++enc=latin1` writes
/// Latin-1 and leaves `'fenc'` as it was, RFC-0025 §4.2).
pub(super) fn with_write_opts(fmt: FileFormat, args: FileArgs) -> FileFormat {
    let fmt = with_ff(fmt, args);
    match args.enc {
        Some(encoding) => FileFormat { encoding, ..fmt },
        None => fmt,
    }
}

/// A `++enc=` name ruse's encoding table lacks. `Display` is nvim's message (`E474`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UnknownEncoding(pub(crate) String);

impl std::fmt::Display for UnknownEncoding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "E474: Invalid argument: fenc={}", self.0)
    }
}

/// The status line shows it as it is (`Status::error` takes `impl Into<String>`).
impl From<UnknownEncoding> for String {
    fn from(e: UnknownEncoding) -> String {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(line: &str) -> FileOpts {
        match crate::input::parse_ex(line) {
            crate::input::Ex::Write(w) => w.opts,
            other => panic!("{line}: {other:?}"),
        }
    }

    /// #2495: a `++enc` name the table lacks gives E474 from the one constructor, so no format is built
    /// from it; a known name is the format's encoding on a write.
    #[test]
    fn an_unknown_enc_is_refused_where_the_args_are_made() {
        let e = FileArgs::check(opts("w ++enc=nosuch x"))
            .err()
            .expect("E474");
        assert_eq!(e.to_string(), "E474: Invalid argument: fenc=nosuch");
        let args = FileArgs::check(opts("w ++enc=latin1 x")).expect("latin1 is known");
        let fmt = with_write_opts(FileFormat::default(), args);
        assert_eq!(fmt.encoding.name(), "latin1");
        assert_eq!(
            with_write_opts(FileFormat::default(), FileArgs::default())
                .encoding
                .name(),
            FileFormat::default().encoding.name(),
        );
    }
}
