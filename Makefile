PREFIX ?= $(HOME)/.local

.PHONY: all layer rust test install clean

all: layer rust

layer:
	$(MAKE) -C layer

rust:
	cargo build --release

test: layer
	cargo test

install: all
	install -Dm755 target/release/bifrost $(PREFIX)/bin/bifrost
	install -Dm755 target/release/bifrostd $(PREFIX)/bin/bifrostd
	$(PREFIX)/bin/bifrost install --layer-so layer/libVkLayer_bifrost_preempt.so --systemd

clean:
	$(MAKE) -C layer clean
	cargo clean
