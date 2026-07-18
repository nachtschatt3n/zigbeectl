CARGO ?= cargo

.PHONY: build test fmt lint deb arch

build:
	$(CARGO) build --release

test:
	$(CARGO) test --all-targets

fmt:
	$(CARGO) fmt

lint:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --all-targets --all-features -- -W clippy::all

# Build a Debian package (requires cargo-deb)
deb:
	$(CARGO) deb

# Build an Arch package using the provided PKGBUILD
arch: build
	cd packaging/arch && makepkg -sf
