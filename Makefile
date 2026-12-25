# Installs for the current user by default. For everyone:
#   make build && sudo make install PREFIX=/usr/local
CARGO  ?= cargo
PREFIX ?= $(HOME)/.local
BIN    := target/release/wincom
ARGS   ?=
BINDIR  := $(DESTDIR)$(PREFIX)/bin
APPDIR  := $(DESTDIR)$(PREFIX)/share/applications
HICOLOR := $(DESTDIR)$(PREFIX)/share/icons/hicolor
CONFIG_DIR := $(HOME)/.config/wincom
AUTOSTART := $(HOME)/.config/autostart/wincom.desktop

# Under sudo, HOME is root's: the default PREFIX would install into /root/.local.
define not_root_home
	@if [ "$$(id -u)" = 0 ] && [ "$(origin PREFIX)" = file ]; then \
		echo "as root, give PREFIX: sudo make $@ PREFIX=/usr/local (or run make $@ without sudo)"; exit 1; fi
endef

# Builds first, but never as root: that would leave root-owned files in target/.
define build_unless_root
	@if [ "$$(id -u)" != 0 ]; then $(MAKE) --no-print-directory build; \
	elif [ ! -x $(BIN) ]; then echo "$(BIN) not found: run 'make build' first, without sudo"; exit 1; fi
endef

# Tells the desktop about the change. Skipped for staged installs. An icon cache
# is only updated if there is one: a new one would hide icons added later.
define refresh
	@if [ -z "$(DESTDIR)" ]; then \
		update-desktop-database -q "$(APPDIR)" 2>/dev/null; \
		if [ -f "$(HICOLOR)/icon-theme.cache" ]; then gtk-update-icon-cache -qtf "$(HICOLOR)"; fi; \
		touch "$(HICOLOR)" 2>/dev/null; \
	fi; true
endef

.DEFAULT_GOAL := help
.PHONY: help build debug run run-debug test test-fat check fmt lint clean install uninstall validate reset-config

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN{FS=":.*?## "}{printf "  %-14s %s\n",$$1,$$2}'

build: ## Optimized release build
	$(CARGO) build --release --locked

debug: ## Debug build
	$(CARGO) build

run: ## Build and start (make run ARGS="--left /tmp")
	$(CARGO) run --release -p wincom -- $(ARGS)

run-debug: ## Build (debug) and run
	$(CARGO) run -p wincom -- $(ARGS)

test: ## Run all tests
	$(CARGO) test --workspace --locked

test-fat: ## Tests on loop-mounted FAT and exFAT images (needs sudo, dosfstools, exfatprogs)
	@set -e; T=$$(mktemp -d); \
	truncate -s 64M $$T/fat.img $$T/exfat.img; \
	mkfs.vfat -n WCFAT $$T/fat.img >/dev/null; mkfs.exfat -L WCEXFAT $$T/exfat.img >/dev/null; \
	mkdir -p $$T/fat $$T/exfat; \
	trap 'sudo umount $$T/fat $$T/exfat 2>/dev/null; rm -rf $$T' EXIT; \
	sudo mount -o loop,uid=$$(id -u),gid=$$(id -g) $$T/fat.img $$T/fat; \
	sudo mount -t exfat -o loop,uid=$$(id -u),gid=$$(id -g) $$T/exfat.img $$T/exfat; \
	WINCOM_TEST_FAT=$$T/fat WINCOM_TEST_EXFAT=$$T/exfat $(CARGO) test -p wincom-core --test fat -- --nocapture

lint: ## Check formatting and common mistakes
	$(CARGO) fmt --all --check
	$(CARGO) clippy --workspace --all-targets --locked -- -D warnings

fmt: ## Format the code
	$(CARGO) fmt --all

check: lint test ## What CI runs: do this before a push

clean: ## Remove build artifacts (target/ and dist/)
	$(CARGO) clean
	rm -rf dist

install: ## Build and install the app, menu entry and icon
	$(not_root_home)
	$(build_unless_root)
	install -Dm755 $(BIN) "$(BINDIR)/wincom"
	install -Dm644 data/wincom.desktop "$(APPDIR)/wincom.desktop"
	sed -i 's|@BIN@|$(PREFIX)/bin/wincom|' "$(APPDIR)/wincom.desktop"
	install -Dm644 data/wincom.svg "$(HICOLOR)/scalable/apps/wincom.svg"
	$(refresh)

uninstall: ## Remove what install added, and the login autostart entry
	$(not_root_home)
	rm -f "$(BINDIR)/wincom" "$(APPDIR)/wincom.desktop" "$(HICOLOR)/scalable/apps/wincom.svg"
	@if [ -z "$(DESTDIR)" ]; then rm -f "$(AUTOSTART)"; fi
	$(refresh)

validate: ## Check data/wincom.desktop with desktop-file-validate
	desktop-file-validate data/wincom.desktop

reset-config: ## Delete the config folder (asks first)
	@printf 'Delete %s? [y/N] ' "$(CONFIG_DIR)"; read a; [ "$$a" = y ] && rm -rf "$(CONFIG_DIR)" && echo removed || echo aborted
