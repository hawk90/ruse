//! One canary per INV-CHILD path banned in `clippy.toml` (RFC-0049 R3). A banned path that stops resolving
//! (a method renamed, a libc reorganisation) is only a warning to clippy, even under `-D warnings`, and the
//! ban would silently stop. Each canary names exactly its banned path under an `#[expect]`: once the path
//! no longer resolves, the expectation is unfulfilled and the build fails. Each one is also the gate's
//! planted violation: without its `#[expect]`, clippy rejects it. The canaries only name the functions;
//! nothing here is ever called.

use std::process::{Child, Command};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Command::new`"
)]
const _: () = {
    let _ = Command::new::<&str>;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Command::spawn`"
)]
const _: () = {
    let _ = Command::spawn;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Command::output`"
)]
const _: () = {
    let _ = Command::output;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Command::status`"
)]
const _: () = {
    let _ = Command::status;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Child::kill`"
)]
const _: () = {
    let _ = Child::kill;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Child::wait`"
)]
const _: () = {
    let _ = Child::wait;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Child::try_wait`"
)]
const _: () = {
    let _ = Child::try_wait;
};

#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::process::Child::wait_with_output`"
)]
const _: () = {
    let _ = Child::wait_with_output;
};

#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::os::unix::process::CommandExt::pre_exec`"
)]
const _: () = {
    let _ =
        <Command as std::os::unix::process::CommandExt>::pre_exec::<fn() -> std::io::Result<()>>;
};

/// The libc paths. Like the ones above, each canary names the function item and no pointer type: the
/// signatures differ between platforms (`forkpty` on macOS and Linux, for one).
#[cfg(unix)]
mod libc_paths {
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::fork`"
    )]
    const _: () = {
        let _ = libc::fork;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::forkpty`"
    )]
    const _: () = {
        let _ = libc::forkpty;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execve`"
    )]
    const _: () = {
        let _ = libc::execve;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execvp`"
    )]
    const _: () = {
        let _ = libc::execvp;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::posix_spawn`"
    )]
    const _: () = {
        let _ = libc::posix_spawn;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::posix_spawnp`"
    )]
    const _: () = {
        let _ = libc::posix_spawnp;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::kill`"
    )]
    const _: () = {
        let _ = libc::kill;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::killpg`"
    )]
    const _: () = {
        let _ = libc::killpg;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::waitpid`"
    )]
    const _: () = {
        let _ = libc::waitpid;
    };
    // `vfork` and `clone` resolve on Linux only (`clippy.toml` marks both `allow-invalid`), so their
    // canaries are Linux-only too.
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::vfork`"
    )]
    const _: () = {
        let _ = libc::vfork;
    };
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::clone`"
    )]
    const _: () = {
        let _ = libc::clone;
    };
}
