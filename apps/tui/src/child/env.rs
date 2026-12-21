//! The environment every child process starts with, built in one place (#1934) so the
//! spawn sites cannot drift apart. Each site names its [`ChildClass`]:
//!
//! | Class | Sites | Environment |
//! | --- | --- | --- |
//! | [`ChildClass::Terminal`] | `:terminal` (`pty.rs`) | inherited, outer-terminal variables replaced or dropped (below) |
//! | [`ChildClass::Shell`] | `:!`, `:r !`, `:w !`, the filters, `formatprg`/`equalprg` (`shell.rs`) | inherited |
//! | [`ChildClass::Helper`] | the clipboard tools and their `PATH` probe (`clipboard.rs`) | inherited |
//! | [`ChildClass::Transport`] | `ruse agent` and `ssh … ruse agent` (`remote/transport.rs`) | inherited |
//! | `Workspace` ([`build_workspace`]) | language servers (`lsp/client.rs`) | inherited minus `lsp.env.drop`, unless `lsp.env.pass` |
//!
//! A `Workspace` child (D-077, RFC-0035) inherits everything by default, as in nvim. ruse reports the
//! received names that look like credentials ([`REPORT_SET`]): `:checkhealth` lists them and a
//! once-per-session notice points there. The user's `lsp.env.drop` holds names back and `lsp.env.pass`
//! keeps some anyway; `PATH` is always kept. Names only: no value is ever read into a report.
//!
//! A `Terminal` child talks to ruse's grid, not to the terminal ruse runs in, so the outer `TERM` (say
//! `tmux-256color` or `xterm-kitty`) would make it send sequences the grid does not implement. As nvim 0.12.6
//! does for `:terminal` (`create_environment` in `eval/funcs.c`), the child gets:
//!
//! - `TERM=xterm-256color`: the grid's cursor, erase, insert/delete, scroll-region, alt-screen, SGR and
//!   256-color sequences are xterm's, and the key encoder sends xterm's keys.
//! - `COLORTERM=truecolor`: the grid keeps 24-bit SGR colors and the renderer paints them (nvim sets it when
//!   `'termguicolors'` is on; ruse always paints truecolor).
//! - `RUSE_PID=<the editor's pid>`: the nested-instance marker. `RUSE` itself is reserved for a future
//!   server address, as nvim's `NVIM` holds `v:servername` (a socket that nvr, `--remote-ui` and child nvims
//!   connect to); ruse has no server yet, so the child gets no `RUSE`, not even an inherited one (#1907).
//! - No `COLUMNS`, `LINES`, `TERMCAP` or `COLORFGBG`: they describe the outer terminal. nvim drops the same.
//!
//! Every other variable is inherited unchanged.

use std::ffi::OsString;
use std::process::Command;

/// `TERM` for a PTY child (nvim's `:terminal` value).
pub const CHILD_TERM: &str = "xterm-256color";

/// `COLORTERM` for a PTY child: the grid keeps 24-bit colors.
pub const CHILD_COLORTERM: &str = "truecolor";

/// The nested-instance variable a PTY child gets, holding the editor's pid.
pub const NESTED_VAR: &str = "RUSE_PID";

/// Reserved for the editor's server address (nvim's `NVIM`); unset in a PTY child until ruse has a server.
const SERVER_VAR: &str = "RUSE";

/// Outer-terminal variables a PTY child does not inherit (nvim's `pty_ignored_env_vars`, less the ones
/// set below and nvim's own `VIM`/`VIMRUNTIME`).
const DROPPED: [&str; 4] = ["COLUMNS", "LINES", "TERMCAP", "COLORFGBG"];

/// Who a user-run child is started for, which decides its environment (see the module table). A program
/// started on the workspace's behalf takes its environment from a policy instead ([`apply_workspace`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildClass {
    /// A `:terminal` job; `pid` is the editor's, for [`NESTED_VAR`].
    // Only the unix PTY (`pty.rs`) starts a `:terminal` child.
    #[cfg_attr(not(unix), allow(dead_code))]
    Terminal { pid: u32 },
    /// A shell command the user runs (`:!`, filters, `formatprg`/`equalprg`).
    Shell,
    /// A tool ruse picks for the user's own action (the clipboard tools).
    Helper,
    /// The remote agent's launch command.
    Transport,
}

/// The environment a child of `class` starts with, from the editor's `outer` one. For `Terminal`: `outer`
/// without the variables replaced or dropped (and the reserved `RUSE`), then `TERM`, `COLORTERM` and
/// [`NESTED_VAR`]. Every other class gets `outer` unchanged, in order.
pub fn build(
    class: ChildClass,
    outer: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    match class {
        ChildClass::Terminal { pid } => terminal(outer, pid),
        ChildClass::Shell | ChildClass::Helper | ChildClass::Transport => {
            outer.into_iter().collect()
        }
    }
}

fn terminal(
    outer: impl IntoIterator<Item = (OsString, OsString)>,
    pid: u32,
) -> Vec<(OsString, OsString)> {
    let set = [
        ("TERM", OsString::from(CHILD_TERM)),
        ("COLORTERM", OsString::from(CHILD_COLORTERM)),
        (NESTED_VAR, OsString::from(pid.to_string())),
    ];
    let mut env: Vec<(OsString, OsString)> = outer
        .into_iter()
        .filter(|(k, _)| {
            k != SERVER_VAR
                && !DROPPED.iter().any(|d| k == d)
                && !set.iter().any(|(name, _)| k == name)
        })
        .collect();
    env.extend(set.into_iter().map(|(k, v)| (OsString::from(k), v)));
    env
}

/// The name patterns ruse reports a language server received: the credential-shaped suffixes and infixes
/// of RFC-0035 §4 (all 20 conventional secret-valued names; not `TOKENIZERS_PARALLELISM`,
/// `PASSWORD_STORE_DIR` or `SSH_AUTH_SOCK`). Reporting only: what a child receives is `lsp.env.*`'s.
pub const REPORT_SET: [&str; 12] = [
    "*TOKEN",
    "*SECRET*",
    "*PASSWORD",
    "*PASSWD",
    "*PASSPHRASE",
    "*_CREDENTIALS",
    "*_KEY",
    "*_KEY_ID",
    "*APIKEY*",
    "*API_KEY*",
    "*_AUTH",
    "*_PAT",
];

/// Whether variable `name` matches `pattern`: `*` matches any run of characters, possibly empty; every
/// other character matches itself, ASCII case-insensitively. A name that is not valid Unicode matches only
/// a pattern made of `*` alone.
pub fn matches(pattern: &str, name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return pattern.bytes().all(|b| b == b'*');
    };
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    // Greedy two-pointer glob: on a mismatch, let the last `*` absorb one more byte.
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && p[i].eq_ignore_ascii_case(&n[j]) {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&b| b == b'*')
}

/// The config item rule for `lsp.env.drop` / `lsp.env.pass`: a pattern is non-empty and holds no `=` and no
/// NUL (neither can be in a variable name). A list with a bad item is rejected whole.
pub fn pattern_rule(pattern: &str) -> Result<(), &'static str> {
    if pattern.is_empty() {
        Err("is empty")
    } else if pattern.contains('=') {
        Err("holds '=', which no variable name can")
    } else if pattern.contains('\0') {
        Err("holds NUL, which no variable name can")
    } else {
        Ok(())
    }
}

/// What a `Workspace` child does not inherit (`lsp.env.drop`) and keeps anyway (`lsp.env.pass`). Both are
/// empty by default: the child inherits everything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvPolicy {
    pub drop: Vec<String>,
    pub pass: Vec<String>,
}

/// The names (never values) a `Workspace` child's environment was reported by: `received` are the kept
/// names matching [`REPORT_SET`], `held_back` the names `drop` removed. Each in the outer order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvReport {
    pub received: Vec<String>,
    pub held_back: Vec<String>,
}

/// A `Workspace` child's environment from the editor's `outer` one: `outer` without the names matching a
/// `drop` pattern, unless a `pass` pattern matches; `PATH` (any case) always stays. With the default policy
/// it is `outer` unchanged, in order.
pub fn build_workspace(
    outer: impl IntoIterator<Item = (OsString, OsString)>,
    policy: &EnvPolicy,
) -> (Vec<(OsString, OsString)>, EnvReport) {
    let any = |set: &[String], k: &std::ffi::OsStr| set.iter().any(|p| matches(p, k));
    let mut report = EnvReport::default();
    let env = outer
        .into_iter()
        .filter(|(k, _)| {
            let keep =
                k.eq_ignore_ascii_case("PATH") || !any(&policy.drop, k) || any(&policy.pass, k);
            let name = || k.to_string_lossy().into_owned();
            if !keep {
                report.held_back.push(name());
            } else if REPORT_SET.iter().any(|p| matches(p, k)) {
                report.received.push(name());
            }
            keep
        })
        .collect();
    (env, report)
}

/// Give `cmd` a `Workspace` child's environment under `policy`, built from `outer`; the report says what
/// it received and what was held back. When nothing is held back `cmd` is not touched, as in [`apply_from`].
pub fn apply_workspace(
    cmd: &mut Command,
    policy: &EnvPolicy,
    outer: impl IntoIterator<Item = (OsString, OsString)>,
) -> EnvReport {
    let outer: Vec<(OsString, OsString)> = outer.into_iter().collect();
    let (env, report) = build_workspace(outer.iter().cloned(), policy);
    set_env(cmd, &outer, env);
    report
}

/// Give `cmd` the environment of a `class` child, built from the editor's environment.
pub fn apply(cmd: &mut Command, class: ChildClass) {
    apply_from(cmd, class, std::env::vars_os());
}

/// [`apply`] over a given `outer` environment. When the class leaves `outer` as it is, `cmd` is not
/// touched, so the child inherits the editor's environment exactly as the OS holds it (its order, and any
/// entry `vars_os` does not report). Otherwise `cmd` gets exactly the built environment.
pub(crate) fn apply_from(
    cmd: &mut Command,
    class: ChildClass,
    outer: impl IntoIterator<Item = (OsString, OsString)>,
) {
    let outer: Vec<(OsString, OsString)> = outer.into_iter().collect();
    let env = build(class, outer.iter().cloned());
    set_env(cmd, &outer, env);
}

/// `cmd` gets exactly `env`, unless it equals `outer` (then `cmd` is left to inherit as the OS holds it).
/// Replacing clears any variable set on `cmd` before.
fn set_env(cmd: &mut Command, outer: &[(OsString, OsString)], env: Vec<(OsString, OsString)>) {
    if env != outer {
        cmd.env_clear();
        cmd.envs(env);
    }
}

#[cfg(test)]
mod tests;
