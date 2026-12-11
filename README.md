# COSMIC Updates Applet

A panel applet for the **COSMIC** desktop (Pop!_OS) that shows how many app and
system updates are pending and lets you check for new ones with a button. It can
be added to the COSMIC panel or dock like any built-in applet.

## Screenshots

| Updates available | Up to date |
|:---:|:---:|
| ![Updates available](assets/update_2026-12-11.png) | ![Up to date](assets/updated_2026-12-11.png) |

## What it does

- **Panel button** shows a badge with the total number of pending updates, a
  ✓ icon when everything is up to date, or a warning icon when a check or install
  fails.
- **Popup** (click the button) lists system packages from **PackageKit** over
  D-Bus and Flatpak apps and runtimes from the per-user and default system
  installations. Additional named Flatpak installations are not checked.
- **"Check for updates"** refreshes PackageKit metadata and queries Flatpak
  remotes. PackageKit may request authorization through the desktop's polkit
  agent. Errors are shown alongside any results that were successfully read.
- **"Install N updates"** applies system updates through PackageKit and Flatpak
  updates through `flatpak update`. It updates only Flatpak installations with
  successfully detected updates. Progress and any errors appear in the popup;
  the applet rechecks both sources after installation.
- **"Open in COSMIC Store"** is still there if you'd rather review updates in
  the full Store UI.
- **Settings** (the ⚙ button in the popup header) shows the applet's own
  version and lets it keep itself up to date:
  - **"Check for new version"** queries the latest [GitHub release](https://github.com/davidboulay/CosmicUpdate/releases)
    and tells you whether a newer version is out. (This is distinct from the
    main popup's **"Check for updates"**, which scans for system & app updates.)
  - **"Automatically update the applet"** — when enabled, a newer release is
    downloaded as a prebuilt binary, installed over the
    running binary, and the applet relaunches into it. The check runs on startup
    and every few hours. The setting is persisted via `cosmic-config`.

The applet also listens for PackageKit's `UpdatesChanged` signal, so when
updates are installed elsewhere (e.g. the COSMIC Store) the badge refreshes
**immediately** rather than waiting for the next periodic re-scan.

On startup the applet reads the cached PackageKit state without a prompt and
queries Flatpak remotes.

## Install

From a checkout, install [just](https://just.systems/), a Rust toolchain, and
the required build dependencies.

On Pop!_OS/Ubuntu, the release workflow uses `libxkbcommon-dev`,
`libwayland-dev`, `libdbus-1-dev`, `libpulse-dev`, `libpipewire-0.3-dev`,
`libinput-dev`, and `pkg-config`. The applet uses PackageKit and the Flatpak
CLI for updates; its self-update check requires `curl`.

Then run:

```sh
just install
```

This builds the current checkout in release mode, installs to `~/.local`, and
attempts to restart the COSMIC panel. It installs:

- binary → `~/.local/bin/cosmic-applet-updates`
- desktop entry → `~/.local/share/applications/com.github.davidboulay.CosmicAppletUpdates.desktop`

To use another prefix, set `PREFIX` before running `just install`. Ensure the
prefix's `bin` directory is in your desktop session's `PATH`.

### Add it to the panel

**Settings → Desktop → Panel** (or **Dock**) **→ Add Applet → Updates**.

If it doesn't show up right away, restart the panel:

```sh
cosmic-panel --replace &
```

…or log out and back in.

## Development

The `justfile` provides commands for common tasks:

```sh
just                # list recipes
just build          # debug build
just run            # run the applet
just check          # formatting, Clippy, and tests
just build-release  # release build
just check-updates  # read update state without installing
```

## Verify the backend without the GUI

```sh
cargo run --example check            # cached PackageKit state; Flatpak remotes queried
cargo run --example check -- refresh # refresh metadata first
```

## Project layout

| File | Purpose |
|------|---------|
| `src/main.rs` | binary entry point |
| `src/lib.rs` | `run()` — launches the applet |
| `src/window.rs` | the applet UI (panel button + popup) |
| `src/backend.rs` | update discovery, in-place install, and the `UpdatesChanged` watch (PackageKit + flatpak) |
| `src/updater.rs` | applet self-update: GitHub release check + download/replace/relaunch |
| `examples/check.rs` | headless backend smoke test |
| `data/*.desktop` | COSMIC applet registration |
| `justfile` | development and local installation commands |

## Notes

- `libcosmic` is pinned to the revision matching the COSMIC release shipped with
  Pop!_OS 24.04 LTS. Bump the `rev` in `Cargo.toml` if you track a newer COSMIC.
- The app ID is `com.github.davidboulay.CosmicAppletUpdates`; the desktop file
  name must match it.
