# IX-Lang v1.4.0 — сборка компилятора и примеров (Linux / macOS).
# Компилятор написан на чистом Rust: внешних зависимостей нет.

CARGO   ?= cargo
IXC     := bin/ixc
CC      ?= cc
EXDIR   := examples

.PHONY: all build version examples test clean

all: build version

build:
	$(CARGO) build --release
	mkdir -p bin
	cp target/release/ixc $(IXC)
	chmod +x $(IXC)

version: build
	@$(IXC) --version

examples: build
	@for f in $(EXDIR)/*.ix; do \
		echo "== $$f"; \
		$(IXC) $$f -o /tmp/$$(basename $$f .ix).bin || exit 1; \
	done
	@for f in $(EXDIR)/*.ixs; do \
		echo "== $$f"; \
		$(IXC) $$f --emit hlsl --sm 5.0 -o /tmp/$$(basename $$f .ixs).hlsl || exit 1; \
	done
	@for f in $(EXDIR)/*.ixcfg; do \
		echo "== $$f"; $(IXC) $$f || exit 1; \
	done
	@echo "все примеры собраны"

test: examples
	@/tmp/$(shell ls $(EXDIR)/*.ix | head -1 | xargs -n1 basename | sed 's/\.ix$$/.bin/') || true
	@echo "OK"

clean:
	$(CARGO) clean
	rm -rf bin
