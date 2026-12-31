# Loaf GTK

This is the isolated GTK4/libadwaita frontend track for Loaf. It is intentionally
separate from the existing Qt/QML application while the frontend and backend
boundaries are established.

## Build

On Fedora:

```bash
sudo dnf install gtk4-devel libadwaita-devel
cargo run --manifest-path gtk/Cargo.toml
```

On Debian/Ubuntu:

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev
cargo run --manifest-path gtk/Cargo.toml
```

## Current scope

The first milestone is a native GTK file-browser shell. It already reuses the existing\n\`src/listing.rs\` scanner and file classifier rather than duplicating basic filesystem\nclassification in the new frontend:

- libadwaita application window and GTK header bar
- places sidebar
- folder navigation, back/forward/up, refresh, and location entry
- directory listing with folders sorted before files
- open files with the desktop's default application

This is a UI prototype, not feature parity. It currently uses the standard
library for directory enumeration and does not yet call Loaf's Rust backend.
The next architectural milestone is extracting UI-independent application
services from the Qt-specific `cxx-qt` bridge so both frontends can share
file operations, metadata, devices, and other capabilities without linking Qt.
