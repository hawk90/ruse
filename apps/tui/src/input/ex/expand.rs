//! `!`, `%` and `#` expansion with the `:p:h:t:r:e` filename modifiers. Split from `ex.rs` (#1385).

/// Why a cmdline-special expansion ([`expand_bang`], [`expand_filename`]) failed. `Display` is nvim's
/// message, shown on the status line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExpandError {
    /// A `!` with no previous shell command (`E34`).
    NoPreviousCommand,
    /// A `%` (or `#`) that names no file (`E499`).
    EmptyFileName,
    /// A `#` with no alternate file (`E194`).
    NoAlternateFile,
}

impl std::fmt::Display for ExpandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ExpandError::NoPreviousCommand => "E34: No previous command",
            ExpandError::EmptyFileName => {
                "E499: Empty file name for '%' or '#', only works with \":p:h\""
            }
            ExpandError::NoAlternateFile => "E194: No alternate file name to substitute for '#'",
        })
    }
}

/// Expand the `!` in a shell command (`:!`, `:{range}!`, `:r !`): each unescaped `!` becomes the previous
/// shell command (`:help :!`), so `:!!` repeats it; `\!` is a literal `!`. With no previous command a `!`
/// is `E34`.
///
/// # Errors
/// [`ExpandError::NoPreviousCommand`] when `cmd` holds an unescaped `!` and `prev` is `None`.
pub fn expand_bang(cmd: &str, prev: Option<&str>) -> Result<String, ExpandError> {
    let mut out = String::with_capacity(cmd.len());
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'!') => {
                out.push('!');
                chars.next();
            }
            '!' => out.push_str(prev.ok_or(ExpandError::NoPreviousCommand)?),
            _ => out.push(c),
        }
    }
    Ok(out)
}

/// The file names a cmdline-special character stands for ([`expand_filename`]).
#[derive(Clone, Copy, Default, Debug)]
pub struct FileNames<'a> {
    /// `%`: the focused buffer's file.
    pub current: Option<&'a str>,
    /// `#`: the alternate buffer's file.
    pub alternate: Option<&'a str>,
    /// `#{n}`: buffer `n`'s file, for every buffer that has one.
    pub buffers: &'a [(u64, String)],
}

/// Expand the cmdline-special file names in a file argument or shell command (`:help cmdline-special`):
/// `%` is the current file name, `#` the alternate one and `#{n}` buffer `n`'s; `\%` and `\#` are literal.
/// Each may be followed by file-name modifiers (`:help filename-modifiers`), applied left to right: `:p`
/// (full path), `:~` (relative to the home directory), `:.` (relative to the working directory), `:h`
/// (head), `:t` (tail), `:r` (root) and `:e` (extension; `:e:e` takes two). Other modifiers (`:s`, `:gs`,
/// `:S`) are not modeled and stay as text.
///
/// # Errors
/// [`ExpandError::EmptyFileName`] when `%` names no file, [`ExpandError::NoAlternateFile`] when there is no
/// alternate file for `#` or no buffer `n` with a file for `#{n}`.
pub fn expand_filename(arg: &str, names: &FileNames<'_>) -> Result<String, ExpandError> {
    expand_specials(arg, names, false)
}

/// Expand one file-name argument (`:e :w :r :sav :sp :find :drop :file :cd`) as nvim's `expand_filename`
/// does on Unix (round 2 G2): `%`/`#` as [`expand_filename`] (a name taken whole, its own backslashes
/// kept: a recorded deviation, nvim 0.13.0 halves them too, `docs/parity/neovim.md`), every other backslash
/// halved (`backslash_halve`: `\X` is `X` for any `X`, so `a\b` is `ab`,
/// `\ ` a space, `\\` one backslash, `\~` a literal `~`), and a leading unescaped `~` or `~/` the home
/// directory ([`home_expanded`]). `$VAR` is not expanded (#2652).
///
/// # Errors
/// As [`expand_filename`].
pub fn expand_file_arg(arg: &str, names: &FileNames<'_>) -> Result<String, ExpandError> {
    let tilde = if arg.starts_with("~/") {
        2
    } else {
        usize::from(arg == "~")
    };
    let body = expand_specials(&arg[tilde..], names, true)?;
    if tilde == 0 {
        return Ok(body);
    }
    let name = format!("{}{body}", &arg[..tilde]);
    Ok(home_expanded(&name).unwrap_or(name))
}

/// [`expand_filename`], and with `halve` every other `\X` also `X` ([`expand_file_arg`]).
fn expand_specials(arg: &str, names: &FileNames<'_>, halve: bool) -> Result<String, ExpandError> {
    let mut out = String::with_capacity(arg.len());
    let mut rest = arg;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        let name = match c {
            '\\' if rest.starts_with(['%', '#']) || (halve && !rest.is_empty()) => {
                let next = rest.chars().next().map_or(0, char::len_utf8);
                out.push_str(&rest[..next]);
                rest = &rest[next..];
                continue;
            }
            '%' => names.current.ok_or(ExpandError::EmptyFileName)?.to_string(),
            '#' => {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                if digits == 0 {
                    names
                        .alternate
                        .ok_or(ExpandError::NoAlternateFile)?
                        .to_string()
                } else {
                    let n: Option<u64> = rest[..digits].parse().ok();
                    rest = &rest[digits..];
                    names
                        .buffers
                        .iter()
                        .find(|(id, _)| Some(*id) == n)
                        .map(|(_, name)| name.clone())
                        .ok_or(ExpandError::NoAlternateFile)?
                }
            }
            c => {
                out.push(c);
                continue;
            }
        };
        let (name, after) = apply_filename_modifiers(name, rest);
        out.push_str(&name);
        rest = after;
    }
    Ok(out)
}

/// Apply the file-name modifiers at the start of `mods` to `name`; returns the result and the text after
/// the modifiers.
fn apply_filename_modifiers(mut name: String, mut mods: &str) -> (String, &str) {
    // `:e` after `:e` widens the extension by one (`k.tar.gz` -> `gz` -> `tar.gz`): the name before the
    // first `:e`, and how many extensions to keep.
    let mut ext_of: Option<(String, usize)> = None;
    while let Some(m) = mods.strip_prefix(':').and_then(|r| r.chars().next()) {
        if !"p~.htre".contains(m) {
            break;
        }
        mods = &mods[2..];
        if m != 'e' {
            ext_of = None;
        }
        name = match m {
            'p' => full_path(&name),
            '~' => home_relative(&full_path(&name)).unwrap_or(name),
            '.' => cwd_relative(&full_path(&name)).unwrap_or(name),
            'h' => head(&name),
            't' => name.rsplit('/').next().unwrap_or("").to_string(),
            'r' => {
                let (root, _) = split_extension(&name);
                root.to_string()
            }
            _ => {
                let (base, n) = match ext_of.take() {
                    Some((base, n)) => (base, n + 1),
                    None => (name.clone(), 1),
                };
                let mut root = base.as_str();
                for _ in 0..n {
                    root = split_extension(root).0;
                }
                let ext = base
                    .get(root.len()..)
                    .and_then(|e| e.strip_prefix('.'))
                    .unwrap_or("")
                    .to_string();
                ext_of = Some((base, n));
                ext
            }
        };
    }
    (name, mods)
}

/// `:p`: the absolute path (a directory gets a trailing `/`, as in Vim).
fn full_path(name: &str) -> String {
    let path = std::path::Path::new(name);
    let abs =
        std::path::absolute(path).map_or_else(|_| name.to_string(), |p| p.display().to_string());
    let abs = abs.replace("/./", "/");
    if path.is_dir() && !abs.ends_with('/') {
        format!("{abs}/")
    } else {
        abs
    }
}

/// `:~`: `abs` with the home directory written `~`, when it is under it. The one `~` abbreviation: the
/// Emacs file prompts' default directory takes it too (`abbreviate-file-name`).
pub(crate) fn home_relative(abs: &str) -> Option<String> {
    home_relative_to(abs, &std::env::var("HOME").ok()?)
}

/// [`home_relative`] against the home directory `home`; none when it is empty, or when `abs` only shares
/// a prefix with it (`/home/ab` is not under `/home/a`). A home of `/` abbreviates only `/` itself, to `~`
/// (nvim 0.13 `fnamemodify("/", ":~")`); every other name keeps its root (`/srv/x/` stays, as nvim's and
/// Emacs's `abbreviate-file-name` keep it).
pub(crate) fn home_relative_to(abs: &str, home: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return (abs == "/").then(|| "~".to_string());
    }
    let rest = abs.strip_prefix(home)?;
    (rest.is_empty() || rest.starts_with('/')).then(|| format!("~{rest}"))
}

/// `name` with a leading `~` (alone, or before a `/`) written as the home directory: the one `~` expansion,
/// the inverse of [`home_relative`]. `:cd ~/x`, the `~/` of a completed file name, the Emacs file prompts
/// (`expand-file-name`) and the directory options take it (#2539). `None` when `name` does not start with
/// `~` there (`~x` names a user, which ruse does not look up) or there is no home directory.
pub(crate) fn home_expanded(name: &str) -> Option<String> {
    home_expanded_to(name, &std::env::var("HOME").ok()?)
}

/// [`home_expanded`] against the home directory `home`; none when it is empty. The home's trailing `/`s go
/// before a `/` is put after it (`HOME=/h/u/` gives `/h/u/x` for `~/x`, as nvim's `expand('~/x')` and
/// Emacs's `expand-file-name` give), so a home of `/` gives `/x`, and `~` alone is `/`.
pub(crate) fn home_expanded_to(name: &str, home: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    let rest = name.strip_prefix('~')?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let home = home.trim_end_matches('/');
    Some(if rest.is_empty() {
        if home.is_empty() { "/" } else { home }.to_string()
    } else {
        format!("{home}{rest}")
    })
}

/// `:.`: `abs` relative to the working directory, when it is under it.
fn cwd_relative(abs: &str) -> Option<String> {
    let cwd = std::env::current_dir().ok()?;
    let cwd = cwd.to_str()?.trim_end_matches('/');
    let rest = abs.strip_prefix(cwd)?.strip_prefix('/')?;
    Some(if rest.is_empty() {
        ".".into()
    } else {
        rest.into()
    })
}

/// `:h`: the name without its last component (`.` when it has no directory part); a trailing `/` alone
/// is removed first.
fn head(name: &str) -> String {
    if let Some(dir) = name.strip_suffix('/').filter(|d| !d.is_empty()) {
        return dir.to_string();
    }
    match name.rfind('/') {
        Some(0) => "/".into(),
        Some(i) => name[..i].to_string(),
        None => ".".into(),
    }
}

/// Split the last extension off `name`: `("dir/k.tar", "gz")` for `dir/k.tar.gz`. A dot that starts the
/// tail (`.bashrc`) is not an extension.
fn split_extension(name: &str) -> (&str, &str) {
    let tail_at = name.rfind('/').map_or(0, |i| i + 1);
    match name[tail_at..].rfind('.') {
        Some(i) if i > 0 => (&name[..tail_at + i], &name[tail_at + i + 1..]),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::{home_expanded_to, home_relative_to};

    /// Emacs 31.1 `abbreviate-file-name` and Vim's `:~`: the home directory itself and what is under it
    /// take `~`; a name that only shares a prefix with it does not, and no home abbreviates nothing.
    #[test]
    fn home_relative_needs_a_whole_component() {
        assert_eq!(
            home_relative_to("/h/u/src/", "/h/u").as_deref(),
            Some("~/src/")
        );
        assert_eq!(home_relative_to("/h/u/", "/h/u/").as_deref(), Some("~/"));
        assert_eq!(home_relative_to("/h/u", "/h/u").as_deref(), Some("~"));
        assert_eq!(home_relative_to("/h/uv/", "/h/u"), None);
        assert_eq!(home_relative_to("/elsewhere/", "/h/u"), None);
        assert_eq!(home_relative_to("/h/u/", ""), None);
        // A home of `/` (nvim 0.13 with `HOME=/`: `fnamemodify("/srv/x/", ":~")` is `/srv/x/`,
        // `fnamemodify("/", ":~")` is `~`).
        assert_eq!(home_relative_to("/srv/x/", "/"), None);
        assert_eq!(home_relative_to("/", "/").as_deref(), Some("~"));
        assert_eq!(home_relative_to("/", "//").as_deref(), Some("~"));
        // A home with a trailing `/` (Emacs 31.1, `HOME=/h/ab/`: `/h/ab/x/` is `~/x/`, `/h/abc/` stays;
        // nvim 0.13 leaves `/h/ab/x` whole there, a quirk not followed).
        assert_eq!(
            home_relative_to("/h/ab/x/", "/h/ab/").as_deref(),
            Some("~/x/")
        );
        assert_eq!(home_relative_to("/h/abc/", "/h/ab/"), None);
    }

    /// `~` and `~/…` take the home directory; a home's trailing `/` is not doubled, a home of `/` gives a
    /// root name, and `~x` (a user's home) or no home leaves the name. nvim 0.13 `expand()` and Emacs 31.1
    /// `expand-file-name`: `HOME=/h/ab` and `HOME=/h/ab/` both give `/h/ab/x` and `/h/ab`; nvim with
    /// `HOME=/` gives `/x` and `/` (Emacs `//x`, which its file functions read as `/x`).
    #[test]
    fn home_expanded_takes_the_home_directory() {
        for home in ["/h/ab", "/h/ab/", "/h/ab//"] {
            assert_eq!(home_expanded_to("~/x", home).as_deref(), Some("/h/ab/x"));
            assert_eq!(home_expanded_to("~", home).as_deref(), Some("/h/ab"));
            assert_eq!(home_expanded_to("~/", home).as_deref(), Some("/h/ab/"));
        }
        assert_eq!(home_expanded_to("~/x", "/").as_deref(), Some("/x"));
        assert_eq!(home_expanded_to("~", "/").as_deref(), Some("/"));
        assert_eq!(home_expanded_to("~x", "/h/ab"), None);
        assert_eq!(home_expanded_to("x/~", "/h/ab"), None);
        assert_eq!(home_expanded_to("~/x", ""), None);
        // The round trip: what is expanded abbreviates back.
        let abs = home_expanded_to("~/src/", "/h/u/").unwrap();
        assert_eq!(home_relative_to(&abs, "/h/u/").as_deref(), Some("~/src/"));
    }
}
