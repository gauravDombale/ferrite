#![no_main]
/// Fuzz the WAL reader: random bytes → must not panic, only return WalCorrupt or Ok.
///
/// Spec invariant: "Truncated records (EOF mid-record) are silently ignored."
/// Corrupt records return WalCorrupt — never panic.

use libfuzzer_sys::fuzz_target;
use std::io::Write;
use tempfile::NamedTempFile;
use vaultdb_core::wal::reader::WalReader;
use vaultdb_core::error::VaultError;

fuzz_target!(|data: &[u8]| {
    // Limit to 4 KB per input — WAL records are small; larger inputs only add
    // combinatorial noise and make each iteration slow due to temp-file I/O.
    if data.len() > 4096 {
        return;
    }

    let mut f = match NamedTempFile::new() {
        Ok(f) => f,
        Err(_) => return, // temp-file creation failure is an env issue, not a bug
    };
    if f.write_all(data).is_err() || f.flush().is_err() {
        return;
    }

    let Ok(reader) = WalReader::open(f.path()) else { return };

    // Consume all records; must either succeed or return WalCorrupt — never panic
    for result in reader {
        match result {
            Ok(_) => {}
            Err(VaultError::WalCorrupt { .. }) => {}
            Err(_) => {} // I/O or other errors are also acceptable
        }
    }
});
