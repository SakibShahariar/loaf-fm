//! UI-independent services shared by the Qt and GTK frontends.
//!
//! The modules are initially included from the existing source tree so the
//! GTK port can reuse the production implementations without maintaining
//! copies. They can be moved into this crate incrementally as the Qt bridge
//! is separated from application logic.

#[path = "../../../src/message.rs"]
pub mod message;

#[path = "../../../src/listing.rs"]
pub mod listing;

#[path = "../../../src/fsops.rs"]
pub mod fsops;

#[path = "../../../src/trash.rs"]
pub mod trash;

#[path = "../../../src/util.rs"]
pub mod util;

#[path = "../../../src/search.rs"]
pub mod search;

#[path = "../../../src/zipfile.rs"]
pub mod zipfile;

#[path = "../../../src/archive.rs"]
pub mod archive;

#[path = "../../../src/archive_ops.rs"]
pub mod archive_ops;

#[path = "../../../src/xdg.rs"]
pub mod xdg;

/// Shared filtering, presentation and path-keyed selection state.
pub mod view_state;

#[path = "../../../src/markdown.rs"]
pub mod markdown;

#[path = "zip.rs"]
pub mod zip;

#[path = "epub.rs"]
pub mod epub;

#[path = "office/mod.rs"]
pub mod office;
