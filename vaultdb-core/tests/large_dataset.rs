use vaultdb_core::VaultDB;
use tempfile::tempdir;

#[test]
fn test_large_dataset() {
    let dir = tempdir().unwrap();
    let db = VaultDB::open(dir.path()).unwrap();

    let n = 5_000u32; // 5k keys for CI speed; target in spec is 1M for actual perf runs

    // Insert in sorted order
    for i in 0..n {
        db.put(format!("lrg:{i:08}").as_bytes(), format!("val:{i}").as_bytes()).unwrap();
    }

    // Verify sorted scan
    let txn = db.begin_read().unwrap();
    let results: Vec<_> = txn.scan(b"lrg:00000000", b"lrg:99999999")
        .unwrap()
        .collect::<vaultdb_core::Result<Vec<_>>>()
        .unwrap();

    assert_eq!(results.len(), n as usize, "expected {n} results");

    // Verify lexicographic order
    for w in results.windows(2) {
        assert!(w[0].0 < w[1].0, "scan not in sorted order");
    }

    // Checkpoint and reopen to verify persistence
    db.checkpoint().unwrap();
    drop(db);

    let db2 = VaultDB::open(dir.path()).unwrap();
    let v = db2.get(format!("lrg:{:08}", n / 2).as_bytes()).unwrap();
    assert!(v.is_some(), "key missing after checkpoint and reopen");
}
