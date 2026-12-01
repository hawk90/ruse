use super::*;
use std::ffi::OsStr;

fn os(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect()
}

fn get<'a>(env: &'a [(OsString, OsString)], key: &str) -> Vec<&'a OsStr> {
    env.iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_os_str())
        .collect()
}

/// The `:terminal` environment exactly as `pty/child_env.rs::child_env` built it before #1934, kept here as
/// the reference the shared builder must reproduce.
fn terminal_before(
    outer: impl IntoIterator<Item = (OsString, OsString)>,
    pid: u32,
) -> Vec<(OsString, OsString)> {
    let set = [
        ("TERM", OsString::from("xterm-256color")),
        ("COLORTERM", OsString::from("truecolor")),
        ("RUSE_PID", OsString::from(pid.to_string())),
    ];
    let mut env: Vec<(OsString, OsString)> = outer
        .into_iter()
        .filter(|(k, _)| {
            k != "RUSE"
                && !["COLUMNS", "LINES", "TERMCAP", "COLORFGBG"]
                    .iter()
                    .any(|d| k == d)
                && !set.iter().any(|(name, _)| k == name)
        })
        .collect();
    env.extend(set.into_iter().map(|(k, v)| (OsString::from(k), v)));
    env
}

const INHERITING: [ChildClass; 4] = [
    ChildClass::Shell,
    ChildClass::Helper,
    ChildClass::Transport,
    ChildClass::Workspace,
];

/// #1804: the outer TERM and COLORTERM are replaced, the outer terminal's size and colors are dropped,
/// the nested marker is the pid in `RUSE_PID`, an inherited `RUSE` (reserved for a server address) is
/// dropped, and everything else, `PATH` and `HOME` included, is kept as it was (#1934's criterion).
#[test]
fn the_terminal_child_gets_the_grids_term_and_keeps_the_rest() {
    let outer = os(&[
        ("TERM", "tmux-256color"),
        ("COLORTERM", "24bit"),
        ("COLUMNS", "80"),
        ("LINES", "24"),
        ("TERMCAP", "x"),
        ("COLORFGBG", "15;0"),
        ("RUSE", "/tmp/outer.sock"),
        ("RUSE_PID", "1"),
        ("PATH", "/bin"),
        ("HOME", "/home/u"),
        ("TERM_PROGRAM", "tmux"),
    ]);
    let env = build(ChildClass::Terminal { pid: 4242 }, outer);
    assert_eq!(get(&env, "TERM"), [OsStr::new("xterm-256color")]);
    assert_eq!(get(&env, "COLORTERM"), [OsStr::new("truecolor")]);
    assert_eq!(get(&env, "RUSE_PID"), [OsStr::new("4242")]);
    assert!(
        get(&env, "RUSE").is_empty(),
        "RUSE is reserved for a server address"
    );
    for gone in ["COLUMNS", "LINES", "TERMCAP", "COLORFGBG"] {
        assert!(get(&env, gone).is_empty(), "{gone} is dropped");
    }
    assert_eq!(get(&env, "PATH"), [OsStr::new("/bin")]);
    assert_eq!(get(&env, "HOME"), [OsStr::new("/home/u")]);
    assert_eq!(get(&env, "TERM_PROGRAM"), [OsStr::new("tmux")]);
}

/// #1934: the `:terminal` environment is entry for entry, in order, what it was before the builder moved,
/// over a constructed environment (duplicates, an empty value) and over the editor's real one.
#[test]
fn the_terminal_class_is_unchanged_from_before_the_shared_builder() {
    let outer = os(&[
        ("A", "1"),
        ("TERM", "xterm-kitty"),
        ("A", "2"),
        ("EMPTY", ""),
        ("COLUMNS", "80"),
        ("RUSE", "x"),
        ("Z", "last"),
    ]);
    assert_eq!(
        build(ChildClass::Terminal { pid: 7 }, outer.clone()),
        terminal_before(outer, 7)
    );
    let real: Vec<_> = std::env::vars_os().collect();
    assert_eq!(
        build(ChildClass::Terminal { pid: 9 }, real.clone()),
        terminal_before(real, 9)
    );
}

/// #1934: every class but `Terminal` gets the editor's environment unchanged, order and duplicates kept.
#[test]
fn the_inheriting_classes_build_the_outer_environment_unchanged() {
    let outer = os(&[
        ("B", "1"),
        ("A", "2"),
        ("B", "3"),
        ("TERM", "tmux"),
        ("RUSE", "s"),
    ]);
    for class in INHERITING {
        assert_eq!(build(class, outer.clone()), outer, "{class:?}");
    }
}

/// #1934: applying an inheriting class records nothing on the `Command`, so the child inherits the
/// editor's environment exactly as the OS holds it. `Terminal` replaces it with the built one.
#[test]
fn apply_leaves_an_inheriting_command_untouched() {
    let outer = os(&[("PATH", "/bin"), ("TERM", "tmux-256color")]);
    for class in INHERITING {
        let mut cmd = Command::new("true");
        apply_from(&mut cmd, class, outer.clone());
        assert_eq!(cmd.get_envs().count(), 0, "{class:?}");
    }
    let mut cmd = Command::new("true");
    apply_from(&mut cmd, ChildClass::Terminal { pid: 1 }, outer);
    let set: Vec<_> = cmd.get_envs().map(|(k, _)| k.to_owned()).collect();
    assert!(set.contains(&OsString::from("TERM")), "{set:?}");
    assert!(set.contains(&OsString::from("PATH")), "{set:?}");
}

/// #1934, one test per inheriting class: a child spawned through [`apply`] prints, byte for byte, the
/// environment a child spawned without it prints, which is what each site's child received before.
#[cfg(unix)]
fn env_printed_by(class: Option<ChildClass>) -> Vec<u8> {
    let mut cmd = Command::new("env");
    if let Some(class) = class {
        apply(&mut cmd, class);
    }
    let out = cmd.output().expect("env runs");
    assert!(out.status.success());
    out.stdout
}

#[cfg(unix)]
#[test]
fn a_shell_child_receives_the_environment_it_did_before() {
    assert_eq!(
        env_printed_by(Some(ChildClass::Shell)),
        env_printed_by(None)
    );
}

#[cfg(unix)]
#[test]
fn a_helper_child_receives_the_environment_it_did_before() {
    assert_eq!(
        env_printed_by(Some(ChildClass::Helper)),
        env_printed_by(None)
    );
}

#[cfg(unix)]
#[test]
fn a_transport_child_receives_the_environment_it_did_before() {
    assert_eq!(
        env_printed_by(Some(ChildClass::Transport)),
        env_printed_by(None)
    );
}

#[cfg(unix)]
#[test]
fn a_workspace_child_receives_the_environment_it_did_before() {
    assert_eq!(
        env_printed_by(Some(ChildClass::Workspace)),
        env_printed_by(None)
    );
}
