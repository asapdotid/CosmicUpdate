export BIN := "cosmic-applet-updates"
export APP_ID := "com.github.davidboulay.CosmicAppletUpdates"
export TARGET_DIR := "target"

# List development and installation commands.
default:
    @just --list

# Build the applet in debug mode.
build:
    cargo build --locked

# Run the applet from the checkout.
run:
    cargo run --locked

# Check formatting, lint, and run tests.
check:
    cargo fmt --all -- --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked --all-targets

# Read the current update state without installing updates.
check-updates:
    cargo run --locked --example check

# Build a release binary from this checkout.
build-release:
    cargo build --locked --release --target-dir "$TARGET_DIR"

# Install the checkout to PREFIX (default: ~/.local).
install: build-release
    install -Dm755 "$TARGET_DIR/release/$BIN" "${PREFIX:-$HOME/.local}/bin/$BIN"
    install -Dm644 "data/$APP_ID.desktop" "${PREFIX:-$HOME/.local}/share/applications/$APP_ID.desktop"
    if command -v update-desktop-database >/dev/null 2>&1; then update-desktop-database "${PREFIX:-$HOME/.local}/share/applications"; fi
    cosmic-panel --replace &

# Remove installed files from PREFIX (default: ~/.local); keep user settings.
uninstall:
    rm -f -- "${PREFIX:-$HOME/.local}/bin/$BIN" "${PREFIX:-$HOME/.local}/share/applications/$APP_ID.desktop"
    if [ -d "${PREFIX:-$HOME/.local}/share/applications" ] && command -v update-desktop-database >/dev/null 2>&1; then update-desktop-database "${PREFIX:-$HOME/.local}/share/applications"; fi
