//! The environment every child process starts with, built in one place (#1934) so the
//! spawn sites cannot drift apart. Each site names its [`ChildClass`]:
//!
//! | Class | Sites | Environment |
//! | --- | --- | --- |
//! | [`ChildClass::Terminal`] | `:terminal` (`pty.rs`) | inherited, outer-terminal variables replaced or dropped (below) |
//! | [`ChildClass::Shell`] | `:!`, `:r !`, `:w !`, the filters, `formatprg`/`equalprg` (`shell.rs`) | inherited |
//! | [`ChildClass::Helper`] | the clipboard tools and their `PATH` probe (`clipboard.rs`) | inherited |
//! | [`ChildClass::Transport`] | `ruse agent` and `ssh … ruse agent` (`remote/transport.rs`) | inherited |
//! | [`ChildClass::Workspace`] | language servers (`lsp/client.rs`) | inherited |
//!
//! Only `Terminal` changes anything today. Which variables a language server should receive is an open
//! decision (#1934, an RFC in review); until it is made, `Workspace` inherits like the rest.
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

/// Who a child is started for, which decides its environment (see the module table).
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
    /// A program started on the workspace's behalf (language servers).
    Workspace,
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
        ChildClass::Shell | ChildClass::Helper | ChildClass::Transport | ChildClass::Workspace => {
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
    if env != outer {
        cmd.env_clear();
        cmd.envs(env);
    }
}

#[cfg(test)]
mod tests;
