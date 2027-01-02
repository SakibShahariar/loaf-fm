# Loaf GTK

This is the isolated GTK4/libadwaita frontend track for Loaf. It is intentionally
separate from the existing Qt/QML application while the frontend and backend
boundaries are established.

## Build

GTK 4.10 or newer is required for the inline media widgets. Poppler (`pdfinfo` and `pdftoppm`) enables PDF previews. The shared Loaf Office reader handles DOCX/ODT/RTF, XLSX/ODS and PPTX/ODP directly; LibreOffice (`soffice`) is optional for older binary Office formats and PDF fallback.

On Fedora:

```bash
sudo dnf install gtk4-devel libadwaita-devel poppler-utils libreoffice
cargo run --manifest-path gtk/Cargo.toml
```

On Debian/Ubuntu:

```bash
sudo apt install libgtk-4-dev libadwaita-1-dev poppler-utils libreoffice
cargo run --manifest-path gtk/Cargo.toml
```

## Current scope

The first milestone is a native GTK file-browser shell. It uses the new
`crates/loaf-core` package, which currently exposes the existing production
directory scanner and file classifier from `src/listing.rs`, plus a shared
path-keyed `FileViewState` for sorting, filtering, presentation mode, and
selection. This avoids maintaining a second implementation of file
classification, smart filtering, and natural sorting.

- libadwaita application window and GTK header bar
- GNOME-style places sidebar and native libadwaita application window
- folder navigation, back/forward/up, refresh, editable location entry, and a horizontally scrollable tab strip with new-tab, tab switching (Ctrl+T), and tab closing (Ctrl+W or middle-click, keeping at least one tab open; Ctrl+Shift+PageUp/PageDown reorders the active tab); each tab retains its own folder, back/forward history, selection, search filter, visibility toggles, sort configuration, and grid/list presentation
- background directory scanning so slow folders do not block the GTK event loop; superseded scans are cancelled independently per pane when navigation changes
- directory-first natural sorting and existing Loaf file classification/icons/sizes
- in-folder smart search plus Show Hidden and Show Backups toggles, applied consistently to both presentations
- recursive filename and small-text-content search in either pane, including home-folder scope, persistent saved searches, relevance-ranked results, and type, size, modified-date, case-sensitive, and POSIX-regex criteria
- localized XDG places from `user-dirs.dirs`, GTK bookmarks, Starred folders, and a Trash view with Quick Look, restore, permanent-delete, and confirmed asynchronous empty-trash actions
- asynchronous Properties dialog with path, type, size, timestamps, Unix permissions, owner/group IDs, inode/device details, symlink target, background folder-size calculation, streaming MD5/SHA-256 checksums, and symlink-safe Unix permission editing with recursive apply
- independent second-pane search, filtering only that pane while preserving the primary pane's query and selection
- per-tab second-pane state: switching tabs restores that tab's split visibility, secondary folder, back/forward history, search, hidden/backup visibility, sort direction, and selection; adding, closing, and reordering tabs keeps these snapshots aligned with their tab IDs
- direct copy and move actions between panes, using the opposite pane's current directory as the destination and running transfers off the UI thread; `Ctrl+Shift+C` copies and `Ctrl+Shift+M` moves from whichever pane has focus; large transfers show byte progress and the current item, support pause/resume and cancellation, warn when size measurement is incomplete, and report when an incomplete destination could not be cleaned up
- separate responsive icon-card grid and detailed metadata list with fixed Name/Type/Modified/Size headings; each column heading is clickable to sort, and switching views does not rescan the folder
- image thumbnails in grid cards for common raster formats up to 32 MiB, with themed file icons retained for other types
- Quick Look from the Preview button or Space: inline raster-image and text previews, including common extensionless project files; PDF files use a scrollable paged viewer with asynchronous Poppler rendering, cached pages, zoom, Fit Width, Previous/Next navigation and asynchronous text search with match-page navigation and direct page jumps; EPUB reuses Loaf's chapter-order and metadata engine with chapter navigation, rich text zoom, contained images with per-image zoom/pan, safe external links and inline typography; DOCX/ODT/RTF use Loaf's native reader with page navigation, zoomable embedded images and safe external links, while spreadsheets and presentations render native zoomable sheets/slides (legacy DOC/XLS/PPT use the isolated LibreOffice fallback); archives open as navigable virtual folders, prompt for encrypted-header passwords, remember passwords only in memory for member previews, and offer a Back to Archive action; audio/video play inline with GTK media controls, GIFs loop, and audio tags load asynchronously via `ffprobe`; Markdown uses Loaf's shared parser for headings, rich text, code blocks, tables, lists, quotes, callouts, properties, and images. Code previews highlight comments, strings, numbers, keywords, and type names. Raster image previews are capped at 32 MiB and text previews at 1 MiB, with a clear fallback for unsupported items
- live sorting by name, modification time, size, or type, with ascending/descending direction and first/last/mixed folder placement; sorting reuses in-memory entries rather than rescanning the directory
- path-keyed selection state shared by both renderers; selection survives presentation switches, filtering, sorting changes, and refreshes for paths that still exist
- multi-item selection in both presentations and familiar Ctrl+L, Ctrl+F, Ctrl+H, Ctrl+Shift+H, Ctrl+T, Ctrl+W, Ctrl+PageUp/Ctrl+PageDown, Ctrl+Shift+PageUp/Ctrl+Shift+PageDown, Ctrl+Shift+S, Ctrl+Shift+N (create folder in the focused pane), Ctrl+A, Escape, F5, and Alt+Up shortcuts; F2 renames one selected item, Delete moves the focused pane's selection to Trash, and Space opens Quick Look for the focused pane's selection
- single-click selection and double-click activation in both presentations, with Enter support through GTK row activation
- matching Rename, Copy to…, Move to…, Move to Trash, Open With, Browse Archive, Extract Here, Extract to Folder, and Create Archive context actions from grid cards and list rows; copy, move, and trash operate on the current multi-selection; rename and folder creation run off the GTK thread, and bulk Trash reports item progress and can stop between items
- create empty files and folders from the toolbar (folder creation also has Ctrl+Shift+N); archive browsing as virtual folders with nested navigation, password prompts, and member opening, archive creation for ZIP, encrypted ZIP, 7-Zip, and tar variants, plus staged/cancellable extraction with password prompts; batch rename selected items with find/replace, regular expressions, numbered patterns, case conversion, and a live collision-checked preview; open files with the desktop's default application or choose an alternative from Open With, optionally setting it as the default
- pane-aware Copy/Cut/Paste with Ctrl+C/Ctrl+X/Ctrl+V, collision-safe batch naming, cross-pane destinations, freedesktop `text/uri-list` plus GNOME `x-special/gnome-copied-files` clipboard export/import, cut-state visuals, and Copy Path context actions
- multi-selection drag sources from both list and grid, plus copy-only file drops onto folder rows/cards and the current-folder background in either pane; move/link drag actions and conflict prompts remain
- persistent per-item, file-type, and computer icons: installed-theme icons, custom images, and the bundled Phosphor catalogue (1,518 glyphs) with regular/bold/fill/duotone/light/thin weights and per-icon color; Phosphor glyphs render in list/grid views and the File System sidebar entry
- shared 50–800% icon/grid zoom across both panes and tabs
- XDG New from Template menus in both panes, including nested template directories, and Nautilus-compatible executable Scripts menus using the expected selected-file environment variables
- user bookmarks can be added from the current-folder toolbar action and removed from each bookmark's sidebar context menu
- asynchronous sibling symbolic-link creation and item duplication from list/grid context menus
- copy/move/trash operations run off the UI thread; copy and move reuse Loaf's existing filesystem transfer engine, including its partial-copy cleanup and cross-device move safety

This remains an incremental port, not feature parity yet. The Qt application is
the behavioral and visual reference. See [PARITY.md](PARITY.md) for the full
Qt-to-GTK feature ledger and release acceptance criteria. Current gaps include
saved searches, full properties tabs, operation history and
undo/redo, archives, drag-and-drop, persistent view preferences, complete
Quick Look media/document support, device/network/cloud integrations, all
settings pages, and the advanced editor.
Quick Look currently supports raster images, text/code, rendered Markdown, zoomable raster image previews and paged PDFs with zoom controls, native Office documents with page zoom, spreadsheets with row/column headers and zoom, and presentations with zoomable slide canvases (with LibreOffice fallback for legacy formats), EPUB chapter navigation with text zoom, archive browsing with member previews, and GTK audio/video/GIF playback with GIO MIME sniffing. EPUB and office conversion require optional local capabilities only where documented; see [PARITY.md](PARITY.md) for the remaining Qt comparison gaps.

The core crate will continue to absorb UI-independent services so both frontends
can converge on the same tested behavior without changing the Qt frontend.
