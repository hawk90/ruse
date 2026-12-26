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

#[cfg(unix)]
#[expect(
    clippy::disallowed_methods,
    reason = "INV-CHILD: canary for `std::os::unix::process::CommandExt::before_exec`"
)]
#[allow(
    deprecated,
    reason = "the canary names the deprecated alias of `pre_exec` on purpose"
)]
const _: () = {
    let _ =
        <Command as std::os::unix::process::CommandExt>::before_exec::<fn() -> std::io::Result<()>>;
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
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::system`"
    )]
    const _: () = {
        let _ = libc::system;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::popen`"
    )]
    const _: () = {
        let _ = libc::popen;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execv`"
    )]
    const _: () = {
        let _ = libc::execv;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execl`"
    )]
    const _: () = {
        let _ = libc::execl;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execle`"
    )]
    const _: () = {
        let _ = libc::execle;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execlp`"
    )]
    const _: () = {
        let _ = libc::execlp;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::wait`"
    )]
    const _: () = {
        let _ = libc::wait;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::waitid`"
    )]
    const _: () = {
        let _ = libc::waitid;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::wait4`"
    )]
    const _: () = {
        let _ = libc::wait4;
    };
    // `vfork`, `clone`, `execvpe`, `fexecve`, `sigqueue` and `daemon` resolve on Linux only (`clippy.toml`
    // marks them `allow-invalid`), so their canaries are Linux-only too.
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::vfork`"
    )]
    #[allow(
        deprecated,
        reason = "libc deprecates `vfork` (rust-lang/libc#1596); the canary names it on purpose"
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
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execvpe`"
    )]
    const _: () = {
        let _ = libc::execvpe;
    };
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::fexecve`"
    )]
    const _: () = {
        let _ = libc::fexecve;
    };
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::sigqueue`"
    )]
    const _: () = {
        let _ = libc::sigqueue;
    };
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::daemon`"
    )]
    const _: () = {
        let _ = libc::daemon;
    };
    // `execvP` resolves on macOS only (`clippy.toml` marks it `allow-invalid`).
    #[cfg(target_vendor = "apple")]
    #[expect(
        clippy::disallowed_methods,
        reason = "INV-CHILD: canary for `libc::execvP`"
    )]
    const _: () = {
        let _ = libc::execvP;
    };
}
