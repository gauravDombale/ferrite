use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use tempfile::tempdir;
use vaultdb_core::VaultDB;

fn bench_write(c: &mut Criterion) {
    let dir = tempdir().unwrap();
    let db = VaultDB::open(dir.path()).unwrap();
    let mut g = c.benchmark_group("write");
    g.throughput(Throughput::Elements(1));

    let mut i = 0u64;
    g.bench_function("put_sequential", |b| {
        b.iter(|| {
            db.put(&i.to_le_bytes(), b"hello world value padding").unwrap();
            i += 1;
        });
    });
    g.finish();
}

fn bench_read(c: &mut Criterion) {
    let dir = tempdir().unwrap();
    let db = VaultDB::open(dir.path()).unwrap();

    // Pre-populate 10k keys
    for i in 0u64..10_000 {
        db.put(&i.to_le_bytes(), b"bench read value").unwrap();
    }

    let mut g = c.benchmark_group("read");
    g.throughput(Throughput::Elements(1));

    let mut i = 0u64;
    g.bench_function("get_sequential", |b| {
        b.iter(|| {
            let key = (i % 10_000).to_le_bytes();
            let _ = db.get(&key).unwrap();
            i += 1;
        });
    });
    g.finish();
}

fn bench_mixed(c: &mut Criterion) {
    let dir = tempdir().unwrap();
    let db = VaultDB::open(dir.path()).unwrap();

    for i in 0u64..1_000 {
        db.put(&i.to_le_bytes(), b"val").unwrap();
    }

    let mut g = c.benchmark_group("mixed_80r_20w");
    g.throughput(Throughput::Elements(1));

    let mut i = 0u64;
    g.bench_function("mixed", |b| {
        b.iter(|| {
            if i % 5 == 0 {
                db.put(&i.to_le_bytes(), b"write_val").unwrap();
            } else {
                let key = (i % 1_000).to_le_bytes();
                let _ = db.get(&key).unwrap();
            }
            i += 1;
        });
    });
    g.finish();
}

criterion_group!(benches, bench_write, bench_read, bench_mixed);
criterion_main!(benches);
