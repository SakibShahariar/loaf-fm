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

The first milestone is a native GTK file-browser shell. It uses the new
`crates/loaf-core` package, which currently exposes the existing production
directory scanner and file classifier from `src/listing.rs`. This avoids
maintaining a second implementation of file classification and natural sorting.

- libadwaita application window and GTK header bar
- places sidebar
- folder navigation, back/forward/up, refresh, and location entry
- directory listing with folders sorted before files
- existing Loaf file classification, system icon names, and file sizes
- open files with the desktop's default application
- right-click context action to move items to the freedesktop Trash using Loaf's existing service

This is an early UI milestone, not feature parity. The core crate is deliberately
small: it also exposes the existing file-operation service, and will gain more
UI-independent services incrementally. The next steps are to wire safe file
operations into GTK, move the remaining reusable services behind the core crate,
and remove Qt-specific dependencies from those shared services. Device handling,
previews, settings, and the advanced editor remain future porting work.
