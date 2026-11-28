//! `'shell'` and `'shellcmdflag'` (#628) through the real key path: `:set` shows and writes them, and every
//! shell-out (`:r !`, `:{range}!`, `:w !`, `:!`, `gq` under `'formatprg'`) and `:terminal` runs through
//! them. Values and messages are nvim v0.12.6's (`nvim --clean`): the defaults are `$SHELL` (or `sh`) and
//! `-c`, the argv is `'shell'` `'shellcmdflag'` `{cmd}`, and an empty `'shell'` is E91.

#![cfg(unix)]

use ruse_tui::headless::Headless;

fn status_after(keys: &str) -> String {
    let mut h = Headless::vim("x\n");
    h.keys(keys);
    h.status().to_string()
}

/// `'shell'` that prints `'shellcmdflag'` and the command, each followed by a comma.
const PRINTF: &str = ":set shell=printf\\ %s, shcf=flag<CR>";

#[test]
fn defaults_are_nvims() {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "sh".into());
    assert_eq!(status_after(":set sh?<CR>"), format!("  shell={shell}"));
    assert_eq!(status_after(":set shcf?<CR>"), "  shellcmdflag=-c");
    assert_eq!(
        status_after(":set shell=bash\\ -l<CR>:set shell?<CR>"),
        "  shell=bash -l"
    );
    assert_eq!(
        status_after(":set shell=zsh<CR>:set shell&<CR>:set shell?<CR>"),
        format!("  shell={shell}")
    );
}

#[test]
fn read_and_filter_run_through_shell_and_cmdflag() {
    let mut h = Headless::vim("x\n");
    h.keys(&format!("{PRINTF}:r !the cmd<CR>"));
    assert_eq!(h.text(), "x\nflag,the cmd,\n");
    let mut h = Headless::vim("one\ntwo\n");
    h.keys(&format!("{PRINTF}:%!sort<CR>"));
    assert_eq!(h.text(), "flag,sort,\n");
}

#[test]
fn write_pipe_and_bang_run_through_shell_and_cmdflag() {
    assert_eq!(status_after(&format!("{PRINTF}:w !wc<CR>")), "flag,wc,");
    assert_eq!(status_after(&format!("{PRINTF}:!ls<CR>")), "flag,ls,");
}

#[test]
fn formatprg_runs_through_shell_and_cmdflag() {
    let mut h = Headless::vim("b\na\n");
    h.keys(&format!("{PRINTF}:set fp=sort<CR>gqj"));
    assert_eq!(h.text(), "flag,sort,\n");
}

#[test]
fn an_empty_shell_is_e91() {
    for cmd in [":!ls", ":r !ls", ":terminal", ":terminal ls"] {
        assert_eq!(
            status_after(&format!(":set shell=<CR>{cmd}<CR>")),
            "E91: 'shell' option is empty",
            "{cmd}"
        );
    }
}
