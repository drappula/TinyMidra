# NeoMidra developer commands. Recipes are thin cargo wrappers so the
# raw cargo forms stay discoverable in Cargo.toml / CI.

default:
	@just --list

# Full gate: format check + clippy + license headers + tests.
check: fmt-check lint headers test

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

# Warn-only until the pre-existing clippy/unsafe backlog is burned down;
# CI runs the same command.
lint:
	cargo clippy --workspace --all-targets --locked

headers:
	powershell -NoProfile -File scripts/check-license-headers.ps1

test:
	cargo test --workspace --locked

run:
	cargo run -p neomidra

build-release:
	cargo build --release --locked -p neomidra
