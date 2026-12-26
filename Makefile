# IX-Lang v1.5.0 — сборка компилятора и примеров (Linux / macOS).
# Компилятор написан на чистом Rust: внешних зависимостей нет.

CARGO   ?= cargo
IXC     := bin/ixc
EXDIR   := examples
DEMO    := demos/ix_engine_v15

.PHONY: all build version examples demo test clean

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
		/tmp/$$(basename $$f .ix).bin > /dev/null || true; \
	done

demo: build
	$(IXC) $(DEMO)/main.ix -o /tmp/grom15 && cd $(DEMO) && /tmp/grom15

test: build
	python3 tests/run_tests.py

clean:
	$(CARGO) clean
	rm -rf bin
