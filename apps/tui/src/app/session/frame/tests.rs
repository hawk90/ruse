use super::super::{SessionInit, TermInfo};
use super::*;

/// #1740, RFC-0038: while a pass's shared budget leaves a terminal's output queued, the loop polls with
/// a zero timeout; once the lane runs dry it blocks (no tick: the PTY reader wakes it).
#[test]
fn a_terminal_backlog_polls_without_waiting_a_tick() {
    let dir = crate::TestDir::new("poll-backlog");
    let mut s = Session::new(SessionInit {
        path: None,
        fmt: crate::persist::encoding::FileFormat::default(),
        initial: Vec::new(),
        status: String::new(),
        profile: "vim",
        term: TermInfo::default(),
        cwd: dir.to_path_buf(),
        trusted: None,
        rescue: false,
    });
    s.sched = crate::sched::Scheduler::new(crate::sched::Mode::Wake);
    let pump = s.sched.pump();
    let Ok(mut term) = crate::vterm::buffer::Terminal::spawn(&["/bin/sh"], 24, 80, pump.clone())
    else {
        return; // no PTY available (sandbox) — nothing to assert
    };
    term.send(b"yes ruse_backlog | head -n 50000; exit\n");
    let id = s.ed.ws.focused_buffer();
    s.terminals.insert(id, term);
    s.sched.register_pty(id, &pump);
    assert_eq!(s.poll_ms(), None, "an idle lane adds no wait");

    // A spent budget stops each pass after one slice, so any queued flood leaves a backlog.
    s.sched.set_budget(Duration::ZERO);
    let start = std::time::Instant::now();
    // A hang guard: the backlog must build; only "never" fails (#2297).
    while s.poll_ms() != Some(0) && start.elapsed() < Duration::from_secs(60) {
        crate::app::session::frame::gather::ingest_lanes(
            &mut s.sched,
            &mut s.terminals,
            None,
            crate::sched::Cut::default(),
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(s.poll_ms(), Some(0), "a flood never outran one pass");

    // Drain the flood out: the child exits and the backlog ends.
    s.sched.set_budget(crate::sched::BUDGET);
    let start = std::time::Instant::now();
    while (s.terminals[&id].is_running() || s.poll_ms() == Some(0))
        && start.elapsed() < Duration::from_secs(60)
    {
        crate::app::session::frame::gather::ingest_lanes(
            &mut s.sched,
            &mut s.terminals,
            None,
            crate::sched::Cut::default(),
        );
    }
    assert_ne!(s.poll_ms(), Some(0));
    assert_eq!(s.sched.wait_hint([]), None, "a dry lane blocks: no tick");
}

/// RFC-0038 (D-079): wiping a terminal's buffer trips its lanes' token in the lifecycle drain, so its
/// reader stops waking the loop, and its lanes leave the inventory with the terminal.
#[test]
fn a_terminal_buffer_wipe_trips_its_lanes() {
    let dir = crate::TestDir::new("lane-wipe");
    let mut s = Session::new(SessionInit {
        path: None,
        fmt: crate::persist::encoding::FileFormat::default(),
        initial: Vec::new(),
        status: String::new(),
        profile: "vim",
        term: TermInfo::default(),
        cwd: dir.to_path_buf(),
        trusted: None,
        rescue: false,
    });
    let pump = s.sched.pump();
    let Ok(term) = crate::vterm::buffer::Terminal::spawn(&["/bin/sh"], 24, 80, pump.clone()) else {
        return; // no PTY available (sandbox) — nothing to assert
    };
    let id = s.ed.ws.add_buffer(Vec::new(), Some("term".into()));
    s.terminals.insert(id, term);
    s.sched.register_pty(id, &pump);
    assert_eq!(s.sched.lanes().len(), 2);
    s.ed.ws.remove_buffer(id);
    s.drain_lifecycle();
    s.assert_no_retired_ids();
    assert!(pump.cancelled(), "the wipe tripped the lane token");
    assert!(s.sched.lanes().is_empty());
    assert!(!s.terminals.contains_key(&id));
}
