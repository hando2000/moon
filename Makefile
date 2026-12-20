SHELL := /bin/sh
UNAME_S := $(shell uname -s)

REPO_DIR := $(CURDIR)
MOON_BIN := $(REPO_DIR)/target/debug/moon
CLI_TARGET := $(REPO_DIR)/target/debug/cli
CLI_BIN ?= $(HOME)/.local/bin/moon

ifeq ($(UNAME_S),Darwin)
CARGO_FEATURES ?= gpui_platform/runtime_shaders
else
CARGO_FEATURES ?=
endif
FEATURES_FLAG := $(if $(strip $(CARGO_FEATURES)),--features $(CARGO_FEATURES),)

PROFILE ?= standard
DATA_DIR ?=
PROJECT ?=
ARGS ?=
CARD ?=
RUN_FLAGS = --profile $(PROFILE) $(if $(strip $(DATA_DIR)),--user-data-dir "$(DATA_DIR)",) $(ARGS) $(if $(strip $(PROJECT)),"$(PROJECT)",)

.DEFAULT_GOAL := help
.PHONY: help build run run-minimal run-creator install-cli uninstall-cli bundle-mac bundle-mac-install check test plugin-lints visual perf

help:
	@printf '%s\n' \
	  'Moon IDE Makefile targets:' \
	  '  make build               Build debug moon desktop and cli binaries' \
	  '  make run                 Build (if needed) and start Moon (PROFILE=$(PROFILE))' \
	  '  make run-minimal         Start Moon with minimal profile' \
	  '  make run-creator         Start Moon with creator profile' \
	  '  make install-cli         Build and install wrapper script to $(CLI_BIN)' \
	  '  make uninstall-cli       Remove wrapper script at $(CLI_BIN)' \
	  '  make bundle-mac          Build debug macOS .app bundle and open it' \
	  '  make bundle-mac-install  Build debug macOS .app bundle, install to /Applications, and open it' \
	  '  make check               Run check-rings, fmt check, and workspace cargo check' \
	  '  make test                Run core, cli, bootstrap, and 7-crate unit/GPUI test suites' \
	  '  make plugin-lints        Run cargo xtask plugin-lints' \
	  '  make visual [CARD=Name]  Run visual golden tests (macOS only), all cards or one card' \
	  '  make perf                Check the phase 7 speed budgets in an optimized build' \
	  '' \
	  'Examples:' \
	  '  make run PROJECT=.' \
	  '  make run PROFILE=minimal DATA_DIR=/tmp/moon-min' \
	  '  make install-cli && moon .' \
	  '  make visual CARD=Button' \
	  '  UPDATE_BASELINES=1 make visual CARD=Button'

build:
	CARGO_INCREMENTAL=0 cargo build --locked -p moon --bin moon -p cli --bin cli $(FEATURES_FLAG)

run: build
	"$(MOON_BIN)" $(RUN_FLAGS)

run-minimal:
	$(MAKE) run PROFILE=minimal

run-creator:
	$(MAKE) run PROFILE=creator

install-cli: build
	mkdir -p "$(dir $(CLI_BIN))"
	printf '%s\n' \
	  '#!/bin/sh' \
	  'exec "$(CLI_TARGET)" --zed "$(MOON_BIN)" "$$@"' > "$(CLI_BIN)"
	chmod +x "$(CLI_BIN)"
	@printf 'Installed Moon CLI wrapper at %s\n' "$(CLI_BIN)"
	@case ":$$PATH:" in *":$(patsubst %/,%,$(dir $(CLI_BIN))):"*) ;; *) printf 'Add to PATH: export PATH="%s:$$PATH"\n' "$(patsubst %/,%,$(dir $(CLI_BIN)))" ;; esac

uninstall-cli:
	rm -f "$(CLI_BIN)"
	@printf 'Removed %s\n' "$(CLI_BIN)"

bundle-mac:
	./script/bundle-mac -d -l -o

bundle-mac-install:
	./script/bundle-mac -d -l -i -o

check:
	cargo xtask check-rings
	cargo fmt --all -- --check
	CARGO_INCREMENTAL=0 cargo check --workspace --locked $(FEATURES_FLAG)

test:
	CARGO_INCREMENTAL=0 cargo test --locked -p moon_kernel -p paths -p release_channel -p theme_settings -p ui_text --lib
	CARGO_INCREMENTAL=0 cargo test --locked -p cli --bin cli
	CARGO_INCREMENTAL=0 cargo test --locked -p moon --bin moon $(FEATURES_FLAG) bootstrap::tests
	CARGO_INCREMENTAL=0 cargo test --locked -p auto_update -p title_bar -p settings_ui -p remote_connection --features remote_connection/test-support -p extensions_ui -p workspace -p agent_chat -p plugin_agent_native_dsh --lib --no-fail-fast

plugin-lints:
	CARGO_INCREMENTAL=0 cargo xtask plugin-lints

# Budgets hold only with optimizations on; debug test runs just print the timings.
perf:
	CARGO_INCREMENTAL=0 cargo test --locked --profile release-fast -p project_panel --lib test_opening_panel_on_50k_files_stays_within_budget -- --nocapture
	CARGO_INCREMENTAL=0 cargo test --locked --profile release-fast -p workspace --lib test_tab_underline_slide_stays_within_a_120hz_frame -- --nocapture
	CARGO_INCREMENTAL=0 cargo test --locked --profile release-fast -p search --lib test_first_search_result_on_50k_files_stays_within_budget -- --nocapture

visual:
ifeq ($(UNAME_S),Darwin)
	VISUAL_CARD="$(CARD)" cargo run --locked -p moon --bin moon_visual_test_runner --features visual-tests
else
	@printf '%s\n' 'make visual: the visual test runner only works on macOS (it needs the Metal renderer).' >&2
	@exit 1
endif
