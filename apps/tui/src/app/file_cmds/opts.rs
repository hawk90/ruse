//! The `++opt` arguments of the file commands (`++ff`, `++bin`, `++enc`, `++bad`): how they change the
//! format a read or write uses.

use crate::input::{BadOpt, FileFormatOpt, FileOpts};
use crate::persist;
use crate::persist::encoding::{Eol, FileFormat};

/// `fmt` with the line ending a `++ff=` forces and the `'binary'` a `++bin` / `++nobin` sets. A read's
/// `++enc` is chosen before the line endings are found ([`persist::fenc::read`]); a write's is
/// [`with_write_opts`]'s.
pub(crate) fn with_ff(fmt: FileFormat, opts: FileOpts) -> FileFormat {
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
pub(super) fn with_write_opts(fmt: FileFormat, opts: FileOpts) -> FileFormat {
    let fmt = with_ff(fmt, opts);
    match enc_opt(opts) {
        Ok(Some(encoding)) => FileFormat { encoding, ..fmt },
        _ => fmt,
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

/// The encoding `++enc=` names, or nvim's E474 for a name ruse's table lacks (RFC-0025 §2.2: nvim takes any
/// name and hands it to iconv). Every file command checks it before it reads or writes anything.
pub(crate) fn enc_opt(
    opts: FileOpts,
) -> Result<Option<persist::codec::FileEncoding>, UnknownEncoding> {
    opts.enc
        .map(|n| {
            persist::codec::FileEncoding::from_name(n.as_str())
                .map_err(|_| UnknownEncoding(n.as_str().to_string()))
        })
        .transpose()
}

/// What `++bad=` asks a read to do with a byte it cannot decode; `keep` without one (RFC-0025 §3.1).
pub(crate) fn bad_opt(opts: FileOpts) -> persist::codec::Bad {
    match opts.bad {
        None | Some(BadOpt::Keep) => persist::codec::Bad::Keep,
        Some(BadOpt::Drop) => persist::codec::Bad::Drop,
        Some(BadOpt::Char(c)) => persist::codec::Bad::Char(c),
    }
}
