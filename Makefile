.PHONY: check audit

check:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	cargo build --locked

audit:
	cargo deny --locked check
