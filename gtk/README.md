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
- GNOME-style places sidebar and native libadwaita application window
- folder navigation, back/forward/up, refresh, and editable location entry
- background directory scanning so slow folders do not block the GTK event loop
- directory-first natural sorting and existing Loaf file classification/icons/sizes
- in-folder search and a Show Hidden toggle
- multi-row selection and familiar Ctrl+L, Ctrl+F, Ctrl+H, Ctrl+A, Escape, F5, and Alt+Up shortcuts
- single-click selection and double-click activation, with Enter support through GTK's row activation
- open files with the desktop's default application
- Rename, Copy to…, Move to…, and Move to Trash context actions
- copy/move operations run off the UI thread and reuse Loaf's existing filesystem transfer engine

This remains an incremental port, not feature parity yet. The Qt application is
the behavioral reference: grid/list views, richer sorting and grouping, persistent
view preferences, drag selection, tabs/split panes, previews, device workflows,
settings, and the advanced editor still need dedicated GTK implementations.
The core crate will continue to absorb UI-independent services so both frontends
can converge on the same tested behavior without changing the Qt frontend.
