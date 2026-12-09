.PHONY: all setup test clippy selftest selftest-hw build install ci

all: ci

setup:
	./scripts/setup-and-test.sh --setup-driver

test:
	cargo test --workspace

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

selftest:
	cargo run -p openport2-cli -- selftest --offline

selftest-hw:
	cargo run -p openport2-cli -- selftest --hardware

build:
	cargo build --release -p openport2-cli

install:
	./scripts/setup-and-test.sh

ci: clippy test selftest
