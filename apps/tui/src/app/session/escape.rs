use std::time::Duration;

use crate::platform::terminal::deadline::Profile;

impl super::Session {
    pub(super) fn input_profile(&self) -> Profile {
        if !self.emacs_profile {
            let ms = if self.ui_opts.ttimeout {
                u64::try_from(self.ui_opts.ttimeoutlen).unwrap_or(0)
            } else {
                0
            };
            return Profile::Vim {
                ttimeoutlen: Duration::from_millis(ms),
            };
        }
        let e = self.ed.files.write.emacs.as_ref();
        if self.emacs_editing_reads() {
            Profile::EmacsEditing {
                timeout: e
                    .and_then(|e| e.escape_sequence_timeout)
                    .map(Duration::from_millis),
            }
        } else {
            Profile::EmacsOther {
                read_key_delay: Duration::from_millis(e.map_or(10, |e| e.read_key_delay)),
            }
        }
    }

    /// RFC-0030 R3: every reader but `feed_emacs` outside the minibuffer takes `read_key_delay`.
    fn emacs_editing_reads(&self) -> bool {
        if self.pager.prompt != crate::ui::message::Prompt::None
            || self.overlay_open()
            || self.lsp.completion_view().is_some()
            || self.engine.cmdline().is_some()
        {
            return false;
        }
        #[cfg(unix)]
        {
            let ws = &self.ed.ws;
            if self.terminals.contains_key(&ws.focused_buffer())
                && matches!(ws.focused().view.mode(), ruse_core::Mode::Terminal)
            {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Profile;
    use crate::headless::Headless;
    use std::time::Duration;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn vim_reads_ttimeoutlen_and_never_the_emacs_keys() {
        let mut h = Headless::vim("a\n");
        assert_eq!(
            h.session().input_profile(),
            Profile::Vim {
                ttimeoutlen: MS(50)
            }
        );
        h.set_options("ttm=200").unwrap();
        assert_eq!(
            h.session().input_profile(),
            Profile::Vim {
                ttimeoutlen: MS(200)
            }
        );
        h.keys(":");
        assert_eq!(
            h.session().input_profile(),
            Profile::Vim {
                ttimeoutlen: MS(200)
            },
            "every reader"
        );
        h.keys("<Esc>");
        h.set_options("nottimeout").unwrap();
        assert_eq!(
            h.session().input_profile(),
            Profile::Vim { ttimeoutlen: MS(0) }
        );
        let s = h.session_mut();
        let mut vars = s.ed.files.write.emacs.clone().unwrap_or_default();
        vars.read_key_delay = 5000;
        vars.escape_sequence_timeout = Some(5000);
        s.ed.files.write.emacs = Some(vars);
        assert_eq!(
            h.session().input_profile(),
            Profile::Vim { ttimeoutlen: MS(0) }
        );
    }

    #[test]
    fn emacs_scopes_the_deadline_by_the_reader_of_the_next_key() {
        let mut h = Headless::emacs("a\n");
        let editing = Profile::EmacsEditing { timeout: None };
        assert_eq!(h.session().input_profile(), editing);
        h.session_mut().ui_opts.ttimeoutlen = 0;
        assert_eq!(h.session().input_profile(), editing, "ttimeoutlen is inert");
        h.keys("<M-x>");
        let other = Profile::EmacsOther {
            read_key_delay: MS(10),
        };
        assert_eq!(h.session().input_profile(), other, "the minibuffer");
        h.keys("<C-g>");
        assert_eq!(h.session().input_profile(), editing);
        h.session_mut().pager.prompt = crate::ui::message::Prompt::More;
        assert_eq!(h.session().input_profile(), other, "--More--");
        h.session_mut().pager.prompt = crate::ui::message::Prompt::None;
        h.keys("<C-x><C-f>");
        assert!(h.session().overlay_open(), "find-file prompts");
        assert_eq!(h.session().input_profile(), other, "the find-file prompt");
        h.keys("<C-g>");
        assert_eq!(h.session().input_profile(), editing);
        h.session_mut().overlay = Some(crate::ui::overlay::Overlay::Digraphs(
            crate::ui::picker::digraph::open(),
        ));
        assert_eq!(h.session().input_profile(), other, "a picker");
        h.session_mut().overlay = None;
        let s = h.session_mut();
        let mut vars = s.ed.files.write.emacs.clone().unwrap_or_default();
        vars.escape_sequence_timeout = Some(100);
        vars.read_key_delay = 30;
        s.ed.files.write.emacs = Some(vars);
        assert_eq!(
            h.session().input_profile(),
            Profile::EmacsEditing {
                timeout: Some(MS(100))
            }
        );
        h.keys("<M-x>");
        assert_eq!(
            h.session().input_profile(),
            Profile::EmacsOther {
                read_key_delay: MS(30)
            }
        );
    }
}
