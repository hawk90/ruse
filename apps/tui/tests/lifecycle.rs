mod support;

mod lifecycle {
    mod cli;
    mod config;
    mod config_safe;
    mod e2e;
    mod interrupt;
    mod quit;
    mod sched_wakeup;
    mod signals;
    mod suspend;
    mod suspend_pty;
}
