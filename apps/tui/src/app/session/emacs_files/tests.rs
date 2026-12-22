//! The Emacs profile's file prompts against Emacs 31.1 (`emacs -Q`), for the paths only a config reaches
//! (`buffer-offer-save`, `confirm-nonexistent-file-or-buffer`) and the session's start options (#2499).
//! Ground truth: `query-replace-map` binds `y` `Y` `SPC` to `act` and `n` `N` `DEL` to `skip` and nothing
//! else; `map-y-or-n-p` asks each buffer in turn and ends with `(message "")`; `save-buffer` of a buffer
//! without a file reads `File to save in: ` (`basic-save-buffer`); `global-auto-revert-mode` is nil
//! (all read from `emacs -Q --batch` and the 31.1 sources, `files.el`, `map-ynp.el`).

use crate::app::write_opts::EmacsFiles;
use crate::headless::{Headless, Profile};
use crate::TestDir;

/// A session with the Emacs variables `set` changed from their defaults, as a config would.
fn with_vars(mut h: Headless, set: impl FnOnce(&mut EmacsFiles)) -> Headless {
    let s = h.session_mut();
    let mut vars = s.ed.files.write.emacs.clone().unwrap_or_default();
    set(&mut vars);
    s.ed.files.write.emacs = Some(vars);
    h
}

/// Type `name` at a file prompt, replacing what it starts with.
fn answer_file(h: &mut Headless, prompt: &str, name: &str) {
    let back = "<BS>".repeat(h.status().chars().count() - prompt.chars().count());
    h.keys(&format!("{back}{name}<CR>"));
}

/// `global-auto-revert-mode` is off in `emacs -Q`: the Emacs profile starts with `'autoread'` off, the Vim
/// profile with nvim's on.
#[test]
fn the_emacs_profile_starts_without_autoread() {
    assert!(!Headless::emacs("a\n").session().ui_opts.buffers.autoread);
    assert!(Headless::vim("a\n").session().ui_opts.buffers.autoread);
}

/// `save-some-buffers` over a buffer without a file, then one with (its `.txt` name gives it Text mode, so
/// `mode-require-final-newline` ends it with a newline): `y` on the first reads `File to save
/// in: `, writes it (the other buffer keeps the focus) and asks about the next; the end clears the echo
/// area.
#[test]
fn save_some_buffers_saves_a_buffer_without_a_file_then_asks_the_next() {
    let dir = TestDir::new("emacs-save-as");
    let f = dir.file("f.txt", "one\n");
    let out = dir.path("notes.txt");
    let mut h = with_vars(Headless::emacs(""), |v| {
        v.buffer_offer_save = "always".into()
    });
    h.keys("n<C-x><C-f>");
    answer_file(&mut h, "Find file: ", &f.display().to_string());
    h.keys("x<C-x>s");
    assert!(h.status().starts_with("Save buffer "), "{}", h.status());
    h.keys("y");
    assert_eq!(h.status(), "File to save in: ");
    h.keys(&format!("{}<CR>", out.display()));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "n\n");
    assert_eq!(h.text(), "xone\n", "the focus stays on f.txt");
    assert!(h.status().starts_with("Save file "), "{}", h.status());
    h.keys("y");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "xone\n");
    assert_eq!(h.status(), "");
}

/// One buffer without a file: saved as a new name, then the echo area is cleared as after any
/// `map-y-or-n-p`; `C-x C-c` (PRED `t`, `buffer-offer-save` `t`) then exits.
#[test]
fn save_as_of_the_only_buffer_ends_the_question() {
    let dir = TestDir::new("emacs-save-as-one");
    let out = dir.path("only.txt");
    let mut h = with_vars(Headless::emacs(""), |v| v.buffer_offer_save = "t".into());
    h.keys("n<C-x><C-c>");
    assert!(h.status().starts_with("Save buffer "), "{}", h.status());
    h.keys(&format!("y{}<CR>", out.display()));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "n\n");
    assert!(h.quit(), "{}", h.status());
    let mut h = with_vars(Headless::emacs(""), |v| {
        v.buffer_offer_save = "always".into()
    });
    let out = dir.path("again.txt");
    h.keys(&format!("n<C-x>s y{}<CR>", out.display()).replace("s y", "sy"));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "n\n");
    assert_eq!(h.status(), "");
    assert!(!h.quit());
}

/// `y-or-n-p` (`File x exists; overwrite?`): `Y` and `SPC` answer yes, `N` and `DEL` no, as
/// `query-replace-map` binds them; `C-y`, `M-y` and another key ask again.
#[test]
fn y_or_n_p_takes_the_query_replace_map_keys() {
    let dir = TestDir::new("emacs-y-or-n");
    let f = dir.file("f.txt", "one\n");
    let old = dir.file("old.txt", "old\n");
    let mut h = Headless::visiting(Profile::Emacs, &f);
    let ask = |h: &mut Headless| {
        h.keys("<C-x><C-w>");
        answer_file(h, "Write file: ", &old.display().to_string());
        assert_eq!(h.status(), "File old.txt exists; overwrite? (y or n) ");
    };
    for no in ["N", "<BS>"] {
        ask(&mut h);
        h.keys(no);
        assert_eq!(h.status(), "", "{no}");
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "old\n", "{no}");
    }
    for other in ["<C-y>", "<M-y>", "<C-n>", "z"] {
        ask(&mut h);
        h.keys(other);
        assert_eq!(
            h.status(),
            "Please answer y or n.  File old.txt exists; overwrite? (y or n) ",
            "{other}"
        );
        h.keys("n");
    }
    for (yes, text) in [("Y", "aone\n"), ("<Space>", "abone\n")] {
        h.keys(&yes.replace("Y", "a").replace("<Space>", "b"));
        ask(&mut h);
        h.keys(yes);
        assert_eq!(std::fs::read_to_string(&old).unwrap(), text, "{yes}");
    }
}

/// A file prompt and `yes-or-no-p` take printing keys as text; a `C-` or `M-` key is a command (`C-e`
/// `end-of-line`, `M-b` `backward-word`), never text. Backspace deletes the last character.
#[test]
fn minibuffer_text_takes_no_control_or_meta_keys() {
    let mut h = Headless::emacs("a\n");
    h.keys("<C-x><C-f>");
    let start = h.status().to_string();
    h.keys("q<C-e><M-b><C-a>");
    assert_eq!(h.status(), format!("{start}q"));
    h.keys("r<BS>");
    assert_eq!(h.status(), format!("{start}q"));
    h.keys("<C-g>");
    let dir = TestDir::new("emacs-yes-or-no");
    let f = dir.file("f.txt", "one\n");
    let mut h = Headless::visiting(Profile::Emacs, &f);
    h.keys("x<M-x>revert-buffer<CR>");
    h.keys("y<C-e>ex<BS>s<M-s><CR>");
    assert_eq!(h.text(), "one\n", "`yes` reverted: {}", h.status());
}

/// `confirm-nonexistent-file-or-buffer` `t`: a new file's name needs a second `RET` (`[Confirm]`), an edit
/// in between asks again; an existing file or a wildcard with matches visits at once.
#[test]
fn find_file_confirms_a_new_name() {
    let dir = TestDir::new("emacs-confirm");
    let f = dir.file("f.txt", "one\n");
    let new = dir.path("new.txt");
    let mut h = with_vars(Headless::emacs("a\n"), |v| {
        v.confirm_nonexistent_file_or_buffer = "t".into()
    });
    h.keys("<C-x><C-f>");
    answer_file(&mut h, "Find file: ", &new.display().to_string());
    assert_eq!(
        h.status(),
        format!("Find file: {} [Confirm]", new.display())
    );
    h.keys("x<BS><CR>");
    assert_eq!(
        h.status(),
        format!("Find file: {} [Confirm]", new.display())
    );
    h.keys("<CR>");
    assert_eq!(h.status(), "(New file)");
    h.keys("<C-x><C-f>");
    answer_file(&mut h, "Find file: ", &f.display().to_string());
    assert_eq!(h.text(), "one\n");
    h.keys("<C-x><C-f>");
    answer_file(&mut h, "Find file: ", &format!("{}/f*.txt", dir.display()));
    assert!(!h.status().ends_with("[Confirm]"), "{}", h.status());
    // The default (`after-completion`) visits a new name at once.
    let mut h = Headless::emacs("a\n");
    h.keys("<C-x><C-f>");
    answer_file(
        &mut h,
        "Find file: ",
        &dir.path("other.txt").display().to_string(),
    );
    assert_eq!(h.status(), "(New file)");
}

/// The file prompts start from the working directory, `~`-abbreviated by `abbreviate-file-name`'s rule
/// (Emacs 31.1: `(abbreviate-file-name "~/sub/")` is `~/sub/`; a name outside home keeps its root).
#[test]
fn file_prompts_start_from_the_abbreviated_directory() {
    use super::dir_shown;
    assert_eq!(dir_shown("/home/u/src", "/home/u"), "~/src/");
    assert_eq!(dir_shown("/home/u", "/home/u/"), "~/");
    assert_eq!(dir_shown("/home/uv/src", "/home/u"), "/home/uv/src/");
    assert_eq!(dir_shown("/srv/x", "/home/u"), "/srv/x/");
    assert_eq!(dir_shown("/srv/x", ""), "/srv/x/");
    assert_eq!(dir_shown("/", "/home/u"), "/");
    // Emacs 31.1 under `HOME=/`: `(abbreviate-file-name "/")` keeps `/` (Vim's `:~` gives `~`).
    assert_eq!(dir_shown("/", "/"), "/");
    assert_eq!(dir_shown("/srv", "/"), "/srv/");
    assert_eq!(dir_shown("", "/home/u"), "");
    // The prompt shows it for the session's own directory.
    let cwd = std::env::current_dir().unwrap().display().to_string();
    let shown = dir_shown(&cwd, &std::env::var("HOME").unwrap_or_default());
    let mut h = Headless::emacs("a\n");
    h.keys("<C-x><C-f>");
    assert_eq!(h.status(), format!("Find file: {shown}"));
    h.keys("<C-g><C-x><C-w>");
    assert_eq!(h.status(), format!("Write file: {shown}"));
}

/// `write-file` picks the major mode from the new name (`change-major-mode-with-file-name` t): a Rust buffer
/// written as `.txt` loses its Rust highlighting; with the variable nil it keeps it.
#[test]
fn write_file_follows_the_new_name_unless_told_not_to() {
    let dir = TestDir::new("emacs-major-mode");
    let f = dir.file("f.rs", "fn main() {}\n");
    for (follow, kept) in [(true, false), (false, true)] {
        let mut h = with_vars(Headless::visiting(Profile::Emacs, &f), |v| {
            v.change_major_mode_with_file_name = follow
        });
        let id = h.workspace().focused_buffer();
        assert!(
            h.session().highlighters.contains_key(&id),
            "f.rs is highlighted"
        );
        h.keys("<C-x><C-w>");
        let name = dir.path(&format!("g{follow}.txt"));
        answer_file(&mut h, "Write file: ", &name.display().to_string());
        assert_eq!(h.session().highlighters.contains_key(&id), kept, "{follow}");
    }
}

/// A directory path no write can reach on any platform, as any user: its parent `blocker` is a regular
/// file, so creating, renaming or opening anything under it fails with `ENOTDIR`. (A read-only directory
/// is no such premise: an existing file in it is overwritten in place, `'backupcopy'` `auto`, and root
/// ignores its mode.)
fn unreachable_dir(dir: &TestDir) -> std::path::PathBuf {
    dir.file("blocker", "a file, not a directory\n").join("sub")
}

/// A save-as to a name no write can reach ends `save-some-buffers` with the error kept, and the `C-x C-c`
/// that asked does not exit: Emacs signals the error out of `save-some-buffers`, so nothing after it runs,
/// and the buffer is not lost.
#[test]
fn a_failed_save_as_ends_the_queue_with_its_error() {
    let dir = TestDir::new("emacs-save-fail");
    let target = unreachable_dir(&dir).join("out.txt");
    for exit in [true, false] {
        let mut h = with_vars(Headless::emacs(""), |v| {
            v.buffer_offer_save = "always".into()
        });
        h.keys(if exit { "n<C-x><C-c>" } else { "n<C-x>s" });
        assert!(h.status().starts_with("Save buffer "), "{}", h.status());
        h.keys(&format!("y{}<CR>", target.display()));
        assert!(!target.exists());
        assert!(h.status_is_error(), "{exit}: {:?}", h.status());
        assert!(!h.quit(), "{exit}: the buffer would be lost");
        assert_eq!(h.text(), "n", "{exit}");
    }
}

/// The same for a buffer with a file whose directory has become a regular file since it was visited
/// (`y`, `.` and `!`): the write fails on every platform, the error stays and `C-x C-c` does not exit.
#[test]
fn a_failed_save_of_a_file_buffer_ends_the_queue_with_its_error() {
    for answer in ["y", ".", "!"] {
        let dir = TestDir::new("emacs-save-fail-file");
        std::fs::create_dir_all(dir.path("sub")).unwrap();
        let f = dir.file("sub/f.txt", "one\n");
        let mut h = Headless::visiting(Profile::Emacs, &f);
        std::fs::remove_dir_all(dir.path("sub")).unwrap();
        dir.file("sub", "a file, not a directory\n");
        h.keys(&format!("x<C-x><C-c>{answer}"));
        assert!(!f.exists(), "{answer}");
        assert!(h.status_is_error(), "{answer}: {:?}", h.status());
        assert!(!h.quit(), "{answer}: the buffer would be lost");
        assert_eq!(h.text(), "xone\n", "{answer}");
    }
}

/// #2406: `'autoread'` and `revert-buffer` share one re-read: the buffer takes the file's new text in the
/// format it is read with (CRLF here), as one undoable change, and its file counts one more reload with a
/// later load stamp.
#[test]
fn autoread_and_revert_reread_alike() {
    type Path = fn(&mut crate::app::session::Session, ruse_core::DocumentId);
    let paths: [(&str, Path); 2] = [
        ("autoread", |s, id| {
            assert!(s.autoread(id));
        }),
        ("revert", |s, id| s.revert_now(id)),
    ];
    for (name, reread) in paths {
        let dir = TestDir::new("emacs-reread");
        let f = dir.file("f.txt", "one\n");
        let mut h = Headless::visiting(Profile::Emacs, &f);
        std::fs::write(&f, "two\r\nlines\r\n").unwrap();
        let s = h.session_mut();
        let id = s.ed.ws.focused_buffer();
        let (reloads, load) = s.ed.files.get(&id).map(|bf| (bf.reloads, bf.load)).unwrap();
        reread(s, id);
        let bf = s.ed.files.get(&id).unwrap();
        assert_eq!(bf.fmt.eol, crate::persist::encoding::Eol::Crlf, "{name}");
        assert_eq!(bf.reloads, reloads + 1, "{name}");
        assert!(bf.load > load, "{name}");
        assert_eq!(s.ed.ws.focused().doc.bytes(), b"two\nlines\n", "{name}");
        assert!(!s.ed.ws.focused().doc.is_modified(), "{name}");
        assert!(
            s.ed.ws.focused().doc.can_undo(),
            "{name}: one undoable change"
        );
    }
}
