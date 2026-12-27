//! End-to-end checks of the LSP completion pum against a scripted language server
//! (`tests/fixtures/lsp/scripted_server.py`, installed as `rust-analyzer` on the child's `PATH`). The server
//! answers completion requests at points the test controls (on a later hover request), so a reply that
//! arrives late is reproduced without timing. Each case types keys into the real binary on a PTY, writes
//! the buffer, and checks the file.
//!
//! These tests write with [`Editor::send`] and synchronize on screen text, not on quiet output: under the
//! `RUSE_SCHED=tick` kill-switch the editor redraws on every 100 ms tick while a language server is live,
//! so the output never goes quiet (on Unix the server's reader wakes the loop instead, RFC-0038 slice 2).

#![cfg(unix)]

use crate::support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use support::{Editor, Scratch};

const ESC: &str = "\u{1b}";
const CTRL_X: &str = "\u{18}";
const CTRL_O: &str = "\u{f}";

/// Start ruse on `a.rs` (holding `text`) in a trusted scratch workspace whose `rust-analyzer` is the
/// scripted server, run with `server_args`.
fn start(text: &str, server_args: &str) -> (Scratch, Editor) {
    let dir = Scratch::new();
    dir.file("a.rs", text.as_bytes());
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    let bin = dir.path("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let shim = bin.join("rust-analyzer");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nexec python3 '{}' {server_args}\n",
            server.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = std::fs::canonicalize(dir.path("")).unwrap();
    let path_env = format!("PATH={}:/usr/bin:/bin", bin.display());
    let trust_env = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let ed = Editor::start_env(&dir, &[Path::new("a.rs")], &[&path_env, &trust_env]);
    (dir, ed)
}

/// Type `keys`, then wait until the output written after them shows `text`.
fn type_until(ed: &mut Editor, keys: &str, text: &str) {
    let mark = ed.mark();
    ed.send(keys.as_bytes());
    ed.wait_for_after(mark, text);
}

/// Leave Insert mode (a lone ESC, confirmed by the mode indicator), write the buffer, quit, and return
/// the file.
fn finish(dir: &Scratch, mut ed: Editor) -> String {
    type_until(&mut ed, ESC, "NORMAL");
    ed.send(b":w\r:qa!\r");
    assert_eq!(ed.exit_status(), 0, "ruse kept running");
    String::from_utf8(std::fs::read(dir.path("a.rs")).unwrap()).unwrap()
}

/// #1921: a completion reply that arrives after Esc opens no pum, so the following Normal-mode Enter is a
/// plain cursor move rather than an accept. The server holds the reply until `K` asks for a hover; once
/// the hover text is drawn, the completion reply has been read too. Neovim 0.12.6's LSP completion drops a
/// reply that arrives outside Insert mode (`vim/lsp/completion.lua`, `trigger`).
#[test]
fn completion_reply_after_esc_opens_no_menu() {
    let (dir, mut ed) = start("\n\n", "--defer-first");
    type_until(&mut ed, &format!("iwi{CTRL_X}{CTRL_O}"), "completing");
    type_until(&mut ed, ESC, "NORMAL");
    type_until(&mut ed, "K", "HOVERMARK");
    type_until(&mut ed, "\rix", "INSERT");
    assert_eq!(finish(&dir, ed), "wi\nx\n");
}

/// #1932: a key typed while the pum is open extends the identifier before the refilter reply arrives (the
/// server never answers the refilter request here); accepting then replaces the whole typed identifier.
/// Neovim 0.12.6 with `completeopt=menuone,noinsert`: `wi<C-x><C-o>d<CR>` gives `width`.
#[test]
fn accept_before_the_refilter_reply_replaces_the_typed_identifier() {
    let (dir, mut ed) = start("\n", "");
    type_until(&mut ed, &format!("iwi{CTRL_X}{CTRL_O}"), "window");
    type_until(&mut ed, "d\r", "completed: width");
    assert_eq!(finish(&dir, ed), "width\n");
}

/// #1017: accepting a snippet item selects its first placeholder in Select mode, typing replaces it,
/// `<Tab>` selects the next, and the last `<Tab>` lands after the snippet (`$0`) in Insert. Neovim 0.13.0's
/// `vim.snippet` gives the same text for `zz<Tab>yy<Tab>!` over `wrap(${1:alpha}, ${2:beta})$0`.
#[test]
fn a_snippet_item_tabs_through_its_placeholders() {
    let (dir, mut ed) = start("\n", "--snippet");
    type_until(&mut ed, &format!("iwr{CTRL_X}{CTRL_O}"), "wrap");
    type_until(&mut ed, "\r", "SELECT");
    type_until(&mut ed, "zz", "INSERT");
    type_until(&mut ed, "\t", "SELECT");
    type_until(&mut ed, "yy", "INSERT");
    type_until(&mut ed, "\t!", "!");
    assert_eq!(finish(&dir, ed), "wrap(zz, yy)!\n");
}

/// [`start`] with the scripted server's `--auto` items (#1018), `lsp.completion.autotrigger` set to
/// `autotrigger` in the user config, and the accept's wait for a resolve raised past
/// [`support::HANG_GUARD`], so a loaded machine cannot run it out and its timer cannot paint the accept.
/// The idle disk check is moved past the guard too (#2289), so nothing but the reply's wake can paint it.
fn start_auto(text: &str, autotrigger: bool, server_args: &str) -> (Scratch, Editor) {
    let dir = Scratch::new();
    std::fs::create_dir_all(dir.path("home/ruse")).unwrap();
    let config = format!("lsp.completion.autotrigger = {autotrigger}\n");
    std::fs::write(dir.path("home/ruse/config.toml"), config).unwrap();
    dir.file("a.rs", text.as_bytes());
    let server =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lsp/scripted_server.py");
    let bin = dir.path("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let shim = bin.join("rust-analyzer");
    let script = format!(
        "#!/bin/sh\nexec python3 '{}' --auto {server_args}\n",
        server.display()
    );
    std::fs::write(&shim, script).unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = std::fs::canonicalize(dir.path("")).unwrap();
    let path_env = format!("PATH={}:/usr/bin:/bin", bin.display());
    let trust_env = format!("RUSE_TRUSTED_WORKSPACES={}", root.display());
    let wait_env = "RUSE_DEBUG_RESOLVE_WAIT_MS=600000";
    let no_idle_check = "RUSE_DEBUG_DISK_IDLE_MS=600000";
    let env = [
        path_env.as_str(),
        trust_env.as_str(),
        wait_env,
        no_idle_check,
    ];
    let ed = Editor::start_env(&dir, &[Path::new("a.rs")], &env);
    (dir, ed)
}

/// #1018: with `lsp.completion.autotrigger`, typing the server's trigger character `.` opens the menu
/// with an empty prefix, listing every item (nvim 0.13's `vim.lsp.completion` with `autotrigger`), the
/// request saying `triggerKind` 2 with the character; the selected item's documentation shows beside it.
/// Accepting `width` waits for its resolve, whose auto-import lands with the word, and is painted as
/// soon as the reply is in: the server answers the resolve 1 s after it is sent, and the screen shows the
/// accept after a lone `<CR>` with no other key or timer to wake the loop ([`start_auto`] moves both
/// timers past the guard), so a hang guard is the bound, not a wall-clock 2.5 s (#2297).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the accept's raised resolve wait (RUSE_DEBUG_RESOLVE_WAIT_MS) exists only in debug builds"
)]
fn a_trigger_character_opens_the_menu_with_the_items_documentation() {
    let (dir, mut ed) = start_auto("\n", true, "--resolve-delay=1.0");
    // The trigger characters are known once the server answered `initialize`: a hover reply says so.
    type_until(&mut ed, "K", "contexts: []");
    type_until(&mut ed, "ifoo.", "DOCMARK: the width in cells");
    let mark = ed.mark();
    ed.send(b"\r");
    ed.wait_for_after_within(mark, "completed: width", support::HANG_GUARD);
    type_until(&mut ed, ESC, "NORMAL");
    type_until(&mut ed, "K", r#""triggerCharacter": ".""#);
    assert_eq!(finish(&dir, ed), "use crate::width;\nfoo.width\n");
}

/// #1018: the keys typed while an accept waits for its item's resolve go in after it, in order, and the
/// resolve's `additionalTextEdits` apply with the word. Without autotrigger a typed `.` sends nothing:
/// the server saw one request, invoked (`triggerKind` 1).
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "the accept's raised resolve wait (RUSE_DEBUG_RESOLVE_WAIT_MS) exists only in debug builds"
)]
fn keys_typed_while_an_accept_waits_for_its_resolve_follow_it() {
    let (dir, mut ed) = start_auto("\n", false, "");
    type_until(&mut ed, &format!("ix.wi{CTRL_X}{CTRL_O}"), "window");
    type_until(&mut ed, "\rX", "completed: width");
    type_until(&mut ed, ESC, "NORMAL");
    type_until(&mut ed, "K", r#"contexts: [{"triggerKind": 1}]"#);
    assert_eq!(finish(&dir, ed), "use crate::width;\nx.widthX\n");
}
