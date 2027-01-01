# GTK4 port — Qt parity ledger

The Qt frontend on `main` is the behavioral and visual reference. The GTK frontend is not considered complete merely because it builds or has a usable file browser. Every user-visible workflow must be implemented and compared against Qt before this port can be called 1:1.

This ledger is intentionally conservative: **Partial** means that a basic path exists but important Qt behavior, options, edge cases, or visual details are still missing. **Not started** means there is no equivalent GTK workflow yet.

## File navigation and browsing

| Qt area | GTK status | Remaining parity work |
|---|---|---|
| `qml/FilePane.qml`, `src/pane.rs` | Partial | Shared 50–800% zoom across panes/tabs and grid/list exist; match all view modes, density/zoom semantics, grouping, headers, selection semantics, navigation history, path completion, and per-folder view preferences. |
| Tabs and split panes in `qml/main.qml` | Partial | Compare tab lifecycle, reorder, restore, split-pane history, active-pane focus, pane-specific actions, and persistence against Qt. |
| `src/listing.rs` | Partial | Shared scan/sort/filter is reused; complete incremental updates, grouping, date buckets, hidden/backup handling, thumbnail policy, and all sort keys. |
| Sidebar in `qml/Sidebar.qml` | Partial | Recent, XDG places, bookmarks, Starred, and Trash have a basic surface; still need custom tabs, sections, devices, network, collapse/reorder/edit, drag/drop, and full sidebar settings. |
| Search in `qml/main.qml`, `src/search.rs` | Partial | Recursive/content search, type/size/date/case/regex filters, home scope, relevance ranking, and persistent saved searches exist; finish search-scope transitions, result actions/details, and exact Qt behavior. |
| Drag and drop | Partial | Multi-selection drag sources from list/grid and copy-only file drops onto folder rows/cards, current-folder backgrounds in both panes, bookmark/XDG-place rows, and Trash exist; implement internal move/link negotiation, tab drops, right-click drop menus, remote/MTP/archive payloads, and conflict handling. |
| Clipboard and Open With | Partial | Pane-aware copy/cut/paste, cross-pane paste, keyboard shortcuts, publishing and receiving freedesktop URI-list plus GNOME copied-files clipboard targets, and Copy Path context actions exist; app compatibility across mixed selections, Loaf internal-app choice, and MTP clipboard behavior remain. |

## File operations and lifecycle

| Qt area | GTK status | Remaining parity work |
|---|---|---|
| `src/fsops.rs`, `src/transfer.rs` | Partial | Copy/move/trash and basic conflict handling exist; integrate full operation lifecycle, progress, pause/resume/cancel/reset, rollback, undo/redo, queueing, and error aggregation. |
| `qml/OperationsPanel.qml` | Partial | Copy/move operations have a modal progress window with byte progress, current item, pause/resume, cancel, and safe cleanup; persistent operation cards, aggregate queue, reset/details, and lifecycle behavior across app hide/restart remain. |
| Rename and `qml/BatchRenameDialog.qml` | Partial | Single rename and batch find/replace, regex, numbered patterns, case conversion, previews, collision validation, and rollback-safe execution exist; finish parity for validation details, undo/redo integration, selection edge cases, and exact messages. |
| `src/trash.rs` | Partial | Trash list/grid views show deletion dates and tooltips expose original locations; single- and multi-select restore with per-item failure reporting, multi-select permanent deletion with confirmation, and empty-trash confirmation exist. The shared freedesktop Trash backend lists and empties safe per-volume trash locations and preserves untrusted-trash safeguards; remaining work is deeper volume-removal/reconnect and failure-edge-case parity. |
| `src/archive.rs`, `src/zip*.rs`, `src/opened.rs` | Partial | Shared archive engine, virtual archive browsing, member opening, staged/cancellable extraction, password prompts, and basic ZIP/7z/tar creation exist; add archive editing/member operations, updates, password persistence and password-protected member editing, open-archive recovery, and full conflict workflows. |
| Create/template operations | Partial | Empty-file and folder creation, XDG New from Template menus, Nautilus-compatible Scripts menus in both panes, asynchronous sibling duplication, and symbolic-link creation are available; hard links and all Qt validations remain. |
| Properties in `qml/PropertiesDialog.qml`, `src/info.rs` | Partial | A tabbed Properties shell now exposes Overview, Storage, conditional Details/Permissions/Open With/Checksums pages; the overview shows basic type/location/size plus absolute and relative created, modified, and accessed times, symbolic-link targets, Show in Folder inside the location card (navigate/select), and Rename actions. Asynchronous metadata (including detected content type, hidden state, extension, executable bit, ownership, inode/device/link count, timestamps, and symlink target), automatic asynchronous logical and allocated folder-size calculation with file/subfolder counts (allocated bytes use filesystem blocks, skip symlinks and nested devices, and deduplicate hard links), automatic per-file logical/allocated size reporting, automatic asynchronous filesystem type and capacity inspection with a used-space progress bar, MD5/SHA-256 checksums with pasted-hash verification/copy, owner-only Unix permission editing with recursive application, preserved special bits, live octal mode preview, and symlink-safe recursive traversal, an inline installed-app list with default-app selection, and an Open With chooser with optional default-app assignment exist. Grouped EXIF camera/photo, audio/video (duration, bitrate, frame rate, separate codecs and tags), and document metadata now render as selectable category sections via optional exiftool/ffprobe extraction, with an explicit empty state; owner/group names use GIO metadata with UID/GID fallback. Remaining parity: final interaction/visual comparison against Qt. GTK now has an on-demand cached directory tree with allocated/logical totals, hard-link deduplication, symlink and nested-filesystem exclusion, unreadable-item reporting, and cancellation checkpoints. Its Storage page renders three concentric allocation rings (bounded to 96 segments), clickable directory drill-down, cached ancestor breadcrumbs, a sorted per-entry list capped at 500 visible rows with an omitted-items allocation summary, allocated/logical sizes and percentages, live entry/directory progress counts, and a cancel action. The scanner tests cover cached hierarchy/breadcrumbs, nested directories, hard links, symlinks, invalid roots, cancellation, monotonic progress reporting, bounded visible-row summaries, mount-table path unescaping, and supported/unsupported filesystem policy; chart hit-testing tests cover ring depth, angular sectors, the center hole, out-of-bounds and non-finite coordinates. The GTK frontend build and helper-test job passed in CI after the scanner, progress, mount-parser, filesystem-policy, and permission-helper changes; real Fedora/GNOME Wayland comparison remains outstanding. Absolute and relative timestamps are shown together, and Show in Folder is embedded in the location card, GTK now provides per-item image and system-theme icon selection/reset, persistent user-level storage, and custom icons in both list and grid views (PNG/JPEG/WebP/SVG/ICO, capped at 16 MiB). Persistent file-type icon overrides can be selected from the installed GTK icon theme in Properties and are applied consistently in list/grid views; image, video, audio, PDF, document, spreadsheet, presentation, archive, code, text, font, ebook, database, disk-image, package, subtitle, design, 3D, CAD, folder, and extension-specific categories are supported, including common extensionless project/document files. A dedicated Computer Icon picker is also available from Properties for the filesystem root, persists independently of per-item/type icons, and updates the File System sidebar icon; Phosphor support now includes all six upstream font weights and the 1,518-entry glyph catalogue, Fontconfig app-font registration, searchable per-item/file-type/computer glyph pickers with weight and color controls, Qt-compatible JSON icon specs, and regular/duotone glyph rendering across list, grid, and File System sidebar surfaces; remaining work is matching the Qt theme-source modes and verifying font discovery/rendering on Fedora/GNOME Wayland and HiDPI. |

## Preview, editors, and document handling

| Qt area | GTK status | Remaining parity work |
|---|---|---|
| `qml/QuickLook.qml`, `src/info.rs` | Partial | Raster/text preview, bounded text preview (matching Qt's 256 KiB head read and binary detection) with zoom controls, zoomable raster images with scrollable natural-size canvases, paged PDF viewing with 50–200% zoom, native Office document/sheet/slide reading, EPUB reading, zoomable Markdown rendering, archive browsing with nested-folder navigation and member previews, syntax highlighting, and inline media playback now exist. PDF uses Poppler `pdfinfo`/`pdftoppm`, asynchronous page rendering, cached pages, and Previous/Next navigation and cached 50–200% zoom. Loaf's existing Office parser is shared with GTK: DOCX/ODT/RTF pages render with page navigation, zoom, and embedded images, spreadsheets render as zoomable per-sheet grids with row/column headers, cell formatting, and presentations render zoomable positioned slide canvases with basic backgrounds and shapes. Legacy DOC/XLS/PPT variants use the shared reader's isolated LibreOffice conversion path. EPUB reuses Loaf's chapter-order, metadata, extraction, and chapter-body engine; GTK supplies chapter navigation, rich text zoom, named/numeric entity decoding, extraction-contained image rendering, and stale chapter-load protection. Markdown reuses the shared parser. Code previews highlight common language tokens. GTK uses GIO content sniffing plus `MediaFile`/`Video` and `MediaControls` for audio, video, and looping GIFs; audio tags load asynchronously through `ffprobe`. Remaining: password entry for encrypted archive previews and in-preview back-to-member navigation, richer EPUB CSS/layout and footnotes, EPUB inline-image zoom/pan, PDF rotation/text search/fit-width and zoom anchoring, spreadsheet/slide visual fidelity beyond the current basic renderer, resizable/movable Quick Look parity, clickable in-document links, full metadata parity, and multiple preview windows. Codec/plugin availability and visual behavior still need Fedora/GNOME Wayland comparison. |
| `qml/editor/*`, `src/editor.rs` | Not started | Text editor, Markdown, image editing/annotation/crop, PDF editing, office editing, EPUB reader, font viewer, media player/editor, tabs, save/recovery, and unsaved-change handling. |
| `src/markdown.rs`, `src/pdf*.rs`, `src/office/*`, `src/video.rs`, `src/epub.rs` | Not started | Reuse the existing Rust engines through the shared core and provide matching GTK presentation and interaction. |

## Devices, storage, and external services

| Qt area | GTK status | Remaining parity work |
|---|---|---|
| PC/storage view: `qml/PCView.qml`, `src/drives.rs`, `src/disk_usage.rs` | Not started | Drive cards, usage, mount/unmount/eject, unlock/lock, labels, format, flash image, Btrfs, and safe confirmations. |
| Device view: `qml/DeviceView.qml`, `src/device_page.rs`, `src/mtp*.rs` | Not started | MTP browsing/transfers, phone actions, progress, clipboard, and device lifecycle. |
| Network: `src/network.rs`, `src/smb.rs`, `src/ssh.rs` | Not started | SMB/SFTP/SSH/WebDAV mounts, saved profiles, credentials, discovery, reconnect, and failure handling. |
| Cloud: `src/accounts.rs`, `src/rclone.rs`, `qml/CloudAccountsDialog.qml` | Not started | Provider login, token flows, account management, cloud browsing, and mount lifecycle. |
| Sharing: `src/share*.rs`, `qml/ShareLinkDialog.qml` | Not started | Share links, local server/tunnel lifecycle, QR codes, active streams, access control, and stop/remove flows. |
| LocalSend / KDE Connect / Syncthing | Not started | Discovery, device selection, send/receive, pairing, sync setup/status, and background lifecycle. |

## Settings and application shell

| Qt area | GTK status | Remaining parity work |
|---|---|---|
| `qml/SettingsView.qml` | Not started | Full searchable settings shell, lazy tab loading, category navigation, and persistent settings storage. |
| Appearance, text, files, behavior, defaults, accessibility | Not started | Match all Qt options, defaults, dependencies, preview behavior, and live application. |
| Network, sync, share, shortcuts, experimental, about, developer | Not started | Match each settings page and its complete backend workflows. |
| Top bar and sidebar editors | Not started | User-configurable action order/visibility and sidebar organization. |
| Themes, icons, fonts, localization | Partial | System icons are used; match Loaf theme tokens, custom icons, typography, language selection, and translated strings. |
| Notifications, toast, dialogs, menus | Partial | Basic GTK dialogs/status exist; reproduce Qt interaction states, severity, timing, keyboard behavior, and visual language. |
| Startup, single-instance, portal/picker mode, admin mode | Not started | Match application startup and integration modes. |
| Diagnostics and developer gallery | Not started | Build diagnostics, logs, component gallery, experimental controls, and update information. |

## Cross-cutting acceptance criteria

- [ ] Each Qt workflow has a corresponding GTK workflow with the same observable result.
- [ ] Keyboard shortcuts, focus order, accessibility names, mouse gestures, context menus, and drag/drop match Qt.
- [ ] Long-running work remains responsive and has the same pause/resume/cancel/restart semantics.
- [ ] Errors, partial success, conflicts, rollback, and app shutdown/restart are handled consistently.
- [ ] Preferences, tabs, per-folder state, recent items, bookmarks, and operation history persist as in Qt.
- [ ] Visual comparison covers normal, hover, pressed, selected, disabled, loading, empty, error, compact, and HiDPI states.
- [ ] Test coverage includes large directories, inaccessible paths, symlinks, duplicate names, removable media, remote mounts, and interrupted operations.
- [ ] CI passes and a real Fedora/GNOME Wayland run has been compared with the Qt frontend.

**Release rule:** Do not mark the GTK4 port complete while any section above remains Partial or Not started. Platform-specific differences must be documented with an explicit equivalent behavior, not silently omitted.
