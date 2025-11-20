use std::path::PathBuf;
use std::time::Instant;

use clap::Parser;
use rustyline::DefaultEditor;
use vaultdb_core::VaultDB;

/// VaultDB — embedded key-value engine CLI
#[derive(Parser, Debug)]
#[command(name = "vaultdb-cli", version = "0.1.0", about = "VaultDB interactive REPL")]
struct Args {
    /// Path to the database directory
    #[arg(short, long, default_value = "./vaultdb-data")]
    path: PathBuf,
}

fn main() {
    let args = Args::parse();

    println!("VaultDB v0.1.0 — embedded key-value engine");
    println!("Opening database at: {}", args.path.display());

    let db = match VaultDB::open(&args.path) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("Error opening database: {e}");
            std::process::exit(1);
        }
    };

    println!("Type 'help' for commands.\n");

    let mut rl = DefaultEditor::new().expect("failed to create readline editor");

    loop {
        let readline = rl.readline("vaultdb> ");
        match readline {
            Ok(line) => {
                let _ = rl.add_history_entry(&line);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !handle_command(&db, trimmed) {
                    break;
                }
            }
            Err(rustyline::error::ReadlineError::Interrupted) => {
                println!("^C");
                break;
            }
            Err(rustyline::error::ReadlineError::Eof) => {
                println!("Bye!");
                break;
            }
            Err(e) => {
                eprintln!("Error: {e}");
                break;
            }
        }
    }
}

/// Handle a single REPL command. Returns false to exit.
fn handle_command(db: &VaultDB, line: &str) -> bool {
    let parts: Vec<&str> = line.splitn(4, ' ').collect();
    let cmd = parts[0].to_lowercase();

    match cmd.as_str() {
        "help" => {
            println!("Commands:");
            println!("  put <key> <value>       Write a key-value pair");
            println!("  get <key>               Read a value");
            println!("  delete <key>            Delete a key");
            println!("  scan <start> <end>      Scan keys in [start, end)");
            println!("  checkpoint              Flush WAL and pages to disk");
            println!("  bench --writes <n>      Run sequential write benchmark");
            println!("  exit / quit             Exit the REPL");
        }

        "put" => {
            if parts.len() < 3 {
                println!("Usage: put <key> <value>");
                return true;
            }
            let key = parts[1].as_bytes();
            let value = parts[2..].join(" ");
            match db.put(key, value.as_bytes()) {
                Ok(()) => println!("OK (seq={})", db.current_seq()),
                Err(e) => println!("Error: {e}"),
            }
        }

        "get" => {
            if parts.len() < 2 {
                println!("Usage: get <key>");
                return true;
            }
            match db.get(parts[1].as_bytes()) {
                Ok(Some(v)) => println!("{}", String::from_utf8_lossy(&v)),
                Ok(None) => println!("(nil)"),
                Err(e) => println!("Error: {e}"),
            }
        }

        "delete" => {
            if parts.len() < 2 {
                println!("Usage: delete <key>");
                return true;
            }
            match db.delete(parts[1].as_bytes()) {
                Ok(()) => println!("OK (seq={})", db.current_seq()),
                Err(e) => println!("Error: {e}"),
            }
        }

        "scan" => {
            if parts.len() < 3 {
                println!("Usage: scan <start> <end>");
                return true;
            }
            let start = parts[1].as_bytes();
            let end = parts[2].as_bytes();
            match db.begin_read() {
                Ok(txn) => {
                    match txn.scan(start, end) {
                        Ok(iter) => {
                            let mut count = 0;
                            for item in iter {
                                match item {
                                    Ok((k, v)) => {
                                        println!(
                                            "{} -> {}",
                                            String::from_utf8_lossy(&k),
                                            String::from_utf8_lossy(&v)
                                        );
                                        count += 1;
                                    }
                                    Err(e) => println!("Error: {e}"),
                                }
                            }
                            println!("({count} results)");
                        }
                        Err(e) => println!("Error: {e}"),
                    }
                }
                Err(e) => println!("Error: {e}"),
            }
        }

        "checkpoint" => {
            match db.checkpoint() {
                Ok(()) => println!("Checkpoint complete. WAL flushed, pages synced."),
                Err(e) => println!("Error: {e}"),
            }
        }

        "bench" => {
            // Parse --writes N
            let mut writes = 10_000u64;
            let mut i = 1;
            while i < parts.len() {
                if parts[i] == "--writes" && i + 1 < parts.len() {
                    writes = parts[i + 1].parse().unwrap_or(10_000);
                    i += 2;
                } else {
                    i += 1;
                }
            }

            println!("Running {writes} sequential writes...");
            let start = Instant::now();
            for j in 0u64..writes {
                let key = j.to_le_bytes();
                if let Err(e) = db.put(&key, b"bench-value-padding") {
                    println!("Error at write {j}: {e}");
                    return true;
                }
            }
            let elapsed = start.elapsed();
            let ms = elapsed.as_millis();
            let ops_per_sec = if ms > 0 { writes * 1000 / ms as u64 } else { writes };
            println!("Done in {ms}ms — {ops_per_sec} writes/sec");
        }

        "exit" | "quit" | "q" => {
            println!("Bye!");
            return false;
        }

        _ => {
            println!("Unknown command: '{}'. Type 'help' for commands.", parts[0]);
        }
    }

    true
}
