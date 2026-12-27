//! The external-change sweep (RFC-0023 §8, #2219): `Session::check_disk` runs `persist::disk::check` for
//! every file buffer after every Ex command, on `:checktime`, on FocusGained and on the idle timer. One
//! iteration checks N unchanged files ruse has read, as that loop does: the common path.

#[allow(
    dead_code,
    reason = "the shared test hygiene module: this bench uses only its TestDir"
)]
#[path = "../tests/support/hygiene/mod.rs"]
mod hygiene;
use hygiene::TestDir;
use std::path::PathBuf;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use ruse_tui::persist::disk::{self, State};

fn setup(n: usize) -> (TestDir, Vec<PathBuf>) {
    let dir = TestDir::new(&format!("bench-disk-{n}"));
    let files = (0..n)
        .map(|i| {
            let f = dir.join(format!("f{i}.txt"));
            let bytes = format!("file {i}\n");
            std::fs::write(&f, &bytes).unwrap();
            disk::saw(&f, bytes.as_bytes());
            f
        })
        .collect();
    (dir, files)
}

fn bench_disk_check(c: &mut Criterion) {
    let mut g = c.benchmark_group("disk_check");
    g.sample_size(20);
    for n in [100usize, 1_000] {
        let (dir, files) = setup(n);
        g.bench_with_input(BenchmarkId::from_parameter(n), &files, |b, files| {
            b.iter(|| {
                for f in files {
                    assert_eq!(disk::check(f), State::Same);
                }
            })
        });
        drop(dir);
    }
    g.finish();
}

criterion_group!(benches, bench_disk_check);
criterion_main!(benches);
