CARGO ?= cargo
BIN   := target/release/wincom
PREFIX ?= $(HOME)/.local
APPDIR ?= /Applications
ifeq ($(shell uname -s),Darwin)
CONFIG_DIR := $(HOME)/Library/Application Support/wincom
AUTOSTART := $(HOME)/Library/LaunchAgents/com.wincom.plist
else
CONFIG_DIR := $(HOME)/.config/wincom
AUTOSTART := $(HOME)/.config/autostart/wincom.desktop
endif

.DEFAULT_GOAL := help
.PHONY: help build debug run run-debug test test-fat check fmt lint packages clean distclean install uninstall mac-app mac-install uninstall-mac validate reset-config

help: ## Show this help
	@grep -E '^[a-zA-Z_-]+:.*?## ' $(MAKEFILE_LIST) | awk 'BEGIN{FS=":.*?## "}{printf "  %-14s %s\n",$$1,$$2}'

build: ## Optimized release build
	$(CARGO) build --release

debug: ## Debug build
	$(CARGO) build

run: ## Build (release) and run
	$(CARGO) run --release -p wincom

run-debug: ## Build (debug) and run
	$(CARGO) run -p wincom

test: ## Run all tests
	$(CARGO) test --workspace

test-fat: ## Tests on loop-mounted FAT and exFAT images (needs sudo, dosfstools, exfatprogs)
	@set -e; T=$$(mktemp -d); \
	truncate -s 64M $$T/fat.img $$T/exfat.img; \
	mkfs.vfat -n WCFAT $$T/fat.img >/dev/null; mkfs.exfat -L WCEXFAT $$T/exfat.img >/dev/null; \
	mkdir -p $$T/fat $$T/exfat; \
	trap 'sudo umount $$T/fat $$T/exfat 2>/dev/null; rm -rf $$T' EXIT; \
	sudo mount -o loop,uid=$$(id -u),gid=$$(id -g) $$T/fat.img $$T/fat; \
	sudo mount -t exfat -o loop,uid=$$(id -u),gid=$$(id -g) $$T/exfat.img $$T/exfat; \
	WINCOM_TEST_FAT=$$T/fat WINCOM_TEST_EXFAT=$$T/exfat $(CARGO) test -p wincom-core --test fat -- --nocapture

check: ## Fast compile check (no codegen)
	$(CARGO) check --workspace --all-targets

fmt: ## Format the code
	$(CARGO) fmt --all

lint: ## Clippy with warnings as errors
	$(CARGO) clippy --workspace --all-targets -- -D warnings

packages: ## List newer versions of dependencies (changes nothing)
	@CARGO="$(CARGO)" sh scripts/packages.sh .

clean: ## Remove build artifacts (target/ and dist/)
	$(CARGO) clean
	rm -rf dist

distclean: clean ## clean + remove Cargo.lock
	rm -f Cargo.lock

install: build ## Install binary, desktop entry and icon to $(PREFIX) (default ~/.local)
	install -Dm755 $(BIN) $(DESTDIR)$(PREFIX)/bin/wincom
	mkdir -p $(DESTDIR)$(PREFIX)/share/applications
	sed 's|@BIN@|$(PREFIX)/bin/wincom|' data/wincom.desktop > $(DESTDIR)$(PREFIX)/share/applications/wincom.desktop
	install -Dm644 data/wincom.svg $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/wincom.svg
	@if [ -z "$(DESTDIR)" ]; then \
	  update-desktop-database $(PREFIX)/share/applications 2>/dev/null || true; \
	  gtk-update-icon-cache -q -t -f $(PREFIX)/share/icons/hicolor 2>/dev/null || true; \
	fi
	@echo "installed to $(PREFIX); make sure $(PREFIX)/bin is in your PATH"

uninstall: ## Remove what install put in $(PREFIX), and the login autostart entry
	rm -f $(DESTDIR)$(PREFIX)/bin/wincom $(DESTDIR)$(PREFIX)/share/applications/wincom.desktop \
	  $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/wincom.svg
	@if [ -z "$(DESTDIR)" ]; then rm -f "$(AUTOSTART)"; update-desktop-database $(PREFIX)/share/applications 2>/dev/null || true; fi

mac-app: build ## Build a macOS .app bundle into dist/wincom.app
	./packaging/macos/make-app.sh $(BIN) dist/wincom.app

mac-install: mac-app ## Install wincom.app to $(APPDIR) (macOS)
	rm -rf "$(APPDIR)/wincom.app"
	cp -R dist/wincom.app "$(APPDIR)/wincom.app"
	@echo "installed to $(APPDIR)/wincom.app"

uninstall-mac: ## Remove wincom.app from $(APPDIR) and the login LaunchAgent (macOS)
	rm -rf "$(APPDIR)/wincom.app" "$(AUTOSTART)"

validate: ## Check data/wincom.desktop with desktop-file-validate
	desktop-file-validate data/wincom.desktop

reset-config: ## Delete the config folder (asks first)
	@printf 'Delete %s? [y/N] ' "$(CONFIG_DIR)"; read a; [ "$$a" = y ] && rm -rf "$(CONFIG_DIR)" && echo removed || echo aborted
