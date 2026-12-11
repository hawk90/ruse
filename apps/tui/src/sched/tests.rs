use super::*;

/// Buffer number `n`, issued the only way outside the core can: by a workspace.
fn doc(n: u64) -> DocumentId {
    let mut ws = ruse_core::Workspace::new("");
    let mut id = DocumentId::FIRST;
    while id.number() < n {
        id = ws.add_buffer("", None);
    }
    id
}

/// A scheduler in `mode` with `n` terminal lanes (docs 1..=n) and their pumps.
fn with_lanes(mode: Mode, n: u64) -> (Scheduler, Vec<Pump>) {
    let mut s = Scheduler::new(mode);
    let pumps = (1..=n)
        .map(|i| {
            let p = s.pump();
            s.register_lane(
                LaneKey::Pty(doc(i)),
                Dir::Ingest,
                Overflow::NeverDrop,
                Bound::Chunks {
                    count: 64,
                    size: 4096,
                },
                &p,
            );
            s.register_lane(
                LaneKey::Pty(doc(i)),
                Dir::Egress,
                Overflow::RejectNewest,
                Bound::Bytes(64 * 1024),
                &p,
            );
            p
        })
        .collect();
    (s, pumps)
}

/// The slice cost the injected clock charges: about a 256-byte PTY slice of scrolling output.
const SLICE: Duration = Duration::from_micros(100);

/// One pass over lanes that never run dry, on a clock that advances [`SLICE`] per fed slice: the lanes in
/// the order they were fed, and the time the pass spent.
fn flood_pass(s: &mut Scheduler) -> (Vec<LaneKey>, Duration) {
    let now = std::cell::Cell::new(Duration::ZERO);
    let mut order = Vec::new();
    s.ingest(&mut || now.get(), &mut |key| {
        if order.last() != Some(&key) {
            order.push(key);
        }
        now.set(now.get() + SLICE);
        Step::Fed
    });
    (order, now.get())
}

#[test]
fn the_kill_switch_and_non_unix_targets_tick() {
    assert_eq!(Mode::parse(Some("tick")), Mode::Tick);
    let wake = if cfg!(unix) { Mode::Wake } else { Mode::Tick };
    assert_eq!(Mode::parse(None), wake);
    assert_eq!(Mode::parse(Some("")), wake);
    assert_eq!(Mode::parse(Some("wake")), wake);
}

/// RFC-0038 Tests: three flooding terminals spend one shared budget per pass, not one each (B2), and each
/// goes first in turn (B5).
#[test]
fn three_flooding_lanes_spend_one_budget_per_pass() {
    for n in [1, 3] {
        let (mut s, _pumps) = with_lanes(Mode::Wake, n);
        let mut firsts = Vec::new();
        for _ in 0..n {
            let (order, spent) = flood_pass(&mut s);
            assert!(
                spent >= BUDGET && spent <= BUDGET + SLICE,
                "{n} lanes: a pass spent {spent:?}"
            );
            assert_eq!(order.len(), 1, "the first lane took the whole budget");
            firsts.push(order[0]);
            assert_eq!(s.wait_hint([]), Some(Duration::ZERO), "output still queued");
            assert!(
                s.woken(),
                "the next pass comes at once: a pump need not signal"
            );
        }
        let want: Vec<LaneKey> = (1..=n).map(|i| LaneKey::Pty(doc(i))).collect();
        assert_eq!(firsts, want, "the start rotates one lane per pass");
    }
}

/// Lanes with a little output each are all drained in one pass, from the cursor on, and the egress lanes
/// are never visited.
#[test]
fn a_pass_visits_every_ingest_lane_from_the_cursor() {
    let (mut s, _pumps) = with_lanes(Mode::Wake, 3);
    let mut left = [2, 1, 3];
    let mut seen = Vec::new();
    for pass in 0..2 {
        seen.clear();
        assert!(s.ingest(&mut || Duration::ZERO, &mut |key| {
            let i = key.owner().expect("only terminal lanes here").number();
            seen.push(i);
            let n = &mut left[usize::try_from(i - 1).unwrap()];
            if *n == 0 {
                return Step::Dry;
            }
            *n -= 1;
            Step::Fed
        }));
        assert_eq!(s.wait_hint([]), None, "pass {pass}: every lane ran dry");
        left = [2, 1, 3];
    }
    // The second pass started at the second lane.
    assert_eq!(seen, [2, 2, 3, 3, 3, 3, 1, 1, 1]);
}

/// The waker's flag (RFC-0038 § Waking): a wake sets it, the loop's clear re-opens it, and with nothing
/// fed the pass reports no change.
#[test]
fn a_wake_sets_the_flag_until_the_loop_clears_it() {
    let (mut s, pumps) = with_lanes(Mode::Wake, 2);
    assert!(!s.woken());
    pumps[0].wake();
    pumps[1].wake();
    assert!(s.woken());
    assert!(!s.ingest(&mut || Duration::ZERO, &mut |_| Step::Dry));
    assert!(!s.woken(), "the pass cleared the flag before it drained");
    pumps[1].wake();
    assert!(s.woken(), "a send after the clear wakes again");
}

/// #2220: a wake signals only a loop that sleeps, once per sleep. A busy loop is never signalled (a
/// `SIGWINCH` pending when it next polls would be read ahead of a key typed meanwhile, and crossterm would
/// not report that key again); it sees the flag instead and does not block.
#[test]
fn a_wake_signals_only_a_sleeping_loop_once() {
    let (mut s, _pumps) = with_lanes(Mode::Wake, 1);
    assert!(!s.waker.wake(), "the loop is busy: no signal");
    assert!(!s.sleep(), "output is pending: the loop must not block");
    assert!(
        !s.waker.wake(),
        "the loop took its sleep back: still no signal"
    );
    s.woke();
    s.ingest(&mut || Duration::ZERO, &mut |_| Step::Dry);
    assert!(s.sleep(), "nothing pending: the loop blocks");
    assert!(s.waker.wake(), "the first wake of a sleep signals");
    assert!(!s.waker.wake(), "at most one signal per sleep");
    s.woke();
    assert!(!s.waker.wake(), "the loop is awake: no signal");
}

/// The order that loses no wake (RFC-0038 § Waking, step (c)): a single send racing the loop's sleep
/// either is seen by the loop, which then does not block, or finds the loop asleep and signals it.
#[test]
fn a_wake_racing_the_sleep_is_never_lost() {
    use std::sync::Barrier;
    let (mut s, pumps) = with_lanes(Mode::Wake, 1);
    let waker = pumps[0].waker.clone();
    let go = Arc::new(Barrier::new(2));
    let (tx, rx) = std::sync::mpsc::channel();
    let pump = {
        let go = go.clone();
        std::thread::spawn(move || {
            for _ in 0..20_000 {
                go.wait();
                tx.send(waker.wake()).unwrap();
                go.wait();
            }
        })
    };
    for _ in 0..20_000 {
        s.ingest(&mut || Duration::ZERO, &mut |_| Step::Dry);
        go.wait();
        let blocks = s.sleep();
        let signalled = rx.recv().unwrap();
        s.woke();
        assert!(
            !blocks || signalled,
            "the loop blocked and no wake signalled it"
        );
        go.wait();
    }
    pump.join().unwrap();
}

/// Wiping a terminal's buffer trips its lanes' token: the pump sees it and wakes nobody, and the lanes
/// leave the inventory. Another terminal's lanes stay.
#[test]
fn a_buffer_wipe_trips_its_lane_token() {
    let (mut s, pumps) = with_lanes(Mode::Wake, 2);
    assert_eq!(s.lanes().len(), 4);
    assert_eq!(s.close_owner(doc(1)), 2);
    assert!(pumps[0].cancelled());
    assert!(!pumps[1].cancelled());
    assert!(s.lanes().iter().all(|l| l.key.owner() == Some(doc(2))));
    s.ingest(&mut || Duration::ZERO, &mut |_| Step::Dry);
    pumps[0].wake();
    assert!(!s.woken(), "a cancelled lane wakes nobody");
    assert_eq!(s.close_owner(doc(1)), 0);
}

/// `wait_hint`: block with no lane output and no timer (B3); the nearest timer; the tick only under the
/// kill-switch, and only while an ingest lane is open.
#[test]
fn wait_hint_blocks_unless_output_is_queued_or_a_timer_is_due() {
    let ms = Duration::from_millis;
    let (s, _pumps) = with_lanes(Mode::Wake, 1);
    assert_eq!(s.wait_hint([]), None);
    assert_eq!(s.wait_hint([ms(500), ms(40)]), Some(ms(40)));

    let (mut s, _pumps) = with_lanes(Mode::Tick, 1);
    assert_eq!(s.wait_hint([]), Some(TICK));
    assert_eq!(s.wait_hint([ms(5)]), Some(ms(5)));
    s.set_backlog(true);
    assert_eq!(s.wait_hint([ms(5)]), Some(Duration::ZERO));
    s.set_backlog(false);
    s.close_owner(doc(1));
    assert_eq!(s.wait_hint([]), None, "no lane, no tick");
}

/// A terminal's lanes carry the bounds and policies of B4: output `NeverDrop` within the PTY channel,
/// keys `RejectNewest` within the writer queue.
#[cfg(unix)]
#[test]
fn a_terminal_registers_its_output_and_key_lanes() {
    let mut s = Scheduler::new(Mode::Wake);
    let p = s.pump();
    s.register_pty(doc(7), &p);
    let got: Vec<(Dir, Overflow, Bound)> = s
        .lanes()
        .iter()
        .map(|l| (l.dir, l.policy, l.bound))
        .collect();
    assert_eq!(
        got,
        [
            (
                Dir::Ingest,
                Overflow::NeverDrop,
                Bound::Chunks {
                    count: 64,
                    size: 4096
                }
            ),
            (Dir::Egress, Overflow::RejectNewest, Bound::Bytes(64 * 1024)),
        ]
    );
}

/// RFC-0038 slice 2: a language server's lanes carry B4: its messages `NeverDrop` within 128 MiB of
/// frames (twice the largest frame), its writes `CoalesceLatest` within the writer queue. No buffer owns
/// them, so a buffer wipe leaves them.
#[test]
fn a_language_server_registers_its_message_and_write_lanes() {
    let mut s = Scheduler::new(Mode::Wake);
    let p = s.pump();
    s.register_lsp("rust-analyzer", &p);
    let got: Vec<(Dir, Overflow, Bound)> = s
        .lanes()
        .iter()
        .map(|l| (l.dir, l.policy, l.bound))
        .collect();
    assert_eq!(
        got,
        [
            (Dir::Ingest, Overflow::NeverDrop, Bound::Bytes(128 << 20)),
            (
                Dir::Egress,
                Overflow::CoalesceLatest,
                Bound::Bytes(32 << 20)
            ),
        ]
    );
    assert_eq!(s.lanes()[0].key.to_string(), "lsp rust-analyzer");
    assert_eq!(s.lanes()[0].key.owner(), None);
    assert_eq!(s.close_owner(doc(1)), 0);
    assert_eq!(s.lanes().len(), 2);
}

/// B3 on Unix, the ticks elsewhere (D-079): with only a language server's lanes the loop blocks, woken by
/// its reader; under the kill-switch it polls every `LSP_TICK` (the old 100 ms), and every `TICK` once a
/// terminal is open too.
#[test]
fn a_language_server_lane_ticks_only_without_the_waker() {
    let mut s = Scheduler::new(Mode::Wake);
    let p = s.pump();
    s.register_lsp("clangd", &p);
    assert_eq!(s.wait_hint([]), None, "woken, not ticked");

    let mut s = Scheduler::new(Mode::Tick);
    let p = s.pump();
    s.register_lsp("clangd", &p);
    assert_eq!(s.wait_hint([]), Some(LSP_TICK));
    assert_eq!(LSP_TICK, Duration::from_millis(100));
    s.register_lane(
        LaneKey::Pty(doc(1)),
        Dir::Ingest,
        Overflow::NeverDrop,
        Bound::Chunks {
            count: 64,
            size: 4096,
        },
        &p,
    );
    assert_eq!(s.wait_hint([]), Some(TICK), "a terminal's tick is shorter");
}

/// A terminal and a language server share one budget per pass (B2), visited round-robin (B5): a flooding
/// server cannot starve a terminal, nor the other way round.
#[test]
fn terminal_and_server_lanes_share_one_budget() {
    let (mut s, _pumps) = with_lanes(Mode::Wake, 1);
    let p = s.pump();
    s.register_lsp("rust-analyzer", &p);
    let (first, spent) = flood_pass(&mut s);
    assert!(spent >= BUDGET && spent <= BUDGET + SLICE, "{spent:?}");
    let (second, _) = flood_pass(&mut s);
    assert_eq!(first, [LaneKey::Pty(doc(1))]);
    assert_eq!(second, [LaneKey::Lsp("rust-analyzer")]);
}

/// B4 `NeverDrop` (RFC-0038 slice 2): a byte lane takes items until the next would pass its bound, then
/// holds the producer (nothing is dropped) until the loop takes one; an empty lane takes one item of any
/// size; the producer wakes the loop after each send; a dropped receiver releases a held producer.
#[test]
fn a_byte_lane_holds_its_producer_at_the_bound_and_drops_nothing() {
    use std::sync::atomic::AtomicUsize;
    let s = Scheduler::new(Mode::Wake);
    let (tx, rx) = byte_lane::<u32>(100, s.pump());
    tx.send(0, 40).unwrap();
    tx.send(1, 60).unwrap();
    assert_eq!(rx.queued_bytes(), 100);
    assert!(s.woken(), "a send wakes the loop");
    let sent = Arc::new(AtomicUsize::new(2));
    let producer = {
        let sent = Arc::clone(&sent);
        std::thread::spawn(move || {
            for i in 2..6u32 {
                tx.send(i, 50).unwrap();
                sent.store(i as usize + 1, Ordering::SeqCst);
            }
        })
    };
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sent.load(Ordering::SeqCst), 2, "held at the bound");
    let mut got = Vec::new();
    while got.len() < 6 {
        match rx.try_recv() {
            Some(v) => got.push(v),
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    assert_eq!(got, [0, 1, 2, 3, 4, 5], "in order, none dropped");
    producer.join().unwrap();

    // A producer held at the bound is released, with an error, when the loop's half goes.
    let (tx, rx) = byte_lane::<&str>(10, s.pump());
    tx.send("big", 1000).unwrap();
    let held = std::thread::spawn(move || tx.send("next", 1));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        rx.queued_bytes(),
        1000,
        "an empty lane took one item of any size"
    );
    drop(rx);
    assert!(
        held.join().unwrap().is_err(),
        "released when the loop's half goes"
    );
}

/// Task records (RFC-0038 slice 2): an LSP request is a task with its kind, document, base revision and
/// cancel token; its reply ends it; a wipe of its document cancels it (the token trips, it leaves the
/// inventory), and the counts say how each ended.
#[test]
fn a_task_ends_with_its_reply_or_its_document() {
    let mut t = Tasks::default();
    let req = |request, method: &str| TaskKind::LspRequest {
        server: "rust-analyzer".into(),
        request,
        method: method.into(),
    };
    let base = Revision::ZERO;
    let a = t.open(req(1, "textDocument/hover"), doc(1), base);
    t.open(req(2, "textDocument/completion"), doc(2), base.next());
    t.open(req(3, "textDocument/definition"), doc(2), base);
    assert_eq!(t.lsp_request("rust-analyzer", 1), Some(a));
    assert_eq!(t.lsp_request("clangd", 1), None);
    let token = t
        .running()
        .find(|r| r.doc == doc(2))
        .map(|r| r.cancel_token().clone())
        .unwrap();
    let r = t.finish(a).unwrap();
    assert_eq!((r.doc, r.base), (doc(1), base));
    assert_eq!(r.kind.label(), "lsp textDocument/hover");
    assert!(t.finish(a).is_none(), "ended once");
    assert_eq!(t.cancel_doc(doc(2)), 2);
    assert!(token.is_cancelled(), "the wipe tripped the token");
    assert_eq!(t.running().count(), 0);
    assert_eq!(t.ended(), (1, 2));
}
