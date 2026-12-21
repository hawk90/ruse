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

const INHERITING: [ChildClass; 3] = [ChildClass::Shell, ChildClass::Helper, ChildClass::Transport];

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
    env_printed_after(|cmd| {
        if let Some(class) = class {
            apply(cmd, class);
        }
    })
}

#[cfg(unix)]
fn env_printed_after(set_up: impl FnOnce(&mut Command)) -> Vec<u8> {
    let mut cmd = Command::new("env");
    set_up(&mut cmd);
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
fn a_workspace_child_under_the_default_policy_receives_the_environment_it_did_before() {
    assert_eq!(
        env_printed_after(|cmd| {
            apply_workspace(cmd, &EnvPolicy::default(), std::env::vars_os());
        }),
        env_printed_by(None)
    );
}

fn policy(drop: &[&str], pass: &[&str]) -> EnvPolicy {
    EnvPolicy {
        drop: drop.iter().map(|s| (*s).to_string()).collect(),
        pass: pass.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn names(env: &[(OsString, OsString)]) -> Vec<String> {
    env.iter()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn star_matches_any_run_and_the_rest_ignores_ascii_case() {
    let m = |p: &str, n: &str| matches(p, OsStr::new(n));
    assert!(m("*TOKEN", "GITHUB_TOKEN"));
    assert!(m("*_token", "github_TOKEN"));
    assert!(m("*TOKEN", "TOKEN"));
    assert!(m("*SECRET*", "AWS_SECRET_ACCESS_KEY"));
    assert!(m("TF_TOKEN_*", "TF_TOKEN_app_terraform_io"));
    assert!(m("*", ""));
    assert!(m("LC_*", "LC_ALL"));
    assert!(m("A*B*C", "AxxBxxBxxC"));
    assert!(!m("*TOKEN", "TOKENIZERS_PARALLELISM"));
    assert!(!m("*PASSWORD", "PASSWORD_STORE_DIR"));
    assert!(!m("LC_*", "LANG"));
    assert!(!m("PATH", "PATHEXT"));
    assert!(!m("A*B*C", "AxxBxxC_"));
}

#[cfg(unix)]
#[test]
fn a_name_that_is_not_unicode_matches_only_a_bare_star() {
    use std::os::unix::ffi::OsStrExt;
    let name = OsStr::from_bytes(b"X\xffTOKEN");
    assert!(matches("*", name));
    assert!(matches("**", name));
    assert!(!matches("*TOKEN", name));
}

/// RFC-0035 §4: the report set matches every conventional secret-valued name, and not the named
/// non-secrets the suffix narrowing was for.
#[test]
fn the_report_set_matches_credentials_and_not_their_lookalikes() {
    let reported = |n: &str| REPORT_SET.iter().any(|p| matches(p, OsStr::new(n)));
    for n in [
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "GITLAB_TOKEN",
        "NPM_TOKEN",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "STRIPE_SECRET_KEY",
        "SLACK_BOT_TOKEN",
        "DOCKER_PASSWORD",
        "PGPASSWORD",
        "SMTP_PASSWD",
        "GPG_PASSPHRASE",
        "AZURE_CLIENT_SECRET",
        "GOOGLE_API_KEY",
        "HF_TOKEN",
        "CARGO_REGISTRY_TOKEN",
        "NPM_CONFIG__AUTH",
        "GITHUB_PAT",
    ] {
        assert!(reported(n), "{n}");
    }
    for n in [
        "TOKENIZERS_PARALLELISM",
        "PASSWORD_STORE_DIR",
        "SSH_AUTH_SOCK",
        "PATH",
        "HOME",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "SystemRoot",
    ] {
        assert!(!reported(n), "{n}");
    }
}

#[test]
fn the_default_policy_keeps_everything_and_reports_credential_names() {
    let outer = os(&[
        ("PATH", "/bin"),
        ("GITHUB_TOKEN", "x"),
        ("HOME", "/h"),
        ("AWS_SECRET_ACCESS_KEY", "y"),
    ]);
    let (env, report) = build_workspace(outer.clone(), &EnvPolicy::default());
    assert_eq!(env, outer);
    assert_eq!(report.received, ["GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY"]);
    assert!(report.held_back.is_empty());
}

#[test]
fn drop_holds_names_back_and_pass_wins_over_it() {
    let outer = os(&[
        ("PATH", "/bin"),
        ("RUSE_TEST_TOKEN", "a"),
        ("CARGO_REGISTRIES_X_TOKEN", "b"),
        ("SSH_AUTH_SOCK", "/s"),
        ("RUSTUP_HOME", "/r"),
    ]);
    let (env, report) = build_workspace(outer.clone(), &policy(&["*TOKEN"], &[]));
    assert_eq!(names(&env), ["PATH", "SSH_AUTH_SOCK", "RUSTUP_HOME"]);
    assert_eq!(
        report.held_back,
        ["RUSE_TEST_TOKEN", "CARGO_REGISTRIES_X_TOKEN"]
    );
    // A held-back name is not also reported as received.
    assert!(report.received.is_empty());
    let (env, report) = build_workspace(outer, &policy(&["*TOKEN"], &["cargo_registries_*_token"]));
    assert_eq!(
        names(&env),
        [
            "PATH",
            "CARGO_REGISTRIES_X_TOKEN",
            "SSH_AUTH_SOCK",
            "RUSTUP_HOME"
        ]
    );
    assert_eq!(report.received, ["CARGO_REGISTRIES_X_TOKEN"]);
    assert_eq!(report.held_back, ["RUSE_TEST_TOKEN"]);
}

#[test]
fn path_survives_dropping_everything_in_any_case() {
    let outer = os(&[("Path", "C:\\w"), ("HOME", "/h"), ("PATH", "/bin")]);
    let (env, report) = build_workspace(outer, &policy(&["*"], &["HOME"]));
    assert_eq!(names(&env), ["Path", "HOME", "PATH"]);
    assert!(report.held_back.is_empty());
}

#[test]
fn apply_workspace_touches_the_command_only_when_something_is_held_back() {
    let outer = os(&[("PATH", "/bin"), ("GH_TOKEN", "x")]);
    let mut cmd = Command::new("true");
    let report = apply_workspace(&mut cmd, &EnvPolicy::default(), outer.clone());
    assert_eq!(cmd.get_envs().count(), 0);
    assert_eq!(report.received, ["GH_TOKEN"]);
    let mut cmd = Command::new("true");
    apply_workspace(&mut cmd, &policy(&["GH_*"], &[]), outer);
    let set: Vec<_> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_owned(), v.is_some()))
        .collect();
    assert_eq!(set, [(OsString::from("PATH"), true)]);
}

#[test]
fn a_pattern_is_non_empty_without_equals_or_nul() {
    assert!(pattern_rule("*TOKEN").is_ok());
    assert!(pattern_rule("*").is_ok());
    assert!(pattern_rule("").is_err());
    assert!(pattern_rule("A=B").is_err());
    assert!(pattern_rule("A\0").is_err());
}
