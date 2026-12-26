//! `'shelltemp'` (#1815): a shell-out through temp files, as nvim's `do_filter` runs one, in a fresh
//! owner-only directory removed afterwards.

use super::run::{run, Partial};
use super::{keep_interrupted, Shell, ShellError, ShellOutput};

/// `'shelltemp'` (#1815): run `cmd` as nvim's `do_filter` does with temp files. `input` goes to a temp
/// file the command reads with `<`; with `read_output`, the command's output goes through `'shellredir'`
/// to another, which is then read (at most `limit` bytes; past it the result is marked truncated), and
/// what it still wrote to the pipe is [`ShellOutput::shown`]. Without `read_output` the pipe output is
/// the result, as for `:w !`. An interrupted command's output file is read all the same: it holds what
/// the command wrote before it was stopped (nvim reads it, #1747). The files live in a fresh owner-only
/// directory, removed afterwards.
pub(super) fn through_temp(
    sh: &Shell,
    cmd: &str,
    input: Option<&[u8]>,
    read_output: bool,
    limit: usize,
) -> Result<ShellOutput, ShellError> {
    let dir = TempDir::new().map_err(ShellError::TempFile)?;
    let mut next = 0;
    let mut file = || {
        let path = dir.0.join(next.to_string());
        next += 1;
        path
    };
    let in_path = match input {
        Some(bytes) => {
            let path = file();
            write_new(&path, bytes).map_err(ShellError::TempFile)?;
            Some(path)
        }
        None => None,
    };
    let out_path = read_output.then(&mut file);
    let shown = |p: &Option<std::path::PathBuf>| p.as_ref().map(|p| p.display().to_string());
    let line = sh.ex_line(cmd, shown(&in_path).as_deref(), shown(&out_path).as_deref());
    let partial = if read_output {
        Partial::Keep
    } else {
        Partial::Discard
    };
    let piped = run(sh, &line, None, limit, partial)?;
    let Some(out_path) = out_path else {
        return Ok(piped);
    };
    // A filter or read takes the interrupt before its output file is read, as `do_filter` resets
    // `got_int` right after the shell: a file the interrupted shell never made is an error, and the
    // interrupt is still taken (#2201).
    let piped = keep_interrupted(piped);
    let Ok(raw) = read_capped(&out_path, limit) else {
        return Err(ShellError::NoOutputFile(out_path));
    };
    let truncated = piped.truncated || raw.len() > limit;
    let mut raw = raw;
    raw.truncate(limit);
    Ok(ShellOutput {
        text: String::from_utf8_lossy(&raw).into_owned(),
        raw,
        shown: piped.text,
        code: piped.code,
        truncated,
        interrupted: piped.interrupted,
    })
}

/// A fresh, owner-only (`0700`) directory under the system temp directory for one `'shelltemp'` command,
/// removed with what is in it when dropped. Made with `mkdir`, which fails rather than reuse a name.
pub(super) struct TempDir(pub(super) std::path::PathBuf);

impl TempDir {
    pub(super) fn new() -> std::io::Result<TempDir> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir();
        let mut last = None;
        for _ in 0..16 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("ruse-shell-{}-{seq}-{nanos:x}", std::process::id()));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            match builder.create(&path) {
                Ok(()) => return Ok(TempDir(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last.unwrap_or_else(|| std::io::Error::other("no free temp directory name")))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write `bytes` to a new owner-only file at `path` (never an existing one).
pub(super) fn write_new(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)?.write_all(bytes)
}

/// The first `limit + 1` bytes of the file at `path`: one past the limit tells a cut-off output.
fn read_capped(path: &std::path::Path, limit: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut raw = Vec::new();
    std::fs::File::open(path)?
        .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut raw)?;
    Ok(raw)
}
