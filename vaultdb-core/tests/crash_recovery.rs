use vaultdb_core::VaultDB;
use tempfile::tempdir;

#[test]
fn test_crash_recovery_integration() {
    let dir = tempdir().unwrap();

    // Phase 1: open, write 500 keys, kill without checkpoint
    {
        let db = VaultDB::open(dir.path()).unwrap();
        for i in 0..500u32 {
            db.put(format!("key:{i}").as_bytes(), b"value").unwrap();
        }
        // Deliberately drop without checkpoint — simulates crash
    }

    // Phase 2: reopen, verify all 500 keys are recovered via WAL replay
    {
        let db = VaultDB::open(dir.path()).unwrap();
        for i in 0..500u32 {
            let v = db.get(format!("key:{i}").as_bytes()).unwrap();
            assert_eq!(
                v.as_deref(),
                Some(b"value".as_slice()),
                "key:{i} missing after crash recovery"
            );
        }
    }
}

#[test]
fn test_checkpoint_then_crash_integration() {
    let dir = tempdir().unwrap();
    {
        let db = VaultDB::open(dir.path()).unwrap();
        for i in 0..200u32 {
            db.put(format!("key:{i}").as_bytes(), b"checkpointed").unwrap();
        }
        db.checkpoint().unwrap(); // flush everything
        for i in 200..500u32 {
            db.put(format!("key:{i}").as_bytes(), b"post-checkpoint").unwrap();
        }
        // crash without second checkpoint
    }
    {
        let db = VaultDB::open(dir.path()).unwrap();
        for i in 0..500u32 {
            assert!(
                db.get(format!("key:{i}").as_bytes()).unwrap().is_some(),
                "key:{i} missing after checkpoint+crash"
            );
        }
    }
}
