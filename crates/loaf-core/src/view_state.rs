//! Shared, path-keyed state for file presentations.
//!
//! A file can move to another visual position when sorting or filtering changes.
//! Selection therefore belongs to the file path, never to a row or grid-cell
//! index. Both frontends can use this state with independent list/grid renderers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::listing::{self, Entry, SortSpec};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Presentation {
    Grid,
    #[default]
    List,
}

#[derive(Clone, Debug)]
pub struct FileViewState {
    entries: Vec<Entry>,
    selected: HashSet<PathBuf>,
    selection_anchor: Option<PathBuf>,
    presentation: Presentation,
    show_hidden: bool,
    show_backup: bool,
    filter: String,
    sort: SortSpec,
    zoom: f64,
}

impl Default for FileViewState {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            selected: HashSet::new(),
            selection_anchor: None,
            presentation: Presentation::Grid,
            show_hidden: false,
            show_backup: false,
            filter: String::new(),
            sort: SortSpec::default(),
            zoom: 1.0,
        }
    }
}

impl FileViewState {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn set_entries(&mut self, mut entries: Vec<Entry>) {
        // Keep selection only for paths that still exist after a refresh.
        let present: HashSet<PathBuf> = entries.iter().map(|e| PathBuf::from(&e.path)).collect();
        self.selected.retain(|path| present.contains(path));
        if self.selection_anchor.as_ref().is_some_and(|path| !present.contains(path)) {
            self.selection_anchor = None;
        }
        listing::sort(&mut entries, &self.sort);
        self.entries = entries;
    }

    pub fn presentation(&self) -> Presentation {
        self.presentation
    }

    pub fn set_presentation(&mut self, presentation: Presentation) {
        self.presentation = presentation;
    }

    pub fn set_filter(&mut self, filter: &str) {
        self.filter = listing::lower_filter(filter);
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn set_show_backup(&mut self, show: bool) {
        self.show_backup = show;
    }

    pub fn show_backup(&self) -> bool {
        self.show_backup
    }

    pub fn set_sort(&mut self, sort: SortSpec) {
        self.sort = sort;
        listing::sort(&mut self.entries, &self.sort);
    }

    pub fn sort(&self) -> &SortSpec {
        &self.sort
    }

    /// Icon/list scale for this view. Kept with tab state so each tab restores
    /// its own zoom level when switching between tabs or panes.
    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    pub fn set_zoom(&mut self, zoom: f64) {
        self.zoom = if zoom.is_finite() { zoom.clamp(0.5, 8.0) } else { 1.0 };
    }

    pub fn visible_entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| {
            listing::visible(entry, self.show_hidden, self.show_backup, &self.filter)
        })
    }

    pub fn select(&mut self, path: impl AsRef<Path>) {
        let path = path.as_ref();
        if self.entries.iter().any(|entry| Path::new(&entry.path) == path) {
            self.selected.insert(path.to_path_buf());
            self.selection_anchor = Some(path.to_path_buf());
        }
    }

    /// Select the visible range between the last anchor and `path`, inclusive.
    /// The range is resolved from the current presentation order, but stored
    /// as paths so later sorting cannot silently retarget the selection.
    pub fn select_range_to(&mut self, path: impl AsRef<Path>) {
        let target = path.as_ref();
        let visible: Vec<PathBuf> = self.visible_entries()
            .map(|entry| PathBuf::from(&entry.path))
            .collect();
        let Some(target_index) = visible.iter().position(|candidate| candidate == target) else {
            return;
        };
        let anchor = self.selection_anchor.as_ref()
            .and_then(|anchor| visible.iter().position(|candidate| candidate == anchor))
            .unwrap_or(target_index);
        let (start, end) = if anchor <= target_index {
            (anchor, target_index)
        } else {
            (target_index, anchor)
        };
        self.selected.extend(visible[start..=end].iter().cloned());
        self.selection_anchor = Some(visible[anchor].clone());
    }

    pub fn deselect(&mut self, path: impl AsRef<Path>) {
        self.selected.remove(path.as_ref());
    }

    pub fn toggle_selected(&mut self, path: impl AsRef<Path>) {
        let path = path.as_ref();
        if !self.entries.iter().any(|entry| Path::new(&entry.path) == path) {
            return;
        }
        if !self.selected.remove(path) {
            self.selected.insert(path.to_path_buf());
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.selection_anchor = None;
    }

    pub fn select_visible(&mut self) {
        let visible: Vec<PathBuf> = self.visible_entries()
            .map(|entry| PathBuf::from(&entry.path))
            .collect();
        self.selected.extend(visible);
    }

    pub fn selected_paths(&self) -> &HashSet<PathBuf> {
        &self.selected
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn is_selected(&self, path: impl AsRef<Path>) -> bool {
        self.selected.contains(path.as_ref())
    }
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_is_clamped_and_non_finite_values_reset_safely() {
        let mut view = FileViewState::default();
        view.set_zoom(0.1);
        assert_eq!(view.zoom(), 0.5);
        view.set_zoom(20.0);
        assert_eq!(view.zoom(), 8.0);
        view.set_zoom(f64::NAN);
        assert_eq!(view.zoom(), 1.0);
    }

    #[test]
    fn cloned_tab_view_preserves_independent_presentation_settings() {
        let mut original = FileViewState::default();
        original.set_presentation(Presentation::List);
        original.set_filter("Quarterly Report");
        original.set_show_hidden(true);
        original.set_show_backup(true);
        original.set_sort(SortSpec {
            key: "modified".into(),
            ascending: false,
            folders: "last".into(),
            ..SortSpec::default()
        });

        let mut other_tab = original.clone();
        original.set_filter("different folder query");
        original.set_show_hidden(false);
        original.set_presentation(Presentation::Grid);

        assert_eq!(other_tab.presentation(), Presentation::List);
        assert_eq!(other_tab.filter(), "quarterly report");
        assert!(other_tab.show_hidden());
        assert!(other_tab.show_backup());
        assert_eq!(other_tab.sort().key, "modified");
        assert!(!other_tab.sort().ascending);
        assert_eq!(other_tab.sort().folders, "last");

        other_tab.set_zoom(2.5);
        original.set_zoom(0.75);
        assert_eq!(other_tab.zoom(), 2.5);
        assert_eq!(original.zoom(), 0.75);
        other_tab.clear_selection();
        assert_eq!(original.filter(), "different folder query");
    }
}
