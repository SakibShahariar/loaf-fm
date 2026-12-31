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
    #[default]
    Grid,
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

    pub fn set_show_backup(&mut self, show: bool) {
        self.show_backup = show;
    }

    pub fn set_sort(&mut self, sort: SortSpec) {
        self.sort = sort;
        listing::sort(&mut self.entries, &self.sort);
    }

    pub fn sort(&self) -> &SortSpec {
        &self.sort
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

    fn entry(name: &str, hidden: bool) -> Entry {
        Entry {
            name: name.into(),
            name_lower: name.to_lowercase(),
            path: format!("/tmp/{name}"),
            is_hidden: hidden,
            display_name: name.into(),
            ..Entry::default()
        }
    }

    #[test]
    fn selection_is_path_keyed_across_sort_and_filter_changes() {
        let mut state = FileViewState::default();
        state.set_entries(vec![
            entry("alpha.txt", false),
            entry("beta.txt", false),
            entry("gamma.txt", false),
        ]);
        state.select("/tmp/beta.txt");
        state.set_filter("gamma");
        assert_eq!(state.selected_count(), 1);
        assert!(state.is_selected("/tmp/beta.txt"));
        state.set_filter("");
        state.set_sort(SortSpec {
            key: "name".into(),
            ascending: false,
            ..SortSpec::default()
        });
        assert!(state.is_selected("/tmp/beta.txt"));
        assert_eq!(state.entries()[0].name, "gamma.txt");
    }

    #[test]
    fn refresh_drops_only_selection_for_removed_paths() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry("a", false), entry("b", false)]);
        state.select("/tmp/a");
        state.select("/tmp/b");
        state.set_entries(vec![entry("b", false), entry("c", false)]);
        assert_eq!(state.selected_count(), 1);
        assert!(state.is_selected("/tmp/b"));
        assert!(!state.is_selected("/tmp/a"));
    }

    #[test]
    fn selection_operations_ignore_unknown_paths() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry("a", false)]);
        state.select("/tmp/missing");
        state.toggle_selected("/tmp/missing");
        assert_eq!(state.selected_count(), 0);
        state.toggle_selected("/tmp/a");
        assert!(state.is_selected("/tmp/a"));
        state.toggle_selected("/tmp/a");
        assert!(!state.is_selected("/tmp/a"));
    }

    #[test]
    fn select_all_uses_current_visibility_filter() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry("visible", false), entry(".hidden", true)]);
        state.select_visible();
        assert_eq!(state.selected_count(), 1);
        assert!(state.is_selected("/tmp/visible"));
        assert!(!state.is_selected("/tmp/.hidden"));
        state.set_show_hidden(true);
        state.clear_selection();
        state.select_visible();
        assert_eq!(state.selected_count(), 2);
    }

    #[test]
    fn range_selection_tracks_paths_not_row_indices() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry("a", false), entry("b", false), entry("c", false), entry("d", false)]);
        state.select("/tmp/b");
        state.select_range_to("/tmp/d");
        assert_eq!(state.selected_count(), 3);
        state.set_sort(SortSpec { key: "name".into(), ascending: false, ..SortSpec::default() });
        assert!(state.is_selected("/tmp/b"));
        assert!(state.is_selected("/tmp/c"));
        assert!(state.is_selected("/tmp/d"));
        assert!(!state.is_selected("/tmp/a"));
    }

    #[test]
    fn range_selection_uses_visible_entries_only() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry("a", false), entry(".hidden", true), entry("c", false)]);
        state.select("/tmp/a");
        state.select_range_to("/tmp/c");
        assert_eq!(state.selected_count(), 2);
        assert!(!state.is_selected("/tmp/.hidden"));
    }

    #[test]
    fn presentation_switch_does_not_reset_selection_or_filter() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry("one", false)]);
        state.select("/tmp/one");
        state.set_filter("on");
        state.set_presentation(Presentation::List);
        assert_eq!(state.presentation(), Presentation::List);
        assert_eq!(state.filter(), "on");
        assert!(state.is_selected("/tmp/one"));
    }
}
