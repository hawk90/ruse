//! The Emacs profile's questions about files and buffers (#619), against Emacs 31.1 (`emacs -Q`, the
//! prompts read from `files.el` / `map-ynp.el` and confirmed in `--batch`): `C-x C-c` with
//! `save-some-buffers` and `Modified buffers exist; exit anyway?`, `C-x s`, `revert-buffer` and
//! `C-x x g`, `C-x C-q`, and `C-x C-f` of a file changed on disk.

#[allow(
    dead_code,
    reason = "the shared test hygiene module: this file uses only its TestDir"
)]
#[path = "support/hygiene.rs"]
mod hygiene;
use hygiene::TestDir;
use std::path::{Path, PathBuf};

use ruse_tui::headless::{Headless, Profile};

const SAVE_KEYS: &str = "(y, n, !, ., q, M-~, C-r, C-f, d or C-h) ";

/// A fresh scratch directory with `f.txt` holding `text` (#2199: never one an earlier run left), and the
/// file. The directory goes when the returned [`TestDir`] drops.
fn file(text: &str) -> (TestDir, PathBuf) {
    let d = TestDir::new("emacs-files");
    let f = d.file("f.txt", text);
    (d, f)
}

fn emacs(f: &Path) -> Headless {
    Headless::visiting(Profile::Emacs, f)
}

fn read(f: &Path) -> String {
    std::fs::read_to_string(f).unwrap()
}

#[test]
fn kill_terminal_offers_to_save_then_exits() {
    let (_dir, f) = file("one\n");
    let mut h = emacs(&f);
    h.keys("x<C-x><C-c>");
    assert_eq!(
        h.status(),
        format!("Save file {}? {SAVE_KEYS}", f.display())
    );
    assert!(!h.quit());
    h.keys("y");
    assert!(h.quit());
    assert_eq!(read(&f), "xone\n");
}

#[test]
fn kill_terminal_asks_about_unsaved_buffers_in_full_words() {
    let (_dir, f) = file("one\n");
    let mut h = emacs(&f);
    h.keys("x<C-x><C-c>n");
    assert_eq!(
        h.status(),
        "Modified buffers exist; exit anyway? (yes or no) "
    );
    h.keys("ma<CR>");
    assert_eq!(h.status(), "Please answer yes or no.");
    assert!(!h.quit());
    h.keys("no<CR>");
    assert!(!h.quit(), "no keeps the session");
    h.keys("<C-x><C-c>n");
    h.keys("yes<CR>");
    assert!(h.quit());
    assert_eq!(read(&f), "one\n", "nothing was saved");
    // `C-g` quits the question.
    let mut h = emacs(&f);
    h.keys("x<C-x><C-c><C-g>");
    assert_eq!(h.status(), "Quit");
    assert!(!h.quit());
    // A clean session exits at once.
    let mut h = emacs(&f);
    h.keys("<C-x><C-c>");
    assert!(h.quit());
}

#[test]
fn save_some_buffers_answers() {
    let (_dir, f) = file("one\n");
    let mut h = emacs(&f);
    h.keys("<C-x>s");
    assert_eq!(h.status(), "(No files need saving)");
    h.keys("x<C-x>s");
    assert_eq!(
        h.status(),
        format!("Save file {}? {SAVE_KEYS}", f.display())
    );
    // A key that is no answer keeps the question.
    h.keys("z");
    assert!(h.status().starts_with("Save file "), "{}", h.status());
    h.keys("n");
    assert_eq!(read(&f), "one\n");
    // `M-~` skips and marks the buffer unmodified, so C-x C-c then exits without asking.
    h.keys("<C-x>s<M-~><C-x><C-c>");
    assert!(h.quit());
    let mut h = emacs(&f);
    h.keys("x<C-x>s!");
    assert_eq!(read(&f), "xone\n");
}

#[test]
fn revert_buffer_and_revert_buffer_quick() {
    let (_dir, f) = file("one\n");
    let shown = f.display().to_string();
    let mut h = emacs(&f);
    h.keys("x<M-x>revert-buffer<CR>");
    assert_eq!(
        h.status(),
        format!("Discard edits and reread from {shown}? (yes or no) ")
    );
    h.keys("yes<CR>");
    assert_eq!(h.text(), "one\n");
    h.keys("<M-x>revert-buffer<CR>");
    assert_eq!(
        h.status(),
        format!("Revert buffer from file {shown}? (yes or no) ")
    );
    h.keys("<C-g>");
    // `C-x x g` reverts an unmodified buffer without asking; the revert is undoable.
    std::fs::write(&f, "two\n").unwrap();
    h.keys("<C-x>xg");
    assert_eq!(h.status(), "Reverted buffer");
    assert_eq!(h.text(), "two\n");
    h.keys("x<C-x>xg");
    assert_eq!(
        h.status(),
        format!("Discard edits and reread from {shown}? (yes or no) ")
    );
    // Without a file there is nothing to revert.
    let mut h = Headless::emacs("a\n");
    h.keys("<M-x>revert-buffer<CR>");
    assert_eq!(
        h.status(),
        "Buffer does not seem to be associated with any file"
    );
}

#[test]
fn read_only_mode_refuses_changes() {
    let (_dir, f) = file("one\n");
    let mut h = emacs(&f);
    h.keys("<C-x><C-q>");
    assert_eq!(h.status(), "Read-Only mode enabled in current buffer");
    h.keys("a");
    assert_eq!(h.status(), "Buffer is read-only: #<buffer f.txt>");
    assert_eq!(h.text(), "one\n");
    h.keys("<C-x><C-q>");
    assert_eq!(h.status(), "Read-Only mode disabled in current buffer");
    h.keys("a");
    assert_eq!(h.text(), "aone\n");
}

/// A paste is refused in Emacs's words too: it is finished as a key is (INV-KEY-ROUTE, #2480).
#[test]
fn read_only_mode_refuses_a_paste() {
    let (_dir, f) = file("one\n");
    let mut h = emacs(&f);
    h.keys("<C-x><C-q>");
    assert!(h.paste("xy"));
    assert_eq!(h.status(), "Buffer is read-only: #<buffer f.txt>");
    assert_eq!(h.text(), "one\n");
}

#[test]
fn find_file_of_a_changed_file_asks_to_reread() {
    let (_dir, f) = file("one\n");
    let mut h = emacs(&f);
    std::fs::write(&f, "outside\n").unwrap();
    h.keys("<C-x><C-f>");
    assert!(h.status().starts_with("Find file: "), "{}", h.status());
    // Clear the default directory and type the absolute name.
    let back = "<BS>".repeat(h.status().len() - "Find file: ".len());
    h.keys(&format!("{back}{}<CR>", f.display()));
    assert_eq!(
        h.status(),
        "File f.txt changed on disk.  Reread from disk? (yes or no) "
    );
    h.keys("yes<CR>");
    assert_eq!(h.text(), "outside\n");
}

/// Type `name` at the `C-x C-f` / `C-x C-w` prompt, replacing its default directory.
fn answer_file(h: &mut Headless, prompt: &str, name: &str) {
    let back = "<BS>".repeat(h.status().len() - prompt.len());
    h.keys(&format!("{back}{name}<CR>"));
}

/// Emacs 31.1 `find-file-wildcards` t: `[ab].txt` visits every match and shows the first; a name that does
/// not exist says `(New file)`; another name of a visited file says they are the same file.
#[test]
fn find_file_wildcards_new_files_and_same_file() {
    let (_dir, f) = file("one\n");
    let dir = f.parent().unwrap().to_path_buf();
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    std::fs::write(dir.join("b.txt"), "b\n").unwrap();
    let mut h = emacs(&f);
    h.keys("<C-x><C-f>");
    answer_file(
        &mut h,
        "Find file: ",
        &format!("{}/[ab].txt", dir.display()),
    );
    assert_eq!(h.text(), "a\n", "the first match is shown");
    h.keys("<C-x><C-f>");
    answer_file(&mut h, "Find file: ", &format!("{}/b.txt", dir.display()));
    assert_eq!(h.text(), "b\n", "b.txt was visited too");
    h.keys("<C-x><C-f>");
    answer_file(&mut h, "Find file: ", &format!("{}/new.txt", dir.display()));
    assert_eq!(h.status(), "(New file)");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&f, dir.join("link.txt")).unwrap();
        h.keys("<C-x><C-f>");
        let link = dir.join("link.txt");
        answer_file(&mut h, "Find file: ", &link.display().to_string());
        assert_eq!(
            h.status(),
            format!("{} and {} are the same file", link.display(), f.display())
        );
        assert_eq!(h.text(), "one\n");
    }
}

/// `C-x C-w` (`write-file`) writes the buffer to a new name, which it then visits; an existing name asks
/// `File x exists; overwrite? (y or n)`.
#[test]
fn write_file_asks_before_overwriting() {
    let (_dir, f) = file("one\n");
    let dir = f.parent().unwrap().to_path_buf();
    let mut h = emacs(&f);
    h.keys("<C-x><C-w>");
    answer_file(
        &mut h,
        "Write file: ",
        &format!("{}/copy.txt", dir.display()),
    );
    assert_eq!(read(&dir.join("copy.txt")), "one\n");
    std::fs::write(dir.join("old.txt"), "old\n").unwrap();
    h.keys("x<C-x><C-w>");
    answer_file(
        &mut h,
        "Write file: ",
        &format!("{}/old.txt", dir.display()),
    );
    assert_eq!(h.status(), "File old.txt exists; overwrite? (y or n) ");
    h.keys("y");
    assert_eq!(read(&dir.join("old.txt")), "xone\n");
}

/// #2539 review F5: a name typed after the prefilled default directory stands on its own when it starts
/// again with `/` or `~/` (`substitute-in-file-name`, Emacs 31.1: `/a/b//c/d` is `/c/d`, `~/w/~/x` is
/// `~/x`), for `C-x C-f` and `C-x C-w` alike.
#[test]
fn a_name_typed_after_the_default_directory_starts_again() {
    let (_dir, f) = file("one\n");
    let dir = f.parent().unwrap().to_path_buf();
    std::fs::write(dir.join("g.txt"), "g\n").unwrap();
    let mut h = emacs(&f);
    h.keys("<C-x><C-f>");
    assert!(h.status().ends_with('/'), "{}", h.status());
    h.keys(&format!("{}/g.txt<CR>", dir.display()));
    assert_eq!(h.text(), "g\n", "{}", h.status());
    h.keys("<C-x><C-w>");
    assert!(h.status().ends_with('/'), "{}", h.status());
    h.keys(&format!("{}/w.txt<CR>", dir.display()));
    assert_eq!(read(&dir.join("w.txt")), "g\n");
}

/// `find-sibling-file` without a file or without rules says what Emacs says.
#[test]
fn find_sibling_file_errors() {
    let mut h = Headless::emacs("a\n");
    h.keys("<M-x>find-sibling-file<CR>");
    assert_eq!(h.status(), "Not visiting a file");
    let (_dir, f) = file("one\n");
    let mut h = emacs(&f);
    h.keys("<M-x>find-sibling-file<CR>");
    assert_eq!(
        h.status(),
        "The `find-sibling-rules' variable has not been configured"
    );
}
