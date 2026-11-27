.PHONY: setup dev build build-ui typecheck test clippy

setup:
	npm --prefix ui install

dev:
	./ui/node_modules/.bin/tauri dev

build:
	./ui/node_modules/.bin/tauri build

build-ui:
	npm --prefix ui run build

typecheck:
	npm --prefix ui run typecheck

test:
	cargo test --workspace --locked

clippy:
	cargo clippy --workspace --all-targets --locked -- -D warnings
