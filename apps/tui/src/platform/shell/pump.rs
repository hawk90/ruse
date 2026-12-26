//! The output pump of a shell-out: the one pipe the shell's stdout and stderr share, drained by a reader
//! thread that hands chunks over a channel, so the editor thread stays free to poll for CTRL-C; and the
//! interrupt's exact take of what the pipe still holds once the shell is gone ([`Pump::take_rest`], #2507).

use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::mpsc::{self, RecvTimeoutError};

/// One chunk the reader thread read, or the read error that ended it.
type Chunk = std::io::Result<Vec<u8>>;

/// The output pipe before the shell is spawned: its read end, non-blocking, and the reader thread's
/// wake-up pipe. The write end goes to the shell.
pub(super) struct Pipe {
    reader: std::io::PipeReader,
    wake_rx: std::io::PipeReader,
    wake_tx: std::io::PipeWriter,
}

impl Pipe {
    /// The output pipe and its write end.
    pub(super) fn new() -> std::io::Result<(Pipe, std::io::PipeWriter)> {
        let (reader, writer) = std::io::pipe()?;
        // Read without blocking, so the reader thread can watch its wake-up too and an interrupt can take the
        // rest of the pipe at once ([`Pump::take_rest`]).
        set_nonblocking(reader.as_raw_fd())?;
        let (wake_rx, wake_tx) = std::io::pipe()?;
        Ok((
            Pipe {
                reader,
                wake_rx,
                wake_tx,
            },
            writer,
        ))
    }

    /// Start the reader thread. It hands chunks over so this thread stays free to poll for CTRL-C. It ends
    /// at EOF, on a read error, once this side stops listening (after an interrupt or at the cap), or when
    /// the [`Pump`] is dropped. Each read happens under `output.taken`'s lock, so an interrupt that takes
    /// the lock knows every byte read before is in the channel and every byte after is still in the pipe.
    pub(super) fn start(self) -> Pump {
        let Pipe {
            reader,
            wake_rx,
            wake_tx,
        } = self;
        let output = std::sync::Arc::new(Output {
            pipe: reader,
            taken: std::sync::Mutex::new(false),
        });
        let shared = std::sync::Arc::clone(&output);
        let (tx, rx) = mpsc::channel::<Chunk>();
        #[cfg(test)]
        let gate = READER_GATE.with(std::cell::RefCell::take);
        #[cfg(test)]
        let sent_to_test = CHUNK_SENT.with(std::cell::RefCell::take);
        std::thread::spawn(move || {
            #[cfg(test)]
            if let Some(gate) = gate {
                gate();
            }
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match wait_readable(shared.pipe.as_raw_fd(), wake_rx.as_raw_fd()) {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
                let taken = shared
                    .taken
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // The lock, held by `take_rest` for the whole take, is what keeps the take exact; this flag
                // only ends the thread early once the take is done (without it the next read would go to a
                // channel nobody drains, and the thread would end at the wake).
                if *taken {
                    return; // the interrupt took the rest
                }
                let sent = match (&shared.pipe).read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => tx.send(Ok(buf[..n].to_vec())),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(e) => tx.send(Err(e)),
                };
                if sent.is_err() {
                    return;
                }
                #[cfg(test)]
                if let Some(to_test) = &sent_to_test {
                    let _ = to_test.send(());
                }
            }
        });
        Pump {
            rx,
            output,
            _wake_tx: wake_tx,
            #[cfg(test)]
            hold: HOLD_CHUNKS.with(std::cell::RefCell::take),
        }
    }
}

/// A running pump: the channel from the reader thread and the shared pipe. Dropping it ends the thread.
pub(super) struct Pump {
    rx: mpsc::Receiver<Chunk>,
    output: std::sync::Arc<Output>,
    /// The reader thread's wake-up: dropped with the pump, it ends the thread.
    _wake_tx: std::io::PipeWriter,
    #[cfg(test)]
    hold: Option<Box<dyn FnMut() -> bool>>,
}

impl Pump {
    /// The next chunk, waiting at most one interrupt poll interval.
    pub(super) fn recv(&mut self) -> Result<Chunk, RecvTimeoutError> {
        #[cfg(test)]
        let held = self.hold.as_mut().is_some_and(|hold| hold());
        #[cfg(not(test))]
        let held = false;
        if held {
            Err(RecvTimeoutError::Timeout)
        } else {
            self.rx.recv_timeout(ruse_core::interrupt::POLL_INTERVAL)
        }
    }

    /// Take the rest of an interrupted command's output into `out`, up to `limit` bytes, once its shell is
    /// gone (#2507): stop the reader thread at a read boundary, add what it already handed over, then read
    /// exactly the bytes the pipe holds now, without waiting. That is every byte the command wrote before
    /// it was stopped, however far behind the reader thread was, and nothing that a group member still
    /// running (one that ignores `SIGTERM`) writes after the count: it is not waited for, neither by a
    /// quiet window nor until EOF. What such a member writes before the shell's exit (plus one reap poll of
    /// at most 2 ms; up to the 2 s grace when the shell traps `SIGTERM`) is kept, as in nvim. Whether the
    /// output was cut at `limit`.
    pub(super) fn take_rest(&self, out: &mut Vec<u8>, limit: usize) -> bool {
        let output = &*self.output;
        let mut taken = output
            .taken
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *taken = true;
        // Under the lock the reader is between reads: what it read is in the channel, the rest in the pipe.
        while let Ok(chunk) = self.rx.try_recv() {
            // A read error ended the reader; what it read before is kept, and the pipe holds the rest.
            if let Ok(chunk) = chunk {
                if keep(out, &chunk, limit) {
                    return true;
                }
            }
        }
        let fd = output.pipe.as_raw_fd();
        let mut left = pending(fd).unwrap_or(0);
        #[cfg(test)]
        if let Some(counted) = COUNTED.with(std::cell::RefCell::take) {
            counted();
        }
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let want = left.min(buf.len());
            match (&output.pipe).read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    left -= n;
                    if keep(out, &buf[..n], limit) {
                        return true;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        false
    }
}

/// A command's output pipe, shared by the reader thread and an interrupt ([`Pump::take_rest`]).
struct Output {
    /// The read end, non-blocking.
    pipe: std::io::PipeReader,
    /// Held across each read; set once an interrupt has taken the rest, after which nothing reads.
    taken: std::sync::Mutex<bool>,
}

#[cfg(test)]
thread_local! {
    /// Run by the next `run`'s reader thread before it reads anything: a test seam (#2507) that holds
    /// the reader back (a stand-in for a starved thread) until an event.
    pub(in crate::platform::shell) static READER_GATE: std::cell::RefCell<Option<Box<dyn FnOnce() + Send>>> =
        const { std::cell::RefCell::new(None) };
    /// Run on this thread by an interrupted `run`'s [`Pump::take_rest`] once it has counted what the pipe
    /// holds and before it reads that: a test seam (#2507), so a test can have the command write more
    /// right then, as an event, and see that it is not kept.
    pub(in crate::platform::shell) static COUNTED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    /// Told by the next `run`'s reader thread each time it has handed a chunk over: a test seam (#2507).
    pub(in crate::platform::shell) static CHUNK_SENT: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> =
        const { std::cell::RefCell::new(None) };
    /// Asked by the next `run`'s wait loop before each receive; `true` skips it, leaving what the reader
    /// handed over in the channel: a test seam (#2507), so an interrupt finds chunks still there.
    pub(in crate::platform::shell) static HOLD_CHUNKS: std::cell::RefCell<Option<Box<dyn FnMut() -> bool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Put `fd` in non-blocking mode.
fn set_nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    // SAFETY: `fd` is a live pipe end the caller owns; F_GETFL / F_SETFL only touch its status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Block until `pipe` is readable (data, EOF or an error to read): `true`; or until `wake` is (its write
/// end was dropped): `false`.
fn wait_readable(pipe: std::os::fd::RawFd, wake: std::os::fd::RawFd) -> std::io::Result<bool> {
    let mut fds = [
        libc::pollfd {
            fd: pipe,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: wake,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        // SAFETY: `fds` is a live array of two pollfds; poll only writes their `revents`.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n >= 0 {
            return Ok(fds[1].revents == 0);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// How many bytes `fd`'s pipe holds now (`FIONREAD`).
fn pending(fd: std::os::fd::RawFd) -> std::io::Result<usize> {
    let mut n: libc::c_int = 0;
    // SAFETY: FIONREAD writes one `int` through the pointer, which points at `n`.
    if unsafe { libc::ioctl(fd, libc::FIONREAD, &raw mut n) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(usize::try_from(n).unwrap_or(0))
}

/// Add `chunk` to `out`, up to `limit` bytes; whether any was cut.
fn keep(out: &mut Vec<u8>, chunk: &[u8], limit: usize) -> bool {
    let room = limit - out.len();
    out.extend_from_slice(&chunk[..chunk.len().min(room)]);
    chunk.len() > room
}
