# HMPS TRPL API — build helpers
#
#   make build   → optimized, fully static release binary (musl)
#   make run     → cargo run (dev build)
#
# The static build uses the x86_64-unknown-linux-musl target so the resulting
# binary is self-contained (no glibc/rpath needed) and portable.

BIN_NAME    := api-hmps
MUSL_TARGET := x86_64-unknown-linux-musl
STATIC_BIN  := target/$(MUSL_TARGET)/release/$(BIN_NAME)

export RUSTUP_TOOLCHAIN := stable

.DEFAULT_GOAL := build
.PHONY: build static run strip clean check fmt help

## build: fully static release binary (alias for `static`)
build: static

## static: compile an optimized, statically linked release binary (musl)
#
# `ring` (pulled in by rustls) compiles C/asm and therefore needs a musl C
# cross-compiler. Rather than requiring `x86_64-linux-musl-gcc`, we use zig as
# that compiler via `cargo-zigbuild` — which "just works" and is available from
# nixpkgs. Resolution order:
#   1. cargo-zigbuild already on PATH  → use it directly
#   2. else nix available              → pull cargo-zigbuild+zig via nix-shell
#   3. else                            → plain cargo (needs x86_64-linux-musl-gcc)
static:
	@rustup target add $(MUSL_TARGET) >/dev/null 2>&1 || true
	@if command -v cargo-zigbuild >/dev/null 2>&1; then \
		echo "→ cargo-zigbuild (zig as musl C cross-compiler)"; \
		cargo zigbuild --release --target $(MUSL_TARGET); \
	elif command -v nix-shell >/dev/null 2>&1; then \
		echo "→ cargo-zigbuild via nix-shell (zig as musl C cross-compiler)"; \
		nix-shell -p cargo-zigbuild zig --run 'cargo zigbuild --release --target $(MUSL_TARGET)'; \
	else \
		echo "→ plain cargo (requires x86_64-linux-musl-gcc on PATH)"; \
		cargo build --release --target $(MUSL_TARGET); \
	fi
	@echo ""
	@echo "Static binary → $(STATIC_BIN)"
	@file $(STATIC_BIN)

## run: run the API with a dev build (cargo run)
run:
	RUST_LOG="warn,serenity=info" cargo run

## strip: build the static binary and strip its symbols (smaller file)
strip: static
	strip $(STATIC_BIN)
	@echo "Stripped → $(STATIC_BIN)"
	@ls -lh $(STATIC_BIN) | awk '{print "size:", $$5}'

## check: type-check without producing a binary
check:
	cargo check

## fmt: format the source tree
fmt:
	cargo fmt

## clean: remove all build artifacts
clean:
	cargo clean

## help: list available targets
help:
	@grep -E '^## ' $(MAKEFILE_LIST) | sed 's/^## /  /'
