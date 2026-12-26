//! `'shell'` and `'shellcmdflag'` (#628) through the real key path: `:set` shows and writes them, and every
//! shell-out (`:r !`, `:{range}!`, `:w !`, `:!`, `gq` under `'formatprg'`) and `:terminal` runs through
//! them. Values and messages are nvim v0.12.6's (`nvim --clean`): the defaults are `$SHELL` (or `sh`) and
//! `-c`, the argv is `'shell'` `'shellcmdflag'` `{cmd}`, and an empty `'shell'` is E91. #1815 adds the
//! quoting options, `'shellredir'` and `'shelltemp'`.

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
    assert_eq!(
        status_after(&format!("{PRINTF}:w !wc<CR>")),
        ":w !wc\nflag,wc,"
    );
    assert_eq!(status_after(&format!("{PRINTF}:!ls<CR>")), ":!ls\nflag,ls,");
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

/// #1815: the rest of the family at nvim v0.12.6's defaults (`nvim --clean`): empty quotes,
/// `'noshelltemp'` and `'shellredir'` from `$SHELL`'s name.
#[test]
fn the_quote_redir_and_temp_defaults_are_nvims() {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "sh".into());
    for (q, want) in [
        ("shq", "  shellquote="),
        ("sxq", "  shellxquote="),
        ("sxe", "  shellxescape="),
        ("stmp", "noshelltemp"),
    ] {
        assert_eq!(status_after(&format!(":set {q}?<CR>")), want, "{q}");
    }
    let redir = ruse_tui::platform::shell::default_redir(&shell);
    assert_eq!(
        status_after(":set srr?<CR>"),
        format!("  shellredir={redir}")
    );
    // Setting 'shell' later leaves it alone, and `&` restores the startup value (nvim).
    assert_eq!(
        status_after(":set srr=x%sy sh=csh<CR>:set srr?<CR>"),
        "  shellredir=x%sy"
    );
    assert_eq!(
        status_after(":set srr=x%sy sh=csh<CR>:set srr&<CR>:set srr?<CR>"),
        format!("  shellredir={redir}")
    );
}

/// #1815: nvim's E1577 for a `'shellredir'` with a `%` that starts neither `%s` nor `%%`, or two `%s`.
#[test]
fn a_bad_shellredir_is_e1577() {
    for v in [">%d", ">%s%s"] {
        let got = status_after(&format!(":set srr={v}<CR>"));
        assert!(
            got.starts_with("E1577: Invalid format string, only one \"%s\" is allowed"),
            "{v}: {got}"
        );
    }
    assert_eq!(
        status_after(":set srr=>%%<CR>:set srr?<CR>"),
        "  shellredir=>%%"
    );
}

/// #1815: `'shellquote'` and `'shellxquote'` reach the shell on `:r !`, the filters, `:w !` and `:!`
/// (`printf` as `'shell'` prints what it was handed), as in nvim v0.12.6.
#[test]
fn the_quotes_reach_every_shell_out() {
    let q = format!("{PRINTF}:set shq=Q sxq=X<CR>");
    let mut h = Headless::vim("x\n");
    h.keys(&format!("{q}:r !c<CR>"));
    assert_eq!(h.text(), "x\nflag,XQcQX,\n");
    let mut h = Headless::vim("x\n");
    h.keys(&format!("{q}:%!c<CR>"));
    assert_eq!(h.text(), "flag,XQcQX,\n");
    assert_eq!(status_after(&format!("{q}:w !c<CR>")), ":w !c\nflag,XQcQX,");
    assert_eq!(status_after(&format!("{q}:!c<CR>")), ":!c\nflag,XQcQX,");
}

/// #1815: `'shelltemp'` with nvim's `'shellredir'` forms, through the key path: the output comes from the
/// temp file the redirection writes, what stays on the pipe is shown, and a redirection that writes no
/// file is E485 with the lines left alone.
#[test]
fn shelltemp_filters_through_temp_files() {
    let sh = ":set shell=sh shcf=-c stmp<CR>";
    let run = |keys: &str| {
        let mut h = Headless::vim("one\ntwo\n");
        h.keys(&format!("{sh}{keys}"));
        (h.text(), h.status().to_string())
    };
    let (text, _) = run(":set srr=>%s\\ 2>&1<CR>:2!tr a-z A-Z; echo err >&2<CR>");
    assert_eq!(text, "one\nTWO\nerr\n");
    let (text, status) = run(":set srr=><CR>:2!tr a-z A-Z; echo err >&2<CR>");
    assert_eq!(text, "one\nTWO\n");
    assert!(status.starts_with("err"), "{status}");
    let (text, _) = run(":set srr=2>%s<CR>:2r !echo hi; echo err >&2<CR>");
    assert_eq!(text, "one\ntwo\nerr\n");
    let (text, status) = run(":set srr=x%sy<CR>:2!cat<CR>");
    assert_eq!(text, "one\ntwo\n");
    assert!(status.starts_with("E485: Can't read file "), "{status}");
}
