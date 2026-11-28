.PHONY: setup dev build build-ui typecheck test clippy package-macos package-windows package-linux package-all

setup:
	npm --prefix ui install

dev:
	./ui/node_modules/.bin/tauri dev

build:
	./ui/node_modules/.bin/tauri build

package-macos:
	./packaging/scripts/package-macos.sh

package-windows:
	./packaging/scripts/package-windows.sh

package-linux:
	./packaging/scripts/package-linux.sh

package-all: package-macos package-windows package-linux

build-ui:
	npm --prefix ui run build

typecheck:
	npm --prefix ui run typecheck

test:
	cargo test --workspace --locked

clippy:
	cargo clippy --workspace --all-targets --locked -- -D warnings
