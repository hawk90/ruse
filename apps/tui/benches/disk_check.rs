//! The external-change sweep (RFC-0023 §8, #2219): `Session::check_disk` runs `persist::disk::check` for
//! every file buffer after every Ex command, on `:checktime`, on FocusGained and on the idle timer. One
//! iteration checks N unchanged files ruse has read, as that loop does: the common path.

use std::path::PathBuf;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use ruse_tui::persist::disk::{self, State};

fn setup(n: usize) -> (PathBuf, Vec<PathBuf>) {
    let dir = std::env::temp_dir().join(format!("ruse-bench-disk-{n}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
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
        let _ = std::fs::remove_dir_all(&dir);
    }
    g.finish();
}

criterion_group!(benches, bench_disk_check);
criterion_main!(benches);
