.PHONY: build test bench crash-test cli clean

build:
	cargo build --release

test:
	cargo test

bench:
	cargo bench -- --output-format bencher 2>&1 | tee bench_results.txt

crash-test:
	cargo test test_crash_recovery -- --nocapture

cli:
	cargo run -p vaultdb-cli -- --path ./demo-db

clean:
	cargo clean
	rm -rf demo-db bench_results.txt
