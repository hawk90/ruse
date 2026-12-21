//! A language server's process group (#1923). On Unix each server starts as the leader of its own process
//! group (`child::Spec::spawn_workspace`), so everything it starts (a wrapper script's real server, helpers
//! that inherit its stdout) can be signalled together:
//!
//! - **Teardown** (`ChildHandle::end_server`, RFC-0050): the reaper thread watches for the leader's exit
//!   until an absolute deadline (the shutdown grace, the flush and [`EXIT_GRACE`] after the stop began, cut
//!   to [`EXIT_GRACE`] after `exit` is written and flushed); then the group is sent `SIGTERM`, given
//!   [`TERM_GRACE`], and sent `SIGKILL`, and the leader is reaped. A leader that exits during the watch has
//!   what is left of its group `SIGKILL`ed and is reaped at once. Quit is bounded whatever the server
//!   spawned, and no helper outlives the editor holding the server's stdout open. Servers stopped together
//!   share each grace, so N servers cost one of each, not N (#1016).
//! - **Suspend** and **fatal signal**: the server groups are the members of `child::groups` (#2472), which
//!   `signals::stop_process_group` stops and continues with the editor (#988) and the signal watchdog hangs
//!   up. macOS undoes any stop signal (SIGSTOP too) that reaches a process inside `execve` once the exec
//!   completes, so a server process caught mid-exec (a wrapper exec'ing the real server, a helper being
//!   started) keeps running.
//!
//! A server's group is signalled only while its leader is unreaped, so the editor never signals a recycled
//! id: `LspClient::poll` watches for the leader's exit without reaping it, and the leader leaves the
//! registry just before its reap. Off Unix the server is killed and polled for its exit directly.

#[cfg(unix)]
use std::time::Duration;

/// How long a server whose stdin was closed (after `exit` was written) gets to exit on its own.
#[cfg(unix)]
pub(crate) const EXIT_GRACE: Duration = Duration::from_millis(100);

/// How long the group gets after `SIGTERM` before `SIGKILL`.
#[cfg(unix)]
pub(crate) const TERM_GRACE: Duration = Duration::from_millis(100);
