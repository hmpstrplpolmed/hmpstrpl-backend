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

.DEFAULT_GOAL := build
.PHONY: build static run strip clean check fmt help

## build: fully static release binary (alias for `static`)
build: static

## static: compile an optimized, statically linked release binary (musl)
static:
	@rustup target add $(MUSL_TARGET) >/dev/null 2>&1 || true
	cargo build --release --target $(MUSL_TARGET)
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
