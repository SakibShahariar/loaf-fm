#[cfg(test)]
mod tests {
    use loaf_core::listing::{Entry, SortSpec};
    use loaf_core::view_state::{FileViewState, Presentation};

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
    fn smart_search_filters_are_shared_with_file_view_state() {
        let mut small = entry("notes.txt", false);
        small.size = 1024;
        let mut large = entry("recording.mp4", false);
        large.size = 24 * 1024 * 1024;
        let mut state = FileViewState::default();
        state.set_entries(vec![small, large]);
        state.set_filter(">10mb");
        let names: Vec<_> = state.visible_entries().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec!["recording.mp4"]);
    }

    #[test]
    fn typing_a_dot_can_reveal_matching_dotfiles_without_show_hidden() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry(".config", true), entry("Documents", false)]);
        state.set_filter(".con");
        let names: Vec<_> = state.visible_entries().map(|item| item.name.as_str()).collect();
        assert_eq!(names, vec![".config"]);
    }


    #[test]
    fn backup_visibility_is_independent_from_hidden_visibility() {
        let mut state = FileViewState::default();
        state.set_entries(vec![entry("notes.txt~", false), entry(".hidden", true)]);
        assert_eq!(state.visible_entries().count(), 0);
        state.set_show_backup(true);
        assert_eq!(state.visible_entries().count(), 1);
        state.set_show_hidden(true);
        assert_eq!(state.visible_entries().count(), 2);
    }


    #[test]
    fn folder_placement_is_applied_by_shared_sort_state() {
        let mut folder = entry("Z-folder", false);
        folder.is_dir = true;
        folder.category = "folder";
        let file = entry("A-file.txt", false);
        let mut state = FileViewState::default();
        state.set_entries(vec![folder, file]);
        state.set_sort(SortSpec {
            folders: "last".into(),
            ..SortSpec::default()
        });
        assert_eq!(state.entries()[0].name, "A-file.txt");
        assert_eq!(state.entries()[1].name, "Z-folder");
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
