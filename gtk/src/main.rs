mod disk_usage;
mod phosphor;

use adw::prelude::*;
use gtk::gio::prelude::InputStreamExt;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use loaf_core::listing;
use loaf_core::view_state::{FileViewState, Presentation};
use std::rc::Rc;

#[derive(Clone)]
struct FileClipboard {
    paths: Vec<PathBuf>,
    cut: bool,
}

#[derive(Clone)]
struct SecondarySnapshot {
    current: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    view: FileViewState,
    visible: bool,
}
impl SecondarySnapshot {
    fn from_navigation(nav: &Navigation) -> Self {
        Self { current: nav.current.clone(), back: nav.back.clone(), forward: nav.forward.clone(), view: nav.view.clone(), visible: nav.split_visible }
    }
    fn restore_into(&self, nav: &mut Navigation) {
        nav.current = self.current.clone();
        nav.back = self.back.clone();
        nav.forward = self.forward.clone();
        nav.view = self.view.clone();
        nav.split_visible = self.visible;
    }
}
#[derive(Default)]
struct Navigation {
    current: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    view: FileViewState,
    split_visible: bool,
    grid: Option<gtk::FlowBox>,
    tabs: Vec<PathBuf>,
    tab_back: Vec<Vec<PathBuf>>,
    tab_forward: Vec<Vec<PathBuf>>,
    tab_views: Vec<FileViewState>,
    tab_secondary: Vec<SecondarySnapshot>,
    tab_labels: Vec<gtk::Label>,
    tab_ids: Vec<u64>,
    next_tab_id: u64,
    active_tab: usize,
    // Each pane owns its scan generation so a rapid navigation cancels only
    // that pane's obsolete directory read, never the other pane's scan.
    scan_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    // Keep the visible directory live, independently for each pane.
    directory_monitor: Option<gtk::gio::FileMonitor>,
    monitor_refresh_pending: Rc<Cell<bool>>,
    recursive_search_active: bool,
    trash_mode: bool,
    trash_action: Option<gtk::Button>,
    archive_passwords: std::collections::HashMap<PathBuf, String>,
    cut_paths: std::collections::HashSet<PathBuf>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SavedSearch {
    name: String,
    query: String,
    show_hidden: bool,
    contents: bool,
    kind: u32,
    min_size: String,
    max_size: String,
    after_date: String,
    before_date: String,
    case_sensitive: bool,
    regex: bool,
}

fn saved_searches_path() -> PathBuf {
    loaf_core::util::config_home().join("loaf-gtk/saved-searches.json")
}

fn load_saved_searches() -> Vec<SavedSearch> {
    std::fs::read(saved_searches_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<SavedSearch>>(&bytes).ok())
        .unwrap_or_default()
}

fn persist_saved_searches(searches: &[SavedSearch]) -> std::io::Result<()> {
    let path = saved_searches_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(searches)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    loaf_core::util::write_atomic(&path, &data)
}

fn save_search(search: SavedSearch) -> std::io::Result<()> {
    let mut searches = load_saved_searches();
    searches.retain(|item| !item.name.eq_ignore_ascii_case(&search.name));
    searches.push(search);
    if searches.len() > 100 {
        searches.drain(..searches.len() - 100);
    }
    persist_saved_searches(&searches)
}

fn delete_saved_search(name: &str) -> std::io::Result<()> {
    let mut searches = load_saved_searches();
    searches.retain(|item| item.name != name);
    persist_saved_searches(&searches)
}

static NEXT_LOAD_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

fn main() {
    let _registered_phosphor_fonts = phosphor::register_fonts();
    let app = adw::Application::builder()
        .application_id("io.github.sakibshahariar.LoafGtk")
        .build();

    app.connect_activate(build_ui);
    app.run();
}

fn build_ui(app: &adw::Application) {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));

    let navigation = Rc::new(RefCell::new(Navigation {
        current: home.clone(),
        view: {
            let mut view = FileViewState::default();
            view.set_presentation(Presentation::List);
            view
        },
        tabs: vec![home.clone()],
        tab_back: vec![Vec::new()],
        tab_forward: vec![Vec::new()],
        tab_views: vec![{
            let mut view = FileViewState::default();
            view.set_presentation(Presentation::List);
            view
        }],
        tab_secondary: vec![{
            let mut view = FileViewState::default();
            view.set_presentation(Presentation::List);
            SecondarySnapshot { current: home.clone(), back: Vec::new(), forward: Vec::new(), view, visible: false }
        }],
        tab_ids: vec![1],
        next_tab_id: 2,
        active_tab: 0,
        ..Default::default()
    }));

    let file_clipboard: Rc<RefCell<Option<FileClipboard>>> = Rc::new(RefCell::new(None));
    if let Some(display) = gtk::gdk::Display::default() {
        let clipboard_state = file_clipboard.clone();
        let primary_nav = navigation.clone();
        display.clipboard().connect_changed(move |system_clipboard| {
            if !is_loaf_file_clipboard(system_clipboard) {
                clipboard_state.borrow_mut().take();
                primary_nav.borrow_mut().cut_paths.clear();
            }
        });
    }

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Loaf")
        .default_width(1100)
        .default_height(720)
        .build();

    let file_card_css = gtk::CssProvider::new();
    file_card_css.load_from_data(
        "flowboxchild { border-radius: 12px; } \
         .loaf-file-card { border: 1px solid transparent; } \
         flowboxchild:hover .loaf-file-card { border-color: alpha(@accent_color, 0.45); } \
         flowboxchild:selected .loaf-file-card { background-color: alpha(@accent_bg_color, 0.20); border-color: @accent_color; } \
         .loaf-cut-item { opacity: 0.55; }"
    );
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &file_card_css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = gtk::HeaderBar::new();

    let back_button = icon_button("go-previous-symbolic", "Go back");
    let forward_button = icon_button("go-next-symbolic", "Go forward");
    let up_button = icon_button("go-up-symbolic", "Go to parent folder");
    let refresh_button = icon_button("view-refresh-symbolic", "Refresh");

    header.pack_start(&back_button);
    header.pack_start(&forward_button);
    header.pack_start(&up_button);

    let location = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text("Enter a location")
        .build();
    location.set_text(&home.to_string_lossy());
    header.set_title_widget(Some(&location));
    header.pack_end(&refresh_button);

    let search = gtk::SearchEntry::builder()
        .placeholder_text("Search this folder")
        .hexpand(true)
        .build();
    search.set_width_request(220);

    let show_hidden = gtk::ToggleButton::with_label("Show Hidden");
    show_hidden.set_tooltip_text(Some("Show hidden files and folders"));
    let show_backups = gtk::ToggleButton::with_label("Show Backups");
    show_backups.set_tooltip_text(Some("Show editor backup files ending in ~"));

    let grid_view_button = gtk::ToggleButton::with_label("Grid");
    let list_view_button = gtk::ToggleButton::with_label("List");
    list_view_button.set_group(Some(&grid_view_button));
    list_view_button.set_active(true);
    let sort_by = gtk::DropDown::from_strings(&["Name", "Modified", "Size", "Type"]);
    sort_by.set_selected(0);
    sort_by.set_tooltip_text(Some("Sort files by"));
    let folder_order = gtk::DropDown::from_strings(&["Folders first", "Folders last", "Mixed"]);
    folder_order.set_selected(0);
    folder_order.set_tooltip_text(Some("Choose where folders appear"));
    let sort_direction = gtk::ToggleButton::with_label("Ascending");
    sort_direction.set_active(true);
    sort_direction.set_tooltip_text(Some("Change sort direction"));

    let bookmark_current = gtk::Button::with_label("Bookmark Folder");
    bookmark_current.set_tooltip_text(Some("Add the current folder to the sidebar"));
    let star_current = gtk::Button::with_label("Star Folder");
    star_current.set_tooltip_text(Some("Add the current folder to Starred"));
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_margin_start(12);
    toolbar.set_margin_end(12);
    toolbar.set_margin_top(8);
    toolbar.set_margin_bottom(8);
    toolbar.append(&search);
    toolbar.append(&bookmark_current);
    toolbar.append(&star_current);
    let copy_button = gtk::Button::with_label("Copy");
    copy_button.set_tooltip_text(Some("Copy selected files (Ctrl+C)"));
    let cut_button = gtk::Button::with_label("Cut");
    cut_button.set_tooltip_text(Some("Cut selected files (Ctrl+X)"));
    let paste_button = gtk::Button::with_label("Paste");
    paste_button.set_tooltip_text(Some("Paste copied or cut files here (Ctrl+V)"));
    toolbar.append(&copy_button);
    toolbar.append(&cut_button);
    toolbar.append(&paste_button);
    let recursive_search_button = gtk::Button::with_label("Search Subfolders");
    recursive_search_button.set_tooltip_text(Some("Search this folder and its subfolders"));
    toolbar.append(&recursive_search_button);
    let search_home_button = gtk::Button::with_label("Search Home");
    search_home_button.set_tooltip_text(Some("Search your home folder and its subfolders"));
    toolbar.append(&search_home_button);
    let search_contents = gtk::CheckButton::with_label("Search Contents");
    search_contents.set_tooltip_text(Some("Also search inside small text files"));
    toolbar.append(&search_contents);
    let (search_options_button, search_kind, search_min_size, search_max_size, search_after, search_before, search_case, search_regex) =
        build_search_options();
    toolbar.append(&search_options_button);
    let save_search_button = gtk::Button::with_label("Save Search");
    toolbar.append(&save_search_button);
    toolbar.append(&show_hidden);
    toolbar.append(&show_backups);
    toolbar.append(&sort_by);
    toolbar.append(&folder_order);
    toolbar.append(&sort_direction);
    let zoom_scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.5, 8.0, 0.5);
    zoom_scale.set_width_request(126);
    zoom_scale.set_digits(1);
    zoom_scale.set_value(1.0);
    zoom_scale.set_tooltip_text(Some("Icon and grid zoom (50%–800%)"));
    toolbar.append(&zoom_scale);
    toolbar.append(&grid_view_button);
    toolbar.append(&list_view_button);
    let preview_button = gtk::Button::with_label("Preview");
    preview_button.set_tooltip_text(Some("Preview selected item (Space)"));
    preview_button.set_sensitive(false);
    toolbar.append(&preview_button);
    let new_folder_button = gtk::Button::with_label("New Folder");
    new_folder_button.set_tooltip_text(Some("Create a folder in the current location (Ctrl+Shift+N)"));
    toolbar.append(&new_folder_button);
    let new_file_button = gtk::Button::with_label("New File");
    new_file_button.set_tooltip_text(Some("Create an empty file in the current location"));
    toolbar.append(&new_file_button);
    let new_template_button = gtk::MenuButton::new();
    new_template_button.set_child(Some(&gtk::Label::new(Some("New from Template"))));
    new_template_button.set_tooltip_text(Some("Create a file from an XDG template"));
    toolbar.append(&new_template_button);
    let scripts_button = gtk::MenuButton::new();
    scripts_button.set_child(Some(&gtk::Label::new(Some("Scripts"))));
    scripts_button.set_tooltip_text(Some("Run a Nautilus-compatible script on selected items"));
    toolbar.append(&scripts_button);
    let batch_rename_button = gtk::Button::with_label("Batch Rename…");
    batch_rename_button.set_tooltip_text(Some("Rename multiple selected items with a pattern or find-and-replace"));
    toolbar.append(&batch_rename_button);
    let empty_trash_button = gtk::Button::with_label("Empty Trash…");
    empty_trash_button.set_tooltip_text(Some("Permanently delete every item in Trash"));
    empty_trash_button.set_visible(false);
    toolbar.append(&empty_trash_button);
    navigation.borrow_mut().trash_action = Some(empty_trash_button.clone());
    let split_toggle = gtk::ToggleButton::with_label("Split");
    split_toggle.set_tooltip_text(Some("Show or hide the independent second pane"));
    toolbar.append(&split_toggle);
    let open_other_pane = gtk::Button::with_label("Open in Other Pane");
    open_other_pane.set_tooltip_text(Some("Open the selected folder (or its parent) in the second pane"));
    toolbar.append(&open_other_pane);
    let copy_other_pane = gtk::Button::with_label("Copy to Other Pane");
    copy_other_pane.set_tooltip_text(Some("Copy selected items to the second pane"));
    toolbar.append(&copy_other_pane);
    let move_other_pane = gtk::Button::with_label("Move to Other Pane");
    move_other_pane.set_tooltip_text(Some("Move selected items to the second pane"));
    toolbar.append(&move_other_pane);

    let content = gtk::Paned::new(gtk::Orientation::Horizontal);
    content.set_wide_handle(true);
    content.set_vexpand(true);

    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");
    sidebar.set_selection_mode(gtk::SelectionMode::None);
    sidebar.set_width_request(190);

    let sidebar_starred_button = gtk::Button::new();
    {
        let row = gtk::ListBoxRow::new();
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        item.set_margin_top(7);
        item.set_margin_bottom(7);
        item.set_margin_start(10);
        item.set_margin_end(10);
        item.append(&gtk::Image::from_icon_name("starred-symbolic"));
        let label = gtk::Label::new(Some("Starred"));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        item.append(&label);
        sidebar_starred_button.set_hexpand(true);
        sidebar_starred_button.set_halign(gtk::Align::Fill);
        sidebar_starred_button.set_child(Some(&item));
        sidebar_starred_button.add_css_class("flat");
        row.set_child(Some(&sidebar_starred_button));
        sidebar.append(&row);
    }

    let sidebar_recent_button = gtk::Button::new();
    {
        let row = gtk::ListBoxRow::new();
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        item.set_margin_top(7);
        item.set_margin_bottom(7);
        item.set_margin_start(10);
        item.set_margin_end(10);
        item.append(&gtk::Image::from_icon_name("document-open-recent-symbolic"));
        let label = gtk::Label::new(Some("Recent"));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        item.append(&label);
        sidebar_recent_button.set_hexpand(true);
        sidebar_recent_button.set_halign(gtk::Align::Fill);
        sidebar_recent_button.set_child(Some(&item));
        sidebar_recent_button.add_css_class("flat");
        row.set_child(Some(&sidebar_recent_button));
        sidebar.append(&row);
    }

    // Use the same XDG user-directory and GTK bookmark sources as the Qt
    // frontend instead of assuming English folder names under $HOME.
    let mut places: Vec<(String, String, PathBuf, bool)> = loaf_core::xdg::default_places()
        .into_iter()
        .filter_map(|place| {
            let path = PathBuf::from(place.path);
            path.is_dir().then_some((place.system_icon, place.name, path, false))
        })
        .collect();
    places.insert(1, (
        load_computer_icon().unwrap_or_else(|| "drive-harddisk-symbolic".into()),
        "File System".into(),
        PathBuf::from("/"),
        false,
    ));
    for bookmark in loaf_core::xdg::bookmarks() {
        if let Some(path) = bookmark.path().filter(|path| path.is_dir()) {
            if !places.iter().any(|(_, _, existing, _)| existing == &path) {
                places.push(("folder-symbolic".into(), bookmark.display_name(), path, true));
            }
        }
    }
    for (icon, title, path, is_bookmark) in places {
        if path.is_dir() {
            append_sidebar_place(&sidebar, &location, &icon, &title, &path, is_bookmark);
        }
    }

    let sidebar_trash_button = gtk::Button::new();
    {
        let row = gtk::ListBoxRow::new();
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        item.set_margin_top(7);
        item.set_margin_bottom(7);
        item.set_margin_start(10);
        item.set_margin_end(10);
        item.append(&gtk::Image::from_icon_name("user-trash-symbolic"));
        let label = gtk::Label::new(Some("Trash"));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        item.append(&label);
        sidebar_trash_button.set_hexpand(true);
        sidebar_trash_button.set_halign(gtk::Align::Fill);
        sidebar_trash_button.set_child(Some(&item));
        sidebar_trash_button.add_css_class("flat");
        row.set_child(Some(&sidebar_trash_button));
        sidebar.append(&row);
    }

    let files_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .build();
    let file_list = gtk::ListBox::new();
    file_list.add_css_class("boxed-list");
    file_list.set_selection_mode(gtk::SelectionMode::Multiple);
    file_list.set_activate_on_single_click(false);

    let list_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list_page.set_hexpand(true);
    list_page.set_vexpand(true);
    let list_header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    list_header.set_margin_start(12);
    list_header.set_margin_end(12);
    list_header.set_margin_top(10);
    list_header.set_margin_bottom(8);
    let icon_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    icon_spacer.set_size_request(24, -1);
    list_header.append(&icon_spacer);
    let name_heading = gtk::Button::new();
    name_heading.set_hexpand(true);
    name_heading.set_halign(gtk::Align::Fill);
    name_heading.add_css_class("flat");
    name_heading.add_css_class("dim-label");
    name_heading.add_css_class("caption");
    let name_label = gtk::Label::new(Some("Name"));
    name_label.set_xalign(0.0);
    name_label.set_hexpand(true);
    name_heading.set_child(Some(&name_label));
    connect_sort_header(&name_heading, 0, &sort_by, &sort_direction);
    list_header.append(&name_heading);
    for (heading, width, align, sort_index) in [
        ("Type", 90, 0.0, 3),
        ("Modified", 125, 1.0, 1),
        ("Size", 82, 1.0, 2),
    ] {
        let button = gtk::Button::new();
        button.set_size_request(width, -1);
        button.add_css_class("flat");
        button.add_css_class("dim-label");
        button.add_css_class("caption");
        let label = gtk::Label::new(Some(heading));
        label.set_xalign(align);
        label.set_hexpand(true);
        button.set_child(Some(&label));
        connect_sort_header(&button, sort_index, &sort_by, &sort_direction);
        list_header.append(&button);
    }
    list_page.append(&list_header);
    list_page.append(&files_scroll);
    files_scroll.set_child(Some(&file_list));

    let file_grid = gtk::FlowBox::new();
    file_grid.set_selection_mode(gtk::SelectionMode::Multiple);
    file_grid.set_min_children_per_line(2);
    file_grid.set_max_children_per_line(8);
    file_grid.set_row_spacing(10);
    file_grid.set_column_spacing(10);
    file_grid.set_homogeneous(true);
    file_grid.set_activate_on_single_click(false);
    file_grid.set_margin_start(12);
    file_grid.set_margin_end(12);
    file_grid.set_margin_top(12);
    file_grid.set_margin_bottom(12);
    let grid_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&file_grid)
        .build();

    let view_stack = gtk::Stack::new();
    view_stack.set_hexpand(true);
    view_stack.set_vexpand(true);
    view_stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    view_stack.add_named(&list_page, Some("list"));
    view_stack.add_named(&grid_scroll, Some("grid"));
    view_stack.set_visible_child_name("list");
    navigation.borrow_mut().grid = Some(file_grid.clone());

    {
        let stack = view_stack.clone();
        let grid = file_grid.clone();
        let nav = navigation.clone();
        grid_view_button.connect_toggled(move |button| {
            if button.is_active() {
                nav.borrow_mut().view.set_presentation(Presentation::Grid);
                stack.set_visible_child_name("grid");
                let state = nav.borrow();
                let selected = state.view.selected_paths().clone();
                let current = state.current.clone();
                drop(state);
                sync_grid_selection(&grid, &selected, &current);
            }
        });
    }
    {
        let stack = view_stack.clone();
        let list = file_list.clone();
        let nav = navigation.clone();
        list_view_button.connect_toggled(move |button| {
            if button.is_active() {
                nav.borrow_mut().view.set_presentation(Presentation::List);
                stack.set_visible_child_name("list");
                let state = nav.borrow();
                let selected = state.view.selected_paths().clone();
                let current = state.current.clone();
                drop(state);
                sync_list_selection(&list, &selected, &current);
            }
        });
    }

    {
        let nav = navigation.clone();
        let parent = window.downgrade();
        preview_button.connect_clicked(move |_| {
            if let (Some(parent), Some(path)) = (parent.upgrade(), selected_preview_path(&nav)) {
                show_quick_look(&parent, &path);
            }
        });
    }

    let status = gtk::Label::new(None);
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let entry = location.clone();
        let status_label = status.clone();
        sidebar_starred_button.connect_clicked(move |_| {
            let starred = PathBuf::from("starred://");
            navigate(&nav, &starred, true);
            entry.set_text("Starred");
            populate_files(&list, &starred, &nav, &entry, &status_label);
        });
    }
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let entry = location.clone();
        let status_label = status.clone();
        sidebar_recent_button.connect_clicked(move |_| {
            let recent = PathBuf::from("recent://");
            navigate(&nav, &recent, true);
            entry.set_text("Recent");
            populate_files(&list, &recent, &nav, &entry, &status_label);
        });
    }
    {
        let query = search.clone();
        let hidden = show_hidden.clone();
        let contents = search_contents.clone();
        let kind = search_kind.clone();
        let min_size = search_min_size.clone();
        let max_size = search_max_size.clone();
        let after_date = search_after.clone();
        let before_date = search_before.clone();
        let case_sensitive = search_case.clone();
        let regex = search_regex.clone();
        let parent = window.downgrade();
        let status_label = status.clone();
        save_search_button.connect_clicked(move |_| {
            let saved = SavedSearch {
                name: String::new(),
                query: query.text().to_string(),
                show_hidden: hidden.is_active(),
                contents: contents.is_active(),
                kind: kind.selected(),
                min_size: min_size.text().to_string(),
                max_size: max_size.text().to_string(),
                after_date: after_date.text().to_string(),
                before_date: before_date.text().to_string(),
                case_sensitive: case_sensitive.is_active(),
                regex: regex.is_active(),
            };
            if let Some(parent) = parent.upgrade() {
                show_save_search_dialog(parent.upcast_ref(), saved, &status_label);
            }
        });
    }
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let location_entry = location.clone();
        let status_label = status.clone();
        let parent = window.downgrade();
        batch_rename_button.connect_clicked(move |_| {
            let (items, searching) = {
                let state = nav.borrow();
                let selected = state.view.selected_paths();
                let items = state.view.entries().iter()
                    .filter(|entry| selected.contains(&PathBuf::from(&entry.path)))
                    .map(|entry| (PathBuf::from(&entry.path), entry.name.clone(), entry.is_dir))
                    .collect::<Vec<_>>();
                (items, state.recursive_search_active)
            };
            if searching || nav.borrow().current.to_string_lossy().starts_with("archive://") {
                status_label.set_text("Batch rename is not available in search or archive views");
                return;
            }
            if items.len() < 2 {
                status_label.set_text("Select at least two items to batch rename");
                return;
            }
            if let Some(parent) = parent.upgrade() {
                show_batch_rename_dialog(
                    parent.upcast_ref(),
                    &items,
                    &nav,
                    &list,
                    &location_entry,
                    &status_label,
                );
            }
        });
    }
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let location = location.clone();
        let status_label = status.clone();
        sidebar_trash_button.connect_clicked(move |_| {
            nav.borrow_mut().current = loaf_core::trash::home_trash();
            populate_trash(&list, &nav, &location, &status_label);
        });
    }
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let location = location.clone();
        let status_label = status.clone();
        let parent = window.downgrade();
        empty_trash_button.connect_clicked(move |_| {
            let (Some(parent), true) = (parent.upgrade(), nav.borrow().trash_mode) else {
                status_label.set_text("Open Trash before emptying it");
                return;
            };
            let dialog = gtk::Dialog::builder()
                .transient_for(&parent)
                .modal(true)
                .title("Empty Trash?")
                .build();
            dialog.add_button("Cancel", gtk::ResponseType::Cancel);
            dialog.add_button("Delete Permanently", gtk::ResponseType::Accept);
            let message = gtk::Label::new(Some("All items in Trash will be permanently deleted. This cannot be undone."));
            message.set_wrap(true);
            message.set_margin_top(16);
            message.set_margin_bottom(16);
            message.set_margin_start(18);
            message.set_margin_end(18);
            dialog.content_area().append(&message);
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status_label.clone();
            dialog.connect_response(move |dialog, response| {
                dialog.close();
                if response != gtk::ResponseType::Accept {
                    return;
                }
                status.set_text("Emptying Trash…");
                let (sender, receiver) = std::sync::mpsc::channel::<Result<(), String>>();
                std::thread::spawn(move || {
                    let _ = sender.send(loaf_core::trash::empty_all().map_err(|error| error.to_string()));
                });
                let nav = nav.clone();
                let list = list.clone();
                let location = location.clone();
                let status = status.clone();
                gtk::glib::timeout_add_local(std::time::Duration::from_millis(45), move || {
                    match receiver.try_recv() {
                        Ok(Ok(())) => {
                            populate_trash(&list, &nav, &location, &status);
                            status.set_text("Trash emptied");
                            gtk::glib::ControlFlow::Break
                        }
                        Ok(Err(error)) => {
                            status.set_text(&format!("Could not empty Trash: {error}"));
                            gtk::glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            status.set_text("Empty Trash operation stopped unexpectedly");
                            gtk::glib::ControlFlow::Break
                        }
                    }
                });
            });
            dialog.present();
        });
    }
    {
        let nav = navigation.clone();
        let side = sidebar.clone();
        let entry = location.clone();
        let status_label = status.clone();
        bookmark_current.connect_clicked(move |_| {
            let (path, virtual_view) = {
                let state = nav.borrow();
                (state.current.clone(), state.trash_mode
                    || state.current.to_string_lossy().starts_with("archive://"))
            };
            if virtual_view || !path.is_dir() {
                status_label.set_text("Only real folders can be bookmarked");
                return;
            }
            let already = (0..side.observe_children().n_items()).any(|i| {
                side.row_at_index(i as i32)
                    .and_then(|row| row.tooltip_text())
                    .is_some_and(|value| value.as_str() == path.to_string_lossy().as_ref())
            });
            if already {
                status_label.set_text("This folder is already in the sidebar");
                return;
            }
            match loaf_core::xdg::add_bookmark(&path) {
                Ok(()) => {
                    let title = path.file_name().map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.to_string_lossy().to_string());
                    append_sidebar_place(&side, &entry, "folder-symbolic", &title, &path, true);
                    status_label.set_text("Folder bookmarked");
                }
                Err(error) => status_label.set_text(&format!("Could not bookmark folder: {error}")),
            }
        });
    }
    {
        let nav = navigation.clone();
        let side = sidebar.clone();
        let entry = location.clone();
        let status_label = status.clone();
        star_current.connect_clicked(move |_| {
            let (path, virtual_view) = {
                let state = nav.borrow();
                (state.current.clone(), state.trash_mode
                    || state.current.to_string_lossy().starts_with("archive://"))
            };
            if virtual_view || !path.is_dir() {
                status_label.set_text("Only real folders can be starred");
                return;
            }
            let starred = loaf_core::xdg::starred().iter().any(|item| item == &path);
            match loaf_core::xdg::set_starred(&path, !starred) {
                Ok(()) => {
                    if !starred {
                        let already = (0..side.observe_children().n_items()).any(|i| {
                            side.row_at_index(i as i32)
                                .and_then(|row| row.tooltip_text())
                                .is_some_and(|value| value.as_str() == path.to_string_lossy().as_ref())
                        });
                        if !already {
                            let title = path.file_name().map(|name| name.to_string_lossy().to_string())
                                .unwrap_or_else(|| path.to_string_lossy().to_string());
                            append_sidebar_place(&side, &entry, "starred-symbolic", &title, &path, false);
                        }
                        status_label.set_text("Folder added to Starred");
                    } else {
                        status_label.set_text("Folder removed from Starred");
                    }
                }
                Err(error) => status_label.set_text(&format!("Could not update Starred: {error}")),
            }
        });
    }
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let entry = location.clone();
        let status_label = status.clone();
        let query_entry = search.clone();
        let hidden = show_hidden.clone();
        let contents = search_contents.clone();
        let kind = search_kind.clone();
        let min_size = search_min_size.clone();
        let max_size = search_max_size.clone();
        let after_date = search_after.clone();
        let before_date = search_before.clone();
        let case_sensitive = search_case.clone();
        let regex = search_regex.clone();
        recursive_search_button.connect_clicked(move |_| {
            let query = query_entry.text().trim().to_string();
            let criteria = search_criteria(&kind, &min_size, &max_size, &after_date, &before_date, &case_sensitive, &regex);
            if query.is_empty() && !criteria.narrows() {
                status_label.set_text("Enter a search term or choose a search filter");
                return;
            }
            start_recursive_search(
                &query,
                hidden.is_active(),
                contents.is_active(),
                criteria,
                None,
                &nav,
                &list,
                &entry,
                &status_label,
            );
        });
    }

    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let entry = location.clone();
        let status_label = status.clone();
        let query_entry = search.clone();
        let hidden = show_hidden.clone();
        let contents = search_contents.clone();
        let kind = search_kind.clone();
        let min_size = search_min_size.clone();
        let max_size = search_max_size.clone();
        let after_date = search_after.clone();
        let before_date = search_before.clone();
        let case_sensitive = search_case.clone();
        let regex = search_regex.clone();
        let apply: Rc<dyn Fn(SavedSearch)> = Rc::new(move |saved| {
            query_entry.set_text(&saved.query);
            hidden.set_active(saved.show_hidden);
            contents.set_active(saved.contents);
            kind.set_selected(saved.kind);
            min_size.set_text(&saved.min_size);
            max_size.set_text(&saved.max_size);
            after_date.set_text(&saved.after_date);
            before_date.set_text(&saved.before_date);
            case_sensitive.set_active(saved.case_sensitive);
            regex.set_active(saved.regex);
            let criteria = search_criteria(&kind, &min_size, &max_size, &after_date, &before_date, &case_sensitive, &regex);
            start_recursive_search(&saved.query, saved.show_hidden, saved.contents, criteria, None, &nav, &list, &entry, &status_label);
        });
        let saved_searches_button = build_saved_search_menu(apply);
        toolbar.append(&saved_searches_button);
    }
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let entry = location.clone();
        let status_label = status.clone();
        let parent = window.downgrade();
        new_folder_button.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                show_create_folder_dialog(&parent, &nav, &list, &entry, &status_label);
            }
        });
    }
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let entry = location.clone();
        let status_label = status.clone();
        let parent = window.downgrade();
        new_file_button.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                show_create_file_dialog(&parent, &nav, &list, &entry, &status_label);
            }
        });
    }
    status.set_xalign(0.0);
    status.add_css_class("dim-label");
    status.set_margin_start(14);
    status.set_margin_end(14);
    status.set_margin_top(6);
    status.set_margin_bottom(8);

    {
        let nav = navigation.clone();
        let location_entry = location.clone();
        let list = file_list.clone();
        let status_label = status.clone();
        file_list.connect_row_activated(move |_, row| {
            let Some(name) = row.tooltip_text() else { return };
            let current = nav.borrow().current.clone();
            let target = if Path::new(name.as_str()).is_absolute() { PathBuf::from(name.as_str()) } else { entry_path(&current, name.as_str()) };
            if nav.borrow().trash_mode {
                if let Some(window) = list.root().and_downcast::<gtk::Window>() {
                    show_quick_look(&window, &target);
                }
            } else if parse_archive_location(&target).is_some() {
                if target.to_string_lossy().ends_with('/') {
                    navigate(&nav, &target, true);
                    location_entry.set_text(&target.to_string_lossy());
                    populate_files(&list, &target, &nav, &location_entry, &status_label);
                } else {
                    let password = parse_archive_location(&target).and_then(|(archive, _)| nav.borrow().archive_passwords.get(&archive).cloned()).unwrap_or_default();
                    open_archive_member(&target, &password, &status_label);
                }
            } else if loaf_core::archive::is_archive(&target) {
                let archive_root = archive_root_uri(&target);
                navigate(&nav, &archive_root, true);
                location_entry.set_text(&archive_root.to_string_lossy());
                populate_files(&list, &archive_root, &nav, &location_entry, &status_label);
            } else if target.is_dir() {
                navigate(&nav, &target, true);
                location_entry.set_text(&target.to_string_lossy());
                populate_files(&list, &target, &nav, &location_entry, &status_label);
            } else {
                let uri = gtk::gio::File::for_path(&target).uri();
                if let Err(error) = gtk::gio::AppInfo::launch_default_for_uri(
                    &uri,
                    None::<&gtk::gio::AppLaunchContext>,
                ) {
                    status_label.set_text(&format!("Could not open file: {error}"));
                }
            }
        });
    }


    {
        let nav = navigation.clone();
        let location_entry = location.clone();
        let list = file_list.clone();
        let status_label = status.clone();
        file_grid.connect_child_activated(move |_, child| {
            let Some(name) = child.tooltip_text() else { return };
            let current = nav.borrow().current.clone();
            let target = entry_path(&current, name.as_str());
            if nav.borrow().trash_mode {
                if let Some(window) = list.root().and_downcast::<gtk::Window>() {
                    show_quick_look(&window, &target);
                }
            } else if parse_archive_location(&target).is_some() {
                if target.to_string_lossy().ends_with('/') {
                    navigate(&nav, &target, true);
                    location_entry.set_text(&target.to_string_lossy());
                    populate_files(&list, &target, &nav, &location_entry, &status_label);
                } else {
                    let password = parse_archive_location(&target).and_then(|(archive, _)| nav.borrow().archive_passwords.get(&archive).cloned()).unwrap_or_default();
                    open_archive_member(&target, &password, &status_label);
                }
            } else if loaf_core::archive::is_archive(&target) {
                let archive_root = archive_root_uri(&target);
                navigate(&nav, &archive_root, true);
                location_entry.set_text(&archive_root.to_string_lossy());
                populate_files(&list, &archive_root, &nav, &location_entry, &status_label);
            } else if target.is_dir() {
                navigate(&nav, &target, true);
                location_entry.set_text(&target.to_string_lossy());
                populate_files(&list, &target, &nav, &location_entry, &status_label);
            } else {
                let uri = gtk::gio::File::for_path(&target).uri();
                if let Err(error) = gtk::gio::AppInfo::launch_default_for_uri(
                    &uri,
                    None::<&gtk::gio::AppLaunchContext>,
                ) {
                    status_label.set_text(&format!("Could not open file: {error}"));
                }
            }
        });
    }

    let main_area = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_area.set_width_request(280);
    main_area.append(&view_stack);
    main_area.append(&status);

    // The second pane has its own navigation/history and file-view state. It
    // deliberately reuses Loaf's scanner and row renderer, not the primary
    // pane's widgets or current-path state.
    let secondary_nav = Rc::new(RefCell::new(Navigation {
        current: home.clone(),
        view: {
            let mut view = FileViewState::default();
            view.set_presentation(Presentation::List);
            view
        },
        ..Default::default()
    }));
    if let Some(display) = gtk::gdk::Display::default() {
        let secondary_nav_for_clipboard = secondary_nav.clone();
        display.clipboard().connect_changed(move |system_clipboard| {
            if !is_loaf_file_clipboard(system_clipboard) {
                secondary_nav_for_clipboard.borrow_mut().cut_paths.clear();
            }
        });
    }
    let secondary_area = gtk::Box::new(gtk::Orientation::Vertical, 6);
    secondary_area.set_width_request(280);
    secondary_area.set_margin_start(8);
    secondary_area.set_margin_end(8);
    secondary_area.set_margin_top(8);
    let secondary_header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let secondary_back = icon_button("go-previous-symbolic", "Second pane: go back");
    let secondary_forward = icon_button("go-next-symbolic", "Second pane: go forward");
    let secondary_up = icon_button("go-up-symbolic", "Second pane: parent folder");
    let secondary_refresh = icon_button("view-refresh-symbolic", "Second pane: refresh");
    let secondary_match = gtk::Button::with_label("Match");
    secondary_match.set_tooltip_text(Some("Show the primary pane’s current folder here"));
    secondary_match.add_css_class("flat");
    let secondary_swap = gtk::Button::with_label("Swap");
    secondary_swap.set_tooltip_text(Some("Swap the folders and navigation histories between panes"));
    secondary_swap.add_css_class("flat");
    let secondary_hidden = gtk::ToggleButton::with_label("Hidden");
    secondary_hidden.set_tooltip_text(Some("Show hidden files in the second pane"));
    let secondary_backups = gtk::ToggleButton::with_label("Backups");
    secondary_backups.set_tooltip_text(Some("Show editor backup files in the second pane"));
    let secondary_sort = gtk::DropDown::from_strings(&["Name", "Modified", "Size", "Type"]);
    secondary_sort.set_tooltip_text(Some("Sort the second pane by"));
    secondary_sort.set_selected(0);
    let secondary_direction = gtk::ToggleButton::with_label("↑");
    secondary_direction.set_active(true);
    secondary_direction.set_tooltip_text(Some("Reverse sort direction"));
    let secondary_location = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text("Second pane location")
        .build();
    secondary_location.set_text(&home.to_string_lossy());
    secondary_header.append(&secondary_back);
    secondary_header.append(&secondary_forward);
    secondary_header.append(&secondary_up);
    secondary_header.append(&secondary_location);
    secondary_header.append(&secondary_refresh);
    let secondary_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let secondary_search = gtk::SearchEntry::builder()
        .placeholder_text("Search second pane")
        .hexpand(true)
        .build();
    secondary_search.set_width_request(150);
    secondary_toolbar.append(&secondary_search);
    let secondary_recursive_search = gtk::Button::with_label("Search Subfolders");
    secondary_recursive_search.set_tooltip_text(Some("Search the second pane folder and its subfolders"));
    secondary_toolbar.append(&secondary_recursive_search);
    let secondary_search_home = gtk::Button::with_label("Search Home");
    secondary_search_home.set_tooltip_text(Some("Search your home folder and its subfolders"));
    secondary_toolbar.append(&secondary_search_home);
    let secondary_search_contents = gtk::CheckButton::with_label("Contents");
    secondary_search_contents.set_tooltip_text(Some("Also search inside small text files"));
    secondary_toolbar.append(&secondary_search_contents);
    let (secondary_search_options_button, secondary_search_kind, secondary_search_min_size, secondary_search_max_size, secondary_search_after, secondary_search_before, secondary_search_case, secondary_search_regex) =
        build_search_options();
    secondary_toolbar.append(&secondary_search_options_button);
    let secondary_save_search_button = gtk::Button::with_label("Save Search");
    secondary_toolbar.append(&secondary_save_search_button);
    let secondary_copy_other = gtk::Button::with_label("Copy to Left");
    secondary_copy_other.set_tooltip_text(Some("Copy selected second-pane items to the primary pane"));
    let secondary_move_other = gtk::Button::with_label("Move to Left");
    secondary_move_other.set_tooltip_text(Some("Move selected second-pane items to the primary pane"));
    let secondary_new_folder = gtk::Button::with_label("New Folder");
    secondary_new_folder.set_tooltip_text(Some("Create a folder in the second pane (Ctrl+Shift+N)"));
    let secondary_new_file = gtk::Button::with_label("New File");
    secondary_new_file.set_tooltip_text(Some("Create a file in the second pane"));
    let secondary_batch_rename = gtk::Button::with_label("Batch Rename…");
    secondary_batch_rename.set_tooltip_text(Some("Batch rename selected items in the second pane"));
    secondary_toolbar.append(&secondary_copy_other);
    secondary_toolbar.append(&secondary_move_other);
    secondary_toolbar.append(&secondary_new_folder);
    secondary_toolbar.append(&secondary_new_file);
    let secondary_new_template = gtk::MenuButton::new();
    secondary_new_template.set_child(Some(&gtk::Label::new(Some("New from Template"))));
    secondary_new_template.set_tooltip_text(Some("Create a file from an XDG template in the second pane"));
    secondary_toolbar.append(&secondary_new_template);
    let secondary_scripts = gtk::MenuButton::new();
    secondary_scripts.set_child(Some(&gtk::Label::new(Some("Scripts"))));
    secondary_scripts.set_tooltip_text(Some("Run a script on selected second-pane items"));
    secondary_toolbar.append(&secondary_scripts);
    let secondary_copy = gtk::Button::with_label("Copy");
    let secondary_cut = gtk::Button::with_label("Cut");
    let secondary_paste = gtk::Button::with_label("Paste");
    secondary_copy.set_tooltip_text(Some("Copy selected second-pane items (Ctrl+C)"));
    secondary_cut.set_tooltip_text(Some("Cut selected second-pane items (Ctrl+X)"));
    secondary_paste.set_tooltip_text(Some("Paste into the second pane (Ctrl+V)"));
    secondary_toolbar.append(&secondary_copy);
    secondary_toolbar.append(&secondary_cut);
    secondary_toolbar.append(&secondary_paste);
    secondary_toolbar.append(&secondary_batch_rename);
    secondary_toolbar.append(&secondary_match);
    secondary_toolbar.append(&secondary_swap);
    secondary_toolbar.append(&secondary_hidden);
    secondary_toolbar.append(&secondary_backups);
    secondary_toolbar.append(&secondary_sort);
    secondary_toolbar.append(&secondary_direction);
    let secondary_columns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    secondary_columns.set_margin_start(12);
    secondary_columns.set_margin_end(12);
    secondary_columns.set_margin_top(4);
    secondary_columns.set_margin_bottom(4);
    let secondary_icon_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    secondary_icon_spacer.set_size_request(24, -1);
    secondary_columns.append(&secondary_icon_spacer);
    let secondary_name_heading = gtk::Label::new(Some("Name"));
    secondary_name_heading.set_xalign(0.0);
    secondary_name_heading.set_hexpand(true);
    secondary_name_heading.add_css_class("dim-label");
    secondary_name_heading.add_css_class("caption");
    secondary_columns.append(&secondary_name_heading);
    for (label, width, align) in [("Type", 90, 0.0), ("Modified", 125, 1.0), ("Size", 82, 1.0)] {
        let heading = gtk::Label::new(Some(label));
        heading.set_width_request(width);
        heading.set_xalign(align);
        heading.add_css_class("dim-label");
        heading.add_css_class("caption");
        secondary_columns.append(&heading);
    }
    let secondary_list_scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .build();
    let secondary_list = gtk::ListBox::new();
    secondary_list.add_css_class("boxed-list");
    secondary_list.set_selection_mode(gtk::SelectionMode::Multiple);
    secondary_list.set_activate_on_single_click(false);
    secondary_list_scroll.set_child(Some(&secondary_list));
    let secondary_status = gtk::Label::new(Some("Second pane is ready"));
    files_scroll.add_controller(current_folder_drop_target(&navigation, &file_list, &location, &status));
    grid_scroll.add_controller(current_folder_drop_target(&navigation, &file_list, &location, &status));
    secondary_list_scroll.add_controller(current_folder_drop_target(&secondary_nav, &secondary_list, &secondary_location, &secondary_status));
    attach_trash_drop_target(
        &sidebar_trash_button,
        &navigation, &file_list, &location, &status,
        &secondary_nav, &secondary_list, &secondary_location, &secondary_status,
    );
    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let entry = location.clone();
        let status_label = status.clone();
        let query_entry = search.clone();
        let hidden = show_hidden.clone();
        let contents = search_contents.clone();
        let kind = search_kind.clone();
        let min_size = search_min_size.clone();
        let max_size = search_max_size.clone();
        let after_date = search_after.clone();
        let before_date = search_before.clone();
        let case_sensitive = search_case.clone();
        let regex = search_regex.clone();
        let home = home.clone();
        search_home_button.connect_clicked(move |_| {
            let query = query_entry.text().trim().to_string();
            let criteria = search_criteria(&kind, &min_size, &max_size, &after_date, &before_date, &case_sensitive, &regex);
            if query.is_empty() && !criteria.narrows() {
                status_label.set_text("Enter a search term or choose a search filter");
                return;
            }
            start_recursive_search(&query, hidden.is_active(), contents.is_active(), criteria, Some(home.clone()), &nav, &list, &entry, &status_label);
        });
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let query_entry = secondary_search.clone();
        let hidden = secondary_hidden.clone();
        let contents = secondary_search_contents.clone();
        let kind = secondary_search_kind.clone();
        let min_size = secondary_search_min_size.clone();
        let max_size = secondary_search_max_size.clone();
        let after_date = secondary_search_after.clone();
        let before_date = secondary_search_before.clone();
        let case_sensitive = secondary_search_case.clone();
        let regex = secondary_search_regex.clone();
        let home = home.clone();
        secondary_search_home.connect_clicked(move |_| {
            let query = query_entry.text().trim().to_string();
            let criteria = search_criteria(&kind, &min_size, &max_size, &after_date, &before_date, &case_sensitive, &regex);
            if query.is_empty() && !criteria.narrows() {
                status_label.set_text("Enter a search term or choose a search filter");
                return;
            }
            start_recursive_search(&query, hidden.is_active(), contents.is_active(), criteria, Some(home.clone()), &nav, &list, &entry, &status_label);
        });
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let query_entry = secondary_search.clone();
        let hidden = secondary_hidden.clone();
        let contents = secondary_search_contents.clone();
        let kind = secondary_search_kind.clone();
        let min_size = secondary_search_min_size.clone();
        let max_size = secondary_search_max_size.clone();
        let after_date = secondary_search_after.clone();
        let before_date = secondary_search_before.clone();
        let case_sensitive = secondary_search_case.clone();
        let regex = secondary_search_regex.clone();
        secondary_recursive_search.connect_clicked(move |_| {
            let query = query_entry.text().trim().to_string();
            let criteria = search_criteria(&kind, &min_size, &max_size, &after_date, &before_date, &case_sensitive, &regex);
            if query.is_empty() && !criteria.narrows() {
                status_label.set_text("Enter a search term or choose a search filter");
                return;
            }
            start_recursive_search(
                &query,
                hidden.is_active(),
                contents.is_active(),
                criteria,
                None,
                &nav,
                &list,
                &entry,
                &status_label,
            );
        });
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let location_entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let parent = window.downgrade();
        secondary_batch_rename.connect_clicked(move |_| {
            let (items, searching) = {
                let state = nav.borrow();
                let selected = state.view.selected_paths();
                let items = state.view.entries().iter()
                    .filter(|entry| selected.contains(&PathBuf::from(&entry.path)))
                    .map(|entry| (PathBuf::from(&entry.path), entry.name.clone(), entry.is_dir))
                    .collect::<Vec<_>>();
                (items, state.recursive_search_active)
            };
            if searching {
                status_label.set_text("Finish recursive search before batch renaming");
                return;
            }
            if items.len() < 2 {
                status_label.set_text("Select at least two items to batch rename");
                return;
            }
            if let Some(parent) = parent.upgrade() {
                show_batch_rename_dialog(
                    parent.upcast_ref(),
                    &items,
                    &nav,
                    &list,
                    &location_entry,
                    &status_label,
                );
            }
        });
    }
    {
        let query = secondary_search.clone();
        let hidden = secondary_hidden.clone();
        let contents = secondary_search_contents.clone();
        let kind = secondary_search_kind.clone();
        let min_size = secondary_search_min_size.clone();
        let max_size = secondary_search_max_size.clone();
        let after_date = secondary_search_after.clone();
        let before_date = secondary_search_before.clone();
        let case_sensitive = secondary_search_case.clone();
        let regex = secondary_search_regex.clone();
        let parent = window.downgrade();
        let status_label = secondary_status.clone();
        secondary_save_search_button.connect_clicked(move |_| {
            let saved = SavedSearch {
                name: String::new(),
                query: query.text().to_string(),
                show_hidden: hidden.is_active(),
                contents: contents.is_active(),
                kind: kind.selected(),
                min_size: min_size.text().to_string(),
                max_size: max_size.text().to_string(),
                after_date: after_date.text().to_string(),
                before_date: before_date.text().to_string(),
                case_sensitive: case_sensitive.is_active(),
                regex: regex.is_active(),
            };
            if let Some(parent) = parent.upgrade() {
                show_save_search_dialog(parent.upcast_ref(), saved, &status_label);
            }
        });
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let query_entry = secondary_search.clone();
        let hidden = secondary_hidden.clone();
        let contents = secondary_search_contents.clone();
        let kind = secondary_search_kind.clone();
        let min_size = secondary_search_min_size.clone();
        let max_size = secondary_search_max_size.clone();
        let after_date = secondary_search_after.clone();
        let before_date = secondary_search_before.clone();
        let case_sensitive = secondary_search_case.clone();
        let regex = secondary_search_regex.clone();
        let apply: Rc<dyn Fn(SavedSearch)> = Rc::new(move |saved| {
            query_entry.set_text(&saved.query);
            hidden.set_active(saved.show_hidden);
            contents.set_active(saved.contents);
            kind.set_selected(saved.kind);
            min_size.set_text(&saved.min_size);
            max_size.set_text(&saved.max_size);
            after_date.set_text(&saved.after_date);
            before_date.set_text(&saved.before_date);
            case_sensitive.set_active(saved.case_sensitive);
            regex.set_active(saved.regex);
            let criteria = search_criteria(&kind, &min_size, &max_size, &after_date, &before_date, &case_sensitive, &regex);
            start_recursive_search(&saved.query, saved.show_hidden, saved.contents, criteria, None, &nav, &list, &entry, &status_label);
        });
        let saved_searches_button = build_saved_search_menu(apply);
        secondary_toolbar.append(&saved_searches_button);
    }
    secondary_status.set_xalign(0.0);
    secondary_status.add_css_class("dim-label");
    secondary_status.set_margin_start(8);
    secondary_status.set_margin_bottom(6);
    secondary_area.append(&secondary_header);
    secondary_area.append(&secondary_toolbar);
    secondary_area.append(&secondary_columns);
    secondary_area.append(&secondary_list_scroll);
    secondary_area.append(&secondary_status);
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let parent = window.downgrade();
        secondary_new_folder.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                show_create_folder_dialog(&parent, &nav, &list, &entry, &status_label);
            }
        });
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let parent = window.downgrade();
        secondary_new_file.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                show_create_file_dialog(&parent, &nav, &list, &entry, &status_label);
            }
        });
    }

    let pane_split = gtk::Paned::new(gtk::Orientation::Horizontal);
    pane_split.set_wide_handle(true);
    pane_split.set_resize_start_child(true);
    pane_split.set_resize_end_child(true);
    pane_split.set_shrink_start_child(true);
    pane_split.set_shrink_end_child(true);
    pane_split.set_start_child(Some(&main_area));
    pane_split.set_end_child(Some(&secondary_area));
    pane_split.set_position(455);
    secondary_area.set_visible(false);

    let tab_seed = Rc::new(RefCell::new(None::<(PathBuf, FileViewState)>));
    let split_initialized = Rc::new(Cell::new(false));
    {
        let primary_nav = navigation.clone();
        let secondary = secondary_nav.clone();
        let location_entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let initialized = split_initialized.clone();
        let area = secondary_area.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        split_toggle.connect_toggled(move |button| {
            let visible = button.is_active();
            button.set_label(if visible { "Hide Split" } else { "Split" });
            secondary.borrow_mut().split_visible = visible;
            area.set_visible(visible);
            if visible && !initialized.get() {
                let path = primary_nav.borrow().current.clone();
                {
                    let mut state = secondary.borrow_mut();
                    state.current = path.clone();
                    state.back.clear();
                    state.forward.clear();
                }
                location_entry.set_text(&path.to_string_lossy());
                initialized.set(true);
                populate_files(&list, &path, &secondary, &location_entry, &status_label);
            }
            update_navigation_buttons(&secondary, &back, &forward, &up);
        });
    }

    {
        let nav = secondary_nav.clone();
        let entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        secondary_location.connect_activate(move |input| {
            let raw = input.text().to_string();
            let path = if raw.eq_ignore_ascii_case("recent") || raw == "recent://" || raw.eq_ignore_ascii_case("starred") || raw == "starred://" {
                PathBuf::from(if raw.eq_ignore_ascii_case("starred") || raw == "starred://" { "starred://" } else { "recent://" })
            } else {
                PathBuf::from(raw)
            };
            if path == Path::new("recent://") || path == Path::new("starred://") || parse_archive_location(&path).is_some() || path.is_dir() {
                navigate(&nav, &path, true);
                populate_files(&list, &path, &nav, &entry, &status_label);
                update_navigation_buttons(&nav, &back, &forward, &up);
            } else {
                status_label.set_text("That folder does not exist or cannot be opened");
            }
        });
    }
    {
        let nav = secondary_nav.clone();
        let entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        secondary_list.connect_row_activated(move |_, row| {
            let Some(name) = row.tooltip_text() else { return };
            let path = entry_path(&nav.borrow().current, name.as_str());
            if parse_archive_location(&path).is_some() {
                if path.to_string_lossy().ends_with('/') {
                    navigate(&nav, &path, true);
                    entry.set_text(&path.to_string_lossy());
                    populate_files(&list, &path, &nav, &entry, &status_label);
                    update_navigation_buttons(&nav, &back, &forward, &up);
                } else {
                    let password = parse_archive_location(&path).and_then(|(archive, _)| nav.borrow().archive_passwords.get(&archive).cloned()).unwrap_or_default();
                    open_archive_member(&path, &password, &status_label);
                }
            } else if loaf_core::archive::is_archive(&path) {
                let archive_root = archive_root_uri(&path);
                navigate(&nav, &archive_root, true);
                entry.set_text(&archive_root.to_string_lossy());
                populate_files(&list, &archive_root, &nav, &entry, &status_label);
                update_navigation_buttons(&nav, &back, &forward, &up);
            } else if path.is_dir() {
                navigate(&nav, &path, true);
                entry.set_text(&path.to_string_lossy());
                populate_files(&list, &path, &nav, &entry, &status_label);
                update_navigation_buttons(&nav, &back, &forward, &up);
            } else {
                let uri = gtk::gio::File::for_path(&path).uri();
                if let Err(error) = gtk::gio::AppInfo::launch_default_for_uri(
                    &uri,
                    None::<&gtk::gio::AppLaunchContext>,
                ) {
                    status_label.set_text(&format!("Could not open file: {error}"));
                }
            }
        });
    }
    {
        let nav = secondary_nav.clone();
        let entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        secondary_back.connect_clicked(move |_| {
            let target = {
                let mut state = nav.borrow_mut();
                let current = state.current.clone();
                if let Some(path) = state.back.pop() {
                    state.forward.push(current);
                    Some(path)
                } else { None }
            };
            if let Some(path) = target {
                navigate(&nav, &path, false);
                entry.set_text(&path.to_string_lossy());
                populate_files(&list, &path, &nav, &entry, &status_label);
            }
            update_navigation_buttons(&nav, &back, &forward, &up);
        });
    }
    {
        let nav = secondary_nav.clone();
        let entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        secondary_forward.connect_clicked(move |_| {
            let target = {
                let mut state = nav.borrow_mut();
                let current = state.current.clone();
                if let Some(path) = state.forward.pop() {
                    state.back.push(current);
                    Some(path)
                } else { None }
            };
            if let Some(path) = target {
                navigate(&nav, &path, false);
                entry.set_text(&path.to_string_lossy());
                populate_files(&list, &path, &nav, &entry, &status_label);
            }
            update_navigation_buttons(&nav, &back, &forward, &up);
        });
    }
    {
        let nav = secondary_nav.clone();
        let entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        secondary_up.connect_clicked(move |_| {
            let parent = parent_location(&nav.borrow().current);
            if let Some(path) = parent {
                navigate(&nav, &path, true);
                entry.set_text(&path.to_string_lossy());
                populate_files(&list, &path, &nav, &entry, &status_label);
            }
            update_navigation_buttons(&nav, &back, &forward, &up);
        });
    }
    {
        let primary = navigation.clone();
        let nav = secondary_nav.clone();
        let entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        secondary_match.connect_clicked(move |_| {
            let path = primary.borrow().current.clone();
            {
                let mut state = nav.borrow_mut();
                state.back.clear();
                state.forward.clear();
            }
            navigate(&nav, &path, false);
            entry.set_text(&path.to_string_lossy());
            populate_files(&list, &path, &nav, &entry, &status_label);
            update_navigation_buttons(&nav, &back, &forward, &up);
        });
    }
    {
        let primary = navigation.clone();
        let nav = secondary_nav.clone();
        let entry = secondary_location.clone();
        let list = secondary_list.clone();
        let status_label = secondary_status.clone();
        let toggle = split_toggle.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        open_other_pane.connect_clicked(move |_| {
            let target = {
                let state = primary.borrow();
                state.view.entries().iter()
                    .find(|entry| state.view.is_selected(&entry.path))
                    .map(|entry| {
                        let path = PathBuf::from(&entry.path);
                        if entry.is_dir { path } else { path.parent().unwrap_or(&state.current).to_path_buf() }
                    })
                    .unwrap_or_else(|| state.current.clone())
            };
            toggle.set_active(true);
            navigate(&nav, &target, true);
            entry.set_text(&target.to_string_lossy());
            populate_files(&list, &target, &nav, &entry, &status_label);
            update_navigation_buttons(&nav, &back, &forward, &up);
            list.grab_focus();
        });
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let sort = secondary_sort.clone();
        let direction = secondary_direction.clone();
        let sort_for_apply = sort.clone();
        let direction_for_apply = direction.clone();
        let apply = move || {
            let items = {
                let mut state = nav.borrow_mut();
                let mut spec = state.view.sort().clone();
                spec.key = match sort_for_apply.selected() {
                    1 => "modified",
                    2 => "size",
                    3 => "type",
                    _ => "name",
                }.to_string();
                spec.ascending = direction_for_apply.is_active();
                state.view.set_sort(spec);
                state.view.entries().to_vec()
            };
            direction_for_apply.set_label(if direction_for_apply.is_active() { "↑" } else { "↓" });
            render_files(&list, items, &nav, &entry, &status_label);
        };
        let apply_dropdown = apply.clone();
        sort.connect_selected_notify(move |_| apply_dropdown());
        let apply_direction = apply.clone();
        direction.connect_toggled(move |_| apply_direction());
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        secondary_search.connect_search_changed(move |search| {
            let items = {
                let mut state = nav.borrow_mut();
                state.view.set_filter(&search.text());
                state.view.entries().to_vec()
            };
            render_files(&list, items, &nav, &entry, &status_label);
        });
    }
    {
        let source = navigation.clone();
        let target = secondary_nav.clone();
        let source_list = file_list.clone();
        let target_list = secondary_list.clone();
        let source_entry = location.clone();
        let target_entry = secondary_location.clone();
        let source_status = status.clone();
        let target_status = secondary_status.clone();
        copy_other_pane.connect_clicked(move |_| transfer_between_panes(&source, &target, &source_list, &target_list, &source_entry, &target_entry, &source_status, &target_status, false));
    }
    {
        let source = navigation.clone();
        let target = secondary_nav.clone();
        let source_list = file_list.clone();
        let target_list = secondary_list.clone();
        let source_entry = location.clone();
        let target_entry = secondary_location.clone();
        let source_status = status.clone();
        let target_status = secondary_status.clone();
        move_other_pane.connect_clicked(move |_| transfer_between_panes(&source, &target, &source_list, &target_list, &source_entry, &target_entry, &source_status, &target_status, true));
    }
    {
        let source = secondary_nav.clone();
        let target = navigation.clone();
        let source_list = secondary_list.clone();
        let target_list = file_list.clone();
        let source_entry = secondary_location.clone();
        let target_entry = location.clone();
        let source_status = secondary_status.clone();
        let target_status = status.clone();
        secondary_copy_other.connect_clicked(move |_| transfer_between_panes(&source, &target, &source_list, &target_list, &source_entry, &target_entry, &source_status, &target_status, false));
    }
    {
        let source = secondary_nav.clone();
        let target = navigation.clone();
        let source_list = secondary_list.clone();
        let target_list = file_list.clone();
        let source_entry = secondary_location.clone();
        let target_entry = location.clone();
        let source_status = secondary_status.clone();
        let target_status = status.clone();
        secondary_move_other.connect_clicked(move |_| transfer_between_panes(&source, &target, &source_list, &target_list, &source_entry, &target_entry, &source_status, &target_status, true));
    }
    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let hidden = secondary_hidden.clone();
        let backups = secondary_backups.clone();
        let hidden_for_apply = hidden.clone();
        let backups_for_apply = backups.clone();
        let apply = move || {
            let items = {
                let mut state = nav.borrow_mut();
                state.view.set_show_hidden(hidden_for_apply.is_active());
                state.view.set_show_backup(backups_for_apply.is_active());
                let visible: std::collections::HashSet<PathBuf> = state.view.visible_entries()
                    .map(|item| PathBuf::from(&item.path))
                    .collect();
                let selected = state.view.selected_paths().clone();
                for path in selected {
                    if !visible.contains(&path) {
                        state.view.deselect(path);
                    }
                }
                state.view.entries().to_vec()
            };
            render_files(&list, items, &nav, &entry, &status_label);
        };
        let apply_hidden = apply.clone();
        let apply_backups = apply.clone();
        secondary_hidden.connect_toggled(move |_| apply_hidden());
        secondary_backups.connect_toggled(move |_| apply_backups());
    }
    {
        let nav = secondary_nav.clone();
        let status_label = secondary_status.clone();
        secondary_list.connect_selected_rows_changed(move |list| {
            let rows = list.selected_rows();
            let count = rows.len();
            {
                let mut state = nav.borrow_mut();
                let visible_paths: Vec<PathBuf> = state.view.visible_entries()
                    .map(|entry| PathBuf::from(&entry.path))
                    .collect();
                for path in visible_paths {
                    state.view.deselect(path);
                }
                let current = state.current.clone();
                for row in &rows {
                    if let Some(name) = row.tooltip_text() {
                        state.view.select(entry_path(&current, name.as_str()));
                    }
                }
            }
            if count > 0 {
                status_label.set_text(&format!("{count} selected"));
            } else {
                let visible = nav.borrow().view.visible_entries().count();
                status_label.set_text(&format!("{visible} items"));
            }
        });
    }

    {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let search_entry = secondary_search.clone();
        let status_label = secondary_status.clone();
        let hidden_toggle = secondary_hidden.clone();
        let backup_toggle = secondary_backups.clone();
        let back_button = secondary_back.clone();
        let forward_button = secondary_forward.clone();
        let up_button = secondary_up.clone();
        let copy_other = secondary_copy_other.clone();
        let move_other = secondary_move_other.clone();
        let seed = tab_seed.clone();
        let parent_window = window.downgrade();
        let create_folder = secondary_new_folder.clone();
        let copy_clipboard = secondary_copy.clone();
        let cut_clipboard = secondary_cut.clone();
        let paste_clipboard = secondary_paste.clone();
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::n || key == gtk::gdk::Key::N)
            {
                create_folder.emit_clicked();
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::c || key == gtk::gdk::Key::C)
            {
                copy_other.emit_clicked();
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::m || key == gtk::gdk::Key::M)
            {
                move_other.emit_clicked();
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK) && key == gtk::gdk::Key::t {
                let state = nav.borrow();
                *seed.borrow_mut() = Some((state.current.clone(), state.view.clone()));
                return gtk::glib::Propagation::Proceed;
            }
            if modifiers.contains(gtk::gdk::ModifierType::ALT_MASK) && key == gtk::gdk::Key::Up {
                let parent = nav.borrow().current.parent().map(Path::to_path_buf);
                if let Some(path) = parent {
                    navigate(&nav, &path, true);
                    entry.set_text(&path.to_string_lossy());
                    populate_files(&list, &path, &nav, &entry, &status_label);
                    update_navigation_buttons(&nav, &back_button, &forward_button, &up_button);
                }
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::h || key == gtk::gdk::Key::H)
            {
                backup_toggle.set_active(!backup_toggle.is_active());
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && (key == gtk::gdk::Key::f || key == gtk::gdk::Key::F)
            {
                search_entry.grab_focus();
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && (key == gtk::gdk::Key::h || key == gtk::gdk::Key::H)
            {
                hidden_toggle.set_active(!hidden_toggle.is_active());
                return gtk::glib::Propagation::Stop;
            }
            let editing_text = parent_window.upgrade()
                .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>());
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK) && !editing_text {
                match key {
                    gtk::gdk::Key::c | gtk::gdk::Key::C => {
                        copy_clipboard.emit_clicked();
                        return gtk::glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::x | gtk::gdk::Key::X => {
                        cut_clipboard.emit_clicked();
                        return gtk::glib::Propagation::Stop;
                    }
                    gtk::gdk::Key::v | gtk::gdk::Key::V => {
                        paste_clipboard.emit_clicked();
                        return gtk::glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }
            if key == gtk::gdk::Key::F2 && !editing_text {
                let selected = nav.borrow().view.selected_paths().clone();
                if selected.len() == 1 {
                    if let (Some(parent), Some(path)) = (parent_window.upgrade(), selected.iter().next()) {
                        show_rename_dialog(&parent, path, &nav, &list, &entry, &status_label);
                    }
                }
                return gtk::glib::Propagation::Stop;
            }
            if key == gtk::gdk::Key::Delete
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && !editing_text
            {
                let selected: Vec<PathBuf> = nav.borrow().view.selected_paths().iter().cloned().collect();
                if let Some(parent) = parent_window.upgrade() {
                    show_permanent_delete_dialog(parent.upcast_ref(), selected, &nav, &list, &entry, &status_label);
                }
                return gtk::glib::Propagation::Stop;
            }
            if key == gtk::gdk::Key::Delete && !editing_text {
                let (in_trash, selected) = {
                    let state = nav.borrow();
                    (state.trash_mode, state.view.selected_paths().iter().cloned().collect::<Vec<_>>())
                };
                if in_trash {
                    if let Some(parent) = parent_window.upgrade() {
                        show_permanent_delete_dialog(parent.upcast_ref(), selected, &nav, &list, &entry, &status_label);
                    }
                } else if let Some(target) = selected.first() {
                    trash_selected(target, &nav, &list, &entry, &status_label);
                }
                // Never fall through to the window shortcut handler: it
                // would otherwise act on the primary pane's selection.
                return gtk::glib::Propagation::Stop;
            }
            if key == gtk::gdk::Key::space && !editing_text {
                let target = selected_preview_path(&nav);
                if let (Some(parent), Some(path)) = (parent_window.upgrade(), target) {
                    show_quick_look(&parent, &path);
                }
                // Do not let the window-level handler preview the primary
                // pane when Space was pressed in an empty secondary pane.
                return gtk::glib::Propagation::Stop;
            }
            if key == gtk::gdk::Key::F5 {
                let path = nav.borrow().current.clone();
                populate_files(&list, &path, &nav, &entry, &status_label);
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK) && key == gtk::gdk::Key::l {
                entry.grab_focus();
                entry.select_region(0, -1);
                return gtk::glib::Propagation::Stop;
            }
            if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
                && key == gtk::gdk::Key::a
                && !editing_text
            {
                let (selected, current) = {
                    let mut state = nav.borrow_mut();
                    state.view.select_visible();
                    (state.view.selected_paths().clone(), state.current.clone())
                };
                sync_list_selection(&list, &selected, &current);
                return gtk::glib::Propagation::Stop;
            }
            if key == gtk::gdk::Key::Escape {
                nav.borrow_mut().view.clear_selection();
                list.unselect_all();
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
        secondary_area.add_controller(keys);
    }

    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&sidebar)
        .build();
    content.set_start_child(Some(&sidebar_scroll));
    content.set_end_child(Some(&pane_split));
    content.set_position(210);

    root.append(&header);
    root.append(&toolbar);

    let refresh_secondary_view = {
        let nav = secondary_nav.clone();
        let list = secondary_list.clone();
        let entry = secondary_location.clone();
        let status_label = secondary_status.clone();
        let search_entry = secondary_search.clone();
        let hidden = secondary_hidden.clone();
        let backups = secondary_backups.clone();
        let sort = secondary_sort.clone();
        let direction = secondary_direction.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        let split = split_toggle.clone();
        move || {
            let state = nav.borrow();
            let current = state.current.clone();
            let filter = state.view.filter().to_string();
            let show_hidden = state.view.show_hidden();
            let show_backups = state.view.show_backup();
            let spec = state.view.sort().clone();
            let split_visible = state.split_visible;
            back.set_sensitive(!state.back.is_empty());
            forward.set_sensitive(!state.forward.is_empty());
            up.set_sensitive(parent_location(&current).is_some());
            drop(state);
            split.set_active(split_visible);
            entry.set_text(&current.to_string_lossy());
            if search_entry.text().as_str() != filter {
                search_entry.set_text(&filter);
            }
            hidden.set_active(show_hidden);
            backups.set_active(show_backups);
            sort.set_selected(match spec.key.as_str() {
                "modified" => 1,
                "size" => 2,
                "type" => 3,
                _ => 0,
            });
            direction.set_active(spec.ascending);
            direction.set_label(if spec.ascending { "↑" } else { "↓" });
            populate_files(&list, &current, &nav, &entry, &status_label);
        }
    };

    let refresh_view = {
        let nav = navigation.clone();
        let list = file_list.clone();
        let location_entry = location.clone();
        let status_label = status.clone();
        let search_entry = search.clone();
        let hidden = show_hidden.clone();
        let backups = show_backups.clone();
        let sort = sort_by.clone();
        let folder_order = folder_order.clone();
        let direction = sort_direction.clone();
        let grid_button = grid_view_button.clone();
        let list_button = list_view_button.clone();
        let back = back_button.clone();
        let forward = forward_button.clone();
        let up = up_button.clone();
        move || {
            let state = nav.borrow();
            let current = state.current.clone();
            let filter = state.view.filter().to_string();
            let show_hidden_value = state.view.show_hidden();
            let show_backup_value = state.view.show_backup();
            let spec = state.view.sort().clone();
            let presentation = state.view.presentation();
            back.set_sensitive(!state.back.is_empty());
            forward.set_sensitive(!state.forward.is_empty());
            up.set_sensitive(current.parent().is_some());
            drop(state);
            location_entry.set_text(&current.to_string_lossy());
            if search_entry.text().as_str() != filter { search_entry.set_text(&filter); }
            hidden.set_active(show_hidden_value);
            backups.set_active(show_backup_value);
            sort.set_selected(match spec.key.as_str() { "modified" => 1, "size" => 2, "type" => 3, _ => 0 });
            folder_order.set_selected(match spec.folders.as_str() { "last" => 1, "mixed" => 2, _ => 0 });
            direction.set_active(spec.ascending);
            direction.set_label(if spec.ascending { "Ascending" } else { "Descending" });
            match presentation {
                Presentation::Grid => grid_button.set_active(true),
                Presentation::List => list_button.set_active(true),
            }
            populate_files(&list, &current, &nav, &location_entry, &status_label);
        }
    };

    {
        let primary = navigation.clone();
        let secondary = secondary_nav.clone();
        let primary_location = location.clone();
        let secondary_entry = secondary_location.clone();
        let secondary_list_widget = secondary_list.clone();
        let secondary_status_label = secondary_status.clone();
        let refresh_primary = refresh_view.clone();
        let back = secondary_back.clone();
        let forward = secondary_forward.clone();
        let up = secondary_up.clone();
        secondary_swap.connect_clicked(move |_| {
            let (primary_path, secondary_path) = {
                let mut left = primary.borrow_mut();
                let mut right = secondary.borrow_mut();
                std::mem::swap(&mut left.current, &mut right.current);
                std::mem::swap(&mut left.back, &mut right.back);
                std::mem::swap(&mut left.forward, &mut right.forward);
                // View preferences belong to each pane; only clear selection
                // because the folder occupying that pane has changed.
                left.view.clear_selection();
                right.view.clear_selection();
                if left.active_tab < left.tabs.len() {
                    let index = left.active_tab;
                    left.tabs[index] = left.current.clone();
                    left.tab_back[index] = left.back.clone();
                    left.tab_forward[index] = left.forward.clone();
                    left.tab_views[index] = left.view.clone();
                    if let Some(label) = left.tab_labels.get(index) {
                        label.set_text(&tab_title(&left.current));
                    }
                }
                if right.active_tab < right.tabs.len() {
                    let index = right.active_tab;
                    right.tabs[index] = right.current.clone();
                    right.tab_back[index] = right.back.clone();
                    right.tab_forward[index] = right.forward.clone();
                    right.tab_views[index] = right.view.clone();
                }
                (left.current.clone(), right.current.clone())
            };
            primary_location.set_text(&primary_path.to_string_lossy());
            secondary_entry.set_text(&secondary_path.to_string_lossy());
            refresh_primary();
            populate_files(
                &secondary_list_widget,
                &secondary_path,
                &secondary,
                &secondary_entry,
                &secondary_status_label,
            );
            update_navigation_buttons(&secondary, &back, &forward, &up);
        });
    }


    // Tabs keep separate folder locations while reusing the file view widgets.
    // Switching tabs never creates another window.
    let tab_strip = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    tab_strip.set_margin_start(12);
    tab_strip.set_margin_end(12);
    tab_strip.set_margin_top(4);
    tab_strip.set_margin_bottom(6);
    let tab_buttons = Rc::new(RefCell::new(Vec::<gtk::Button>::new()));
    let tabs_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .hexpand(true)
        .build();
    let tabs_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    tabs_scroll.set_child(Some(&tabs_box));
    tab_strip.append(&tabs_scroll);
    let add_tab = gtk::Button::with_label("+");
    add_tab.set_tooltip_text(Some("New tab (Ctrl+T)"));
    tab_strip.append(&add_tab);

    let initial_tab = gtk::Button::new();
    let initial_tab_label = gtk::Label::new(Some("Home"));
    initial_tab_label.set_max_width_chars(22);
    initial_tab_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    initial_tab.set_child(Some(&initial_tab_label));
    initial_tab.set_tooltip_text(Some("Home · middle-click to close"));
    initial_tab.add_css_class("pill");
    initial_tab.add_css_class("suggested-action");
    tabs_box.prepend(&initial_tab);
    tab_buttons.borrow_mut().push(initial_tab.clone());
    navigation.borrow_mut().tab_labels.push(initial_tab_label);
    {
        let nav = navigation.clone();
        let buttons = tab_buttons.clone();
        let refresh = refresh_view.clone();
        let secondary = secondary_nav.clone();
        let refresh_secondary = refresh_secondary_view.clone();
        initial_tab.connect_clicked(move |_| {
            switch_tab_by_id(&nav, &secondary, &buttons, 1, &refresh, &refresh_secondary);
        });
        add_tab_middle_click_close(
            &initial_tab, navigation.clone(), secondary_nav.clone(), tabs_box.clone(), tab_buttons.clone(),
            1, refresh_view.clone(), refresh_secondary_view.clone(),
        );
    }
    {
        let nav = navigation.clone();
        let secondary = secondary_nav.clone();
        let strip = tabs_box.clone();
        let buttons = tab_buttons.clone();
        let refresh = refresh_view.clone();
        let refresh_secondary = refresh_secondary_view.clone();
        let seed = tab_seed.clone();
        add_tab.connect_clicked(move |_| {
            let (target, mut inherited_view) = seed.borrow_mut().take().unwrap_or_else(|| {
                let state = nav.borrow();
                (state.current.clone(), state.view.clone())
            });
            inherited_view.clear_selection();
            let (index, tab_id) = {
                let mut state = nav.borrow_mut();
                let tab_id = state.next_tab_id;
                state.next_tab_id = state.next_tab_id.saturating_add(1);
                state.tabs.push(target.clone());
                state.tab_back.push(Vec::new());
                state.tab_forward.push(Vec::new());
                state.tab_views.push(inherited_view);
                let secondary_snapshot = SecondarySnapshot::from_navigation(&secondary.borrow());
                let active_index = state.active_tab;
                state.tab_secondary[active_index] = secondary_snapshot.clone();
                state.tab_secondary.push(secondary_snapshot);
                state.tab_ids.push(tab_id);
                state.active_tab = state.tabs.len() - 1;
                state.back.clear();
                state.forward.clear();
                (state.active_tab, tab_id)
            };
            let button = gtk::Button::new();
            let tab_label = gtk::Label::new(Some(&tab_title(&target)));
            tab_label.set_max_width_chars(22);
            tab_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            button.set_child(Some(&tab_label));
            button.set_tooltip_text(Some("Middle-click to close tab"));
            button.add_css_class("pill");
            nav.borrow_mut().tab_labels.push(tab_label);
            let nav_for_button = nav.clone();
            let secondary_for_button = secondary.clone();
            let buttons_for_button = buttons.clone();
            let refresh_for_button = refresh.clone();
            let refresh_secondary_for_button = refresh_secondary.clone();
            button.connect_clicked(move |_| {
                switch_tab_by_id(
                    &nav_for_button,
                    &secondary_for_button,
                    &buttons_for_button,
                    tab_id,
                    &refresh_for_button,
                    &refresh_secondary_for_button,
                );
            });
            add_tab_middle_click_close(
                &button, nav.clone(), secondary.clone(), strip.clone(), buttons.clone(), tab_id,
                refresh.clone(), refresh_secondary.clone(),
            );
            strip.insert_child_after(&button, buttons.borrow().last());
            buttons.borrow_mut().push(button);
            set_active_tab_button(&buttons, index);
            refresh();
        });
    }
    root.append(&tab_strip);
    root.append(&content);
    window.set_content(Some(&root));
    // Bookmark and XDG-place rows are folder destinations just like directory
    // cards. Install these controllers after the widget tree is rooted so the
    // drop handler can safely resolve the owning window.
    let mut sidebar_child = sidebar.first_child();
    while let Some(child) = sidebar_child {
        sidebar_child = child.next_sibling();
        if let Ok(row) = child.clone().downcast::<gtk::ListBoxRow>() {
            if let Some(raw_path) = row.tooltip_text() {
                let path = PathBuf::from(raw_path.as_str());
                if path.is_dir() {
                    row.add_controller(folder_drop_target(
                        &path, &navigation, &file_list, &location, &status,
                    ));
                }
            }
        }
    }


    {
        let list = file_list.clone();
        let status_label = status.clone();
        let search_entry = search.clone();
        let hidden_toggle = show_hidden.clone();
        let backup_toggle = show_backups.clone();
        let grid = file_grid.clone();
        let nav = navigation.clone();
        let apply = move || {
            let query = search_entry.text().to_string();
            let reveal_hidden = hidden_toggle.is_active();
            let reveal_backups = backup_toggle.is_active();
            let (current, total, visible_paths) = {
                let mut state = nav.borrow_mut();
                state.view.set_filter(&query);
                state.view.set_show_hidden(reveal_hidden);
                state.view.set_show_backup(reveal_backups);
                let paths = state.view.visible_entries()
                    .map(|entry| PathBuf::from(&entry.path))
                    .collect::<std::collections::HashSet<_>>();
                (state.current.clone(), state.view.entries().len(), paths)
            };
            let mut visible = 0usize;
            let mut child = list.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() else { continue };
                if row.widget_name() == "empty-state" {
                    row.set_visible(visible_paths.is_empty() && total > 0);
                    continue;
                }
                let Some(name) = row.tooltip_text() else { continue };
                let matches = visible_paths.contains(&entry_path(&current, name.as_str()));
                row.set_visible(matches);
                if matches { visible += 1; }
            }
            let mut grid_child = grid.first_child();
            while let Some(widget) = grid_child {
                grid_child = widget.next_sibling();
                let Some(card) = widget.downcast_ref::<gtk::FlowBoxChild>() else { continue };
                if card.widget_name() == "empty-state" {
                    card.set_visible(visible_paths.is_empty() && total > 0);
                    continue;
                }
                let Some(name) = card.tooltip_text() else { continue };
                card.set_visible(visible_paths.contains(&entry_path(&current, name.as_str())));
            }
            if query.trim().is_empty() {
                let selected = nav.borrow().view.selected_paths().clone();
                sync_list_selection(&list, &selected, &current);
                sync_grid_selection(&grid, &selected, &current);
            }

            let selected_count = nav.borrow().view.selected_count();
            let summary = if selected_count > 0 {
                format!("{selected_count} selected")
            } else if total == 0 {
                "This folder is empty".to_string()
            } else if visible == 0 && total > 0 && !query.trim().is_empty() {
                "No matching files".to_string()
            } else if query.trim().is_empty() && visible == 0 && total > 0 {
                "No visible items — try Show Hidden or Show Backups".to_string()
            } else if query.trim().is_empty() {
                format!("{visible} items")
            } else {
                format!("{visible} of {total} items")
            };
            status_label.set_text(&summary);
        };
        let apply_search = apply.clone();
        let apply_hidden = apply.clone();
        search.connect_search_changed(move |_| apply_search());
        show_hidden.connect_toggled(move |_| apply_hidden());
        show_backups.connect_toggled(move |_| apply());
    }


    {
        let status_label = status.clone();
        let preview = preview_button.clone();
        let nav = navigation.clone();
        file_grid.connect_selected_children_changed(move |grid| {
            let children = grid.selected_children();
            let count = children.len();
            preview.set_sensitive(count > 0);
            {
                let mut state = nav.borrow_mut();
                let current = state.current.clone();
                let visible_paths: Vec<PathBuf> = state.view.visible_entries()
                    .map(|entry| PathBuf::from(&entry.path))
                    .collect();
                for path in visible_paths {
                    state.view.deselect(path);
                }
                for child in &children {
                    if let Some(name) = child.tooltip_text() {
                        state.view.select(entry_path(&current, name.as_str()));
                    }
                }
            }
            if count > 0 {
                status_label.set_text(&format!("{count} selected"));
            } else {
                let mut visible = 0usize;
                let mut child = grid.first_child();
                while let Some(widget) = child {
                    child = widget.next_sibling();
                    if widget.is_visible() { visible += 1; }
                }
                status_label.set_text(&format!("{visible} items"));
            }
        });
    }

    {
        let status_label = status.clone();
        let preview = preview_button.clone();
        let nav = navigation.clone();
        file_list.connect_selected_rows_changed(move |list| {
            let rows = list.selected_rows();
            let count = rows.len();
            preview.set_sensitive(count > 0);
            {
                let mut state = nav.borrow_mut();
                let current = state.current.clone();
                let visible_paths: Vec<PathBuf> = state.view.visible_entries()
                    .map(|entry| PathBuf::from(&entry.path))
                    .collect();
                for path in visible_paths {
                    state.view.deselect(path);
                }
                for row in &rows {
                    if let Some(name) = row.tooltip_text() {
                        state.view.select(entry_path(&current, name.as_str()));
                    }
                }
            }
            if count > 0 {
                status_label.set_text(&format!("{count} selected"));
            } else {
                let mut visible = 0usize;
                let mut child = list.first_child();
                while let Some(widget) = child {
                    child = widget.next_sibling();
                    if widget.is_visible() { visible += 1; }
                }
                status_label.set_text(&format!("{visible} items"));
            }
        });
    }

    {
        let nav = navigation.clone();
        let refresh = refresh_view.clone();
        back_button.connect_clicked(move |_| {
            let target = {
                let mut state = nav.borrow_mut();
                let current = state.current.clone();
                if let Some(previous) = state.back.pop() {
                    state.forward.push(current);
                    Some(previous)
                } else {
                    None
                }
            };
            if let Some(path) = target {
                {
                    let mut state = nav.borrow_mut();
                    state.current = path.clone();
                    let active = state.active_tab;
                    if active < state.tabs.len() { state.tabs[active] = path.clone(); }
                    if let Some(label) = state.tab_labels.get(active) {
                        label.set_text(&tab_title(&path));
                    }
                }
                refresh();
            }
        });
    }
    {
        let nav = navigation.clone();
        let refresh = refresh_view.clone();
        forward_button.connect_clicked(move |_| {
            let target = {
                let mut state = nav.borrow_mut();
                let current = state.current.clone();
                if let Some(next) = state.forward.pop() {
                    state.back.push(current);
                    Some(next)
                } else {
                    None
                }
            };
            if let Some(path) = target {
                {
                    let mut state = nav.borrow_mut();
                    state.current = path.clone();
                    let active = state.active_tab;
                    if active < state.tabs.len() { state.tabs[active] = path.clone(); }
                    if let Some(label) = state.tab_labels.get(active) {
                        label.set_text(&tab_title(&path));
                    }
                }
                refresh();
            }
        });
    }
    {
        let nav = navigation.clone();
        let refresh = refresh_view.clone();
        up_button.connect_clicked(move |_| {
            let parent = nav.borrow().current.parent().map(Path::to_path_buf);
            if let Some(path) = parent {
                navigate(&nav, &path, true);
                refresh();
            }
        });
    }
    {
        let refresh = refresh_view.clone();
        refresh_button.connect_clicked(move |_| refresh());
    }
    {
        let nav = navigation.clone();
        let refresh = refresh_view.clone();
        let status_label = status.clone();
        location.connect_activate(move |entry| {
            let raw = entry.text().to_string();
            let path = if raw.eq_ignore_ascii_case("recent") || raw == "recent://" {
                PathBuf::from("recent://")
            } else {
                PathBuf::from(raw)
            };
            if path == Path::new("recent://") || parse_archive_location(&path).is_some() || path.is_dir() {
                navigate(&nav, &path, true);
                refresh();
            } else {
                status_label.set_text("That folder does not exist or cannot be opened");
            }
        });
    }


    {
        let nav = navigation.clone();
        let list = file_list.clone();
        let location_entry = location.clone();
        let status_label = status.clone();
        let sort_dropdown = sort_by.clone();
        let folder_dropdown = folder_order.clone();
        let direction = sort_direction.clone();
        let apply_sort = move || {
            let key = match sort_dropdown.selected() {
                1 => "modified",
                2 => "size",
                3 => "type",
                _ => "name",
            };
            let mut spec = nav.borrow().view.sort().clone();
            spec.key = key.to_string();
            spec.ascending = direction.is_active();
            spec.folders = match folder_dropdown.selected() {
                1 => "last",
                2 => "mixed",
                _ => "first",
            }.to_string();
            nav.borrow_mut().view.set_sort(spec);
            let items = nav.borrow().view.entries().to_vec();
            render_files(&list, items, &nav, &location_entry, &status_label);
            direction.set_label(if direction.is_active() { "Ascending" } else { "Descending" });
        };
        let apply_for_dropdown = apply_sort.clone();
        let apply_for_folder_order = apply_sort.clone();
        sort_by.connect_selected_notify(move |_| apply_for_dropdown());
        folder_order.connect_selected_notify(move |_| apply_for_folder_order());
        sort_direction.connect_toggled(move |_| apply_sort());
    }

    // Familiar file-manager shortcuts. Keep them on the window so they
    // work regardless of which child widget currently owns focus.
    let keys = gtk::EventControllerKey::new();
    {
        let location_entry = location.clone();
        let search_entry = search.clone();
        let hidden_toggle = show_hidden.clone();
        let backup_toggle = show_backups.clone();
        let nav = navigation.clone();
        let refresh = refresh_view.clone();
        let list = file_list.clone();
        let grid = file_grid.clone();
        let parent_window = window.downgrade();
        let status_label = status.clone();
        let add_tab_shortcut = add_tab.clone();
        let tab_buttons_shortcut = tab_buttons.clone();
        let tab_strip_shortcut = tabs_box.clone();
        let close_buttons_shortcut = tab_buttons.clone();
        let close_refresh = refresh_view.clone();
        let close_secondary_refresh = refresh_secondary_view.clone();
        let close_secondary_nav = secondary_nav.clone();
        let reorder_strip = tabs_box.clone();
        let reorder_buttons = tab_buttons.clone();
        let split_toggle_shortcut = split_toggle.clone();
        let copy_other_shortcut = copy_other_pane.clone();
        let move_other_shortcut = move_other_pane.clone();
        let copy_clipboard = copy_button.clone();
        let cut_clipboard = cut_button.clone();
        let paste_clipboard = paste_button.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let control = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            if control && key == gtk::gdk::Key::w {
                let active_id = {
                    let state = nav.borrow();
                    state.tab_ids.get(state.active_tab).copied()
                };
                if let Some(tab_id) = active_id {
                    close_tab_by_id(&nav, &close_secondary_nav, &tab_strip_shortcut, &close_buttons_shortcut,
                        tab_id, &close_refresh, &close_secondary_refresh);
                }
                gtk::glib::Propagation::Stop
            } else if control && key == gtk::gdk::Key::t {
                add_tab_shortcut.emit_clicked();
                gtk::glib::Propagation::Stop
            } else if control
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::Page_Up || key == gtk::gdk::Key::Page_Down)
            {
                let delta = if key == gtk::gdk::Key::Page_Up { -1 } else { 1 };
                move_active_tab(&nav, &reorder_strip, &reorder_buttons, delta);
                gtk::glib::Propagation::Stop
            } else if control && (key == gtk::gdk::Key::Page_Up || key == gtk::gdk::Key::Page_Down) {
                let (active, count) = (nav.borrow().active_tab, tab_buttons_shortcut.borrow().len());
                if count > 1 {
                    let next = if key == gtk::gdk::Key::Page_Up {
                        (active + count - 1) % count
                    } else {
                        (active + 1) % count
                    };
                    let button = tab_buttons_shortcut.borrow().get(next).cloned();
                    if let Some(button) = button { button.emit_clicked(); }
                }
                gtk::glib::Propagation::Stop
            } else if control && key == gtk::gdk::Key::l {
                location_entry.grab_focus();
                location_entry.select_region(0, -1);
                gtk::glib::Propagation::Stop
            } else if control && key == gtk::gdk::Key::f {
                search_entry.grab_focus();
                gtk::glib::Propagation::Stop
            } else if control
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::c || key == gtk::gdk::Key::C)
            {
                copy_other_shortcut.emit_clicked();
                gtk::glib::Propagation::Stop
            } else if control
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::m || key == gtk::gdk::Key::M)
            {
                move_other_shortcut.emit_clicked();
                gtk::glib::Propagation::Stop
            } else if control
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::s || key == gtk::gdk::Key::S)
            {
                split_toggle_shortcut.set_active(!split_toggle_shortcut.is_active());
                gtk::glib::Propagation::Stop
            } else if control
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::n || key == gtk::gdk::Key::N)
            {
                new_folder_button.emit_clicked();
                gtk::glib::Propagation::Stop
            } else if control
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && (key == gtk::gdk::Key::h || key == gtk::gdk::Key::H)
            {
                backup_toggle.set_active(!backup_toggle.is_active());
                gtk::glib::Propagation::Stop
            } else if control
                && (key == gtk::gdk::Key::h || key == gtk::gdk::Key::H)
            {
                hidden_toggle.set_active(!hidden_toggle.is_active());
                gtk::glib::Propagation::Stop
            } else if control
                && !parent_window.upgrade()
                    .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                    .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>())
                && matches!(key, gtk::gdk::Key::c | gtk::gdk::Key::C)
            {
                copy_clipboard.emit_clicked();
                gtk::glib::Propagation::Stop
            } else if control
                && !parent_window.upgrade()
                    .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                    .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>())
                && matches!(key, gtk::gdk::Key::x | gtk::gdk::Key::X)
            {
                cut_clipboard.emit_clicked();
                gtk::glib::Propagation::Stop
            } else if control
                && !parent_window.upgrade()
                    .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                    .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>())
                && matches!(key, gtk::gdk::Key::v | gtk::gdk::Key::V)
            {
                paste_clipboard.emit_clicked();
                gtk::glib::Propagation::Stop
            } else if control
                && key == gtk::gdk::Key::a
                && !parent_window.upgrade()
                    .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                    .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>())
            {
                nav.borrow_mut().view.select_visible();
                list.select_all();
                grid.select_all();
                gtk::glib::Propagation::Stop
            } else if key == gtk::gdk::Key::Escape {
                nav.borrow_mut().view.clear_selection();
                list.unselect_all();
                grid.unselect_all();
                gtk::glib::Propagation::Stop
            } else if key == gtk::gdk::Key::F2
                && !parent_window.upgrade()
                    .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                    .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>())
            {
                let selected = nav.borrow().view.selected_paths().clone();
                if selected.len() == 1 {
                    if let (Some(parent), Some(path)) = (parent_window.upgrade(), selected.iter().next()) {
                        show_rename_dialog(&parent, path, &nav, &list, &location_entry, &status_label);
                    }
                }
                gtk::glib::Propagation::Stop
            } else if key == gtk::gdk::Key::Delete
                && modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK)
                && !parent_window.upgrade()
                    .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                    .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>())
            {
                let selected: Vec<PathBuf> = nav.borrow().view.selected_paths().iter().cloned().collect();
                if let Some(parent) = parent_window.upgrade() {
                    show_permanent_delete_dialog(parent.upcast_ref(), selected, &nav, &list, &location_entry, &status_label);
                }
                gtk::glib::Propagation::Stop
            } else if key == gtk::gdk::Key::Delete
                && !parent_window.upgrade()
                    .and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent))
                    .is_some_and(|focus| focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>())
            {
                let (in_trash, selected) = {
                    let state = nav.borrow();
                    (state.trash_mode, state.view.selected_paths().iter().cloned().collect::<Vec<_>>())
                };
                if in_trash {
                    if let Some(parent) = parent_window.upgrade() {
                        show_permanent_delete_dialog(parent.upcast_ref(), selected, &nav, &list, &location_entry, &status_label);
                    }
                    gtk::glib::Propagation::Stop
                } else if let Some(target) = selected.first() {
                    trash_selected(target, &nav, &list, &location_entry, &status_label);
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            } else if key == gtk::gdk::Key::space
                && !parent_window.upgrade().and_then(|parent| gtk::prelude::GtkWindowExt::focus(&parent)).is_some_and(|focus| {
                    focus.is::<gtk::Entry>() || focus.is::<gtk::SearchEntry>()
                })
            {
                let target = selected_preview_path(&nav);
                if let (Some(parent), Some(path)) = (parent_window.upgrade(), target) {
                    show_quick_look(&parent, &path);
                    gtk::glib::Propagation::Stop
                } else {
                    gtk::glib::Propagation::Proceed
                }
            } else if key == gtk::gdk::Key::F5 {
                refresh();
                gtk::glib::Propagation::Stop
            } else if modifiers.contains(gtk::gdk::ModifierType::ALT_MASK)
                && key == gtk::gdk::Key::Up
            {
                let parent = nav.borrow().current.parent().map(Path::to_path_buf);
                if let Some(path) = parent {
                    navigate(&nav, &path, true);
                    refresh();
                }
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        });
    }
    window.add_controller(keys);

    zoom_scale.connect_value_changed({
        let primary_nav = navigation.clone();
        let secondary_nav = secondary_nav.clone();
        let primary_list = file_list.clone();
        let secondary_list = secondary_list.clone();
        let primary_location = location.clone();
        let secondary_location = secondary_location.clone();
        let primary_status = status.clone();
        let secondary_status = secondary_status.clone();
        move |scale| {
            let zoom = scale.value();
            set_navigation_zoom(&primary_nav, zoom);
            set_navigation_zoom(&secondary_nav, zoom);
            let primary_path = primary_nav.borrow().current.clone();
            let primary_entries = primary_nav.borrow().view.entries().to_vec();
            render_files(&primary_list, primary_entries, &primary_nav, &primary_location, &primary_status);
            let secondary_path = secondary_nav.borrow().current.clone();
            let secondary_entries = secondary_nav.borrow().view.entries().to_vec();
            render_files(&secondary_list, secondary_entries, &secondary_nav, &secondary_location, &secondary_status);
            let _ = (primary_path, secondary_path);
        }
    });

    configure_template_menu(&new_template_button, &window, &navigation, &file_list, &location, &status);
    configure_template_menu(&secondary_new_template, &window, &secondary_nav, &secondary_list, &secondary_location, &secondary_status);
    configure_scripts_menu(&scripts_button, &navigation, &status);
    configure_scripts_menu(&secondary_scripts, &secondary_nav, &secondary_status);

    {
        let nav = navigation.clone();
        let other_nav = secondary_nav.clone();
        let clipboard = file_clipboard.clone();
        let status_label = status.clone();
        copy_button.connect_clicked(move |_| {
            copy_selection_to_clipboard(&nav, &other_nav, &clipboard, false, &status_label);
        });
    }
    {
        let nav = navigation.clone();
        let other_nav = secondary_nav.clone();
        let clipboard = file_clipboard.clone();
        let status_label = status.clone();
        cut_button.connect_clicked(move |_| {
            copy_selection_to_clipboard(&nav, &other_nav, &clipboard, true, &status_label);
        });
    }
    {
        let nav = navigation.clone();
        let secondary = secondary_nav.clone();
        let list = file_list.clone();
        let secondary_list = secondary_list.clone();
        let entry = location.clone();
        let secondary_entry = secondary_location.clone();
        let status_label = status.clone();
        let secondary_status_label = secondary_status.clone();
        let clipboard = file_clipboard.clone();
        let parent = window.downgrade();
        paste_button.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                paste_clipboard_into(parent.upcast_ref(), &clipboard, &nav, &list, &entry, &status_label,
                    &secondary, &secondary_list, &secondary_entry, &secondary_status_label);
            }
        });
    }
    {
        let nav = secondary_nav.clone();
        let other_nav = navigation.clone();
        let clipboard = file_clipboard.clone();
        let status_label = secondary_status.clone();
        secondary_copy.connect_clicked(move |_| {
            copy_selection_to_clipboard(&nav, &other_nav, &clipboard, false, &status_label);
        });
    }
    {
        let nav = secondary_nav.clone();
        let other_nav = navigation.clone();
        let clipboard = file_clipboard.clone();
        let status_label = secondary_status.clone();
        secondary_cut.connect_clicked(move |_| {
            copy_selection_to_clipboard(&nav, &other_nav, &clipboard, true, &status_label);
        });
    }
    {
        let nav = navigation.clone();
        let secondary = secondary_nav.clone();
        let list = file_list.clone();
        let secondary_list = secondary_list.clone();
        let entry = location.clone();
        let secondary_entry = secondary_location.clone();
        let status_label = status.clone();
        let secondary_status_label = secondary_status.clone();
        let clipboard = file_clipboard.clone();
        let parent = window.downgrade();
        secondary_paste.connect_clicked(move |_| {
            if let Some(parent) = parent.upgrade() {
                paste_clipboard_into(parent.upcast_ref(), &clipboard, &secondary, &secondary_list, &secondary_entry,
                    &secondary_status_label, &nav, &list, &entry, &status_label);
            }
        });
    }

    refresh_view();
    window.present();
}


const MAX_IMAGE_PREVIEW_BYTES: u64 = 32 * 1024 * 1024;

fn is_previewable_image(name: &str) -> bool {
    matches!(
        listing::extension(name).as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff"
    )
}

const QUICK_LOOK_TEXT_BYTES: u64 = 256 * 1024;

fn decode_text_preview(bytes: &[u8], total_len: u64) -> Result<(String, bool), &'static str> {
    if bytes.iter().take(8192).any(|byte| *byte == 0) {
        return Err("This file appears to contain binary data");
    }
    let mut end = bytes.len();
    if let Err(error) = std::str::from_utf8(bytes) {
        if error.error_len().is_none() {
            end = error.valid_up_to();
        }
    }
    Ok((String::from_utf8_lossy(&bytes[..end]).into_owned(), total_len > QUICK_LOOK_TEXT_BYTES))
}

fn read_text_preview(path: &Path) -> Result<(String, bool), String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let total_len = file.metadata().map_err(|error| error.to_string())?.len();
    let mut bytes = Vec::with_capacity(QUICK_LOOK_TEXT_BYTES.min(total_len) as usize);
    file.take(QUICK_LOOK_TEXT_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    decode_text_preview(&bytes, total_len).map_err(str::to_string)
}

fn is_previewable_text(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "readme" | "license" | "copying" | "authors" | "changelog" | "makefile"
            | "dockerfile" | "containerfile" | "gitignore" | "gitattributes"
            | "gitmodules" | "editorconfig" | "meson.build" | "cmakelists.txt"
    ) || matches!(
        listing::extension(name).as_str(),
        "txt" | "md" | "markdown" | "rs" | "toml" | "json" | "yaml" | "yml"
            | "xml" | "css" | "js" | "ts" | "py" | "sh" | "log" | "csv"
            | "ini" | "conf" | "html" | "c" | "cpp" | "h" | "hpp"
    )
}

fn trash_selected(
    target: &Path,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let targets: Vec<PathBuf> = {
        let state = nav.borrow();
        if state.view.selected_paths().contains(target) {
            state.view.selected_paths().iter().cloned().collect()
        } else {
            vec![target.to_path_buf()]
        }
    };
    if targets.iter().any(|path| path.to_string_lossy().starts_with("archive://")) {
        status.set_text("Extract archive members before moving them to Trash");
        return;
    }
    let total = targets.len();
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let processed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let current = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let worker_cancelled = cancelled.clone();
    let worker_processed = processed.clone();
    let worker_current = current.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut moved = 0usize;
        let mut failed = 0usize;
        let mut first_error = None;
        for path in targets {
            if worker_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            if let Ok(mut name) = worker_current.lock() {
                *name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
            }
            match loaf_core::trash::trash(&path) {
                Ok(_) => moved += 1,
                Err(error) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(format!("{}: {error}", path.display()));
                    }
                }
            }
            worker_processed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let was_cancelled = worker_cancelled.load(std::sync::atomic::Ordering::Relaxed);
        let _ = sender.send((moved, failed, first_error, was_cancelled));
    });

    let progress_window = gtk::Window::builder()
        .title("Moving items to Trash")
        .default_width(400)
        .modal(true)
        .deletable(false)
        .build();
    if let Some(parent) = status.root().and_then(|root| root.downcast::<gtk::Window>().ok()) {
        progress_window.set_transient_for(Some(&parent));
    }
    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    progress_box.set_margin_top(18);
    progress_box.set_margin_bottom(18);
    progress_box.set_margin_start(18);
    progress_box.set_margin_end(18);
    let title = gtk::Label::new(Some(&format!("Moving {total} item(s) to Trash")));
    title.set_xalign(0.0);
    let detail = gtk::Label::new(Some("Preparing…"));
    detail.set_xalign(0.0);
    detail.add_css_class("dim-label");
    let progress = gtk::ProgressBar::new();
    progress.set_show_text(true);
    let cancel = gtk::Button::with_label("Cancel");
    cancel.set_halign(gtk::Align::End);
    {
        let cancelled = cancelled.clone();
        cancel.connect_clicked(move |button| {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            button.set_sensitive(false);
            button.set_label("Cancelling…");
        });
    }
    progress_box.append(&title);
    progress_box.append(&detail);
    progress_box.append(&progress);
    progress_box.append(&cancel);
    progress_window.set_child(Some(&progress_box));
    progress_window.present();

    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        let count = processed.load(std::sync::atomic::Ordering::Relaxed);
        progress.set_fraction(if total == 0 { 1.0 } else { count as f64 / total as f64 });
        progress.set_text(Some(&format!("{count} / {total}")));
        let name = current.lock().ok().map(|value| value.clone()).unwrap_or_default();
        if !name.is_empty() {
            detail.set_text(&format!("Current item: {name}"));
        }
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            detail.set_text("Finishing the current item; remaining items will be left untouched…");
        }
        match receiver.try_recv() {
            Ok((moved, failed, first_error, was_cancelled)) => {
                if moved > 0 {
                    let current_path = nav.borrow().current.clone();
                    populate_files(&list, &current_path, &nav, &location, &status);
                }
                let summary = if was_cancelled {
                    format!("Moved {moved} of {total} items to Trash before cancellation; {failed} failed")
                } else if failed == 0 {
                    if moved == 1 { "Moved 1 item to Trash".to_string() }
                    else { format!("Moved {moved} items to Trash") }
                } else {
                    format!("Moved {moved} of {total} items to Trash; {failed} failed")
                };
                if let Some(error) = first_error {
                    status.set_text(&format!("{summary}. First error: {error}"));
                } else {
                    status.set_text(&summary);
                }
                progress_window.close();
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("The Trash operation stopped unexpectedly");
                progress_window.close();
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn selected_preview_path(nav: &Rc<RefCell<Navigation>>) -> Option<PathBuf> {
    let state = nav.borrow();
    let selected = state.view.visible_entries()
        .find(|entry| state.view.selected_paths().contains(Path::new(&entry.path)))
        .map(|entry| PathBuf::from(&entry.path));
    selected
}

fn archive_preview_passwords() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, String>> {
    static PASSWORDS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, String>>> =
        std::sync::OnceLock::new();
    PASSWORDS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn archive_preview_password(archive: &Path) -> String {
    archive_preview_passwords().lock().ok()
        .and_then(|passwords| passwords.get(archive).cloned())
        .unwrap_or_default()
}

fn remember_archive_preview_password(archive: &Path, password: String) {
    if let Ok(mut passwords) = archive_preview_passwords().lock() {
        passwords.insert(archive.to_path_buf(), password);
    }
}

fn preview_archive_member(parent: &gtk::Window, uri: &Path) {
    let Some((archive_path, member)) = parse_archive_location(uri) else { return };
    let password = archive_preview_password(&archive_path);
    preview_archive_member_with_password(parent, archive_path, member, password);
}

fn preview_archive_member_with_password(
    parent: &gtk::Window,
    archive_path: PathBuf,
    member: String,
    password_value: String,
) {
    static NEXT_PREVIEW_ID: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_PREVIEW_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let output_dir = std::env::temp_dir().join(format!("loaf-archive-preview-{}-{id}", std::process::id()));
    let progress = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title("Preparing Preview…")
        .default_width(320)
        .default_height(100)
        .build();
    let label = gtk::Label::new(Some("Extracting archive member…"));
    label.set_margin_top(18);
    label.set_margin_bottom(18);
    label.set_margin_start(18);
    label.set_margin_end(18);
    progress.set_child(Some(&label));
    progress.present();
    let (sender, receiver) = std::sync::mpsc::channel();
    let archive_for_worker = archive_path.clone();
    let member_for_worker = member.clone();
    let output_dir_for_worker = output_dir.clone();
    std::thread::spawn(move || {
        let result = std::fs::create_dir_all(&output_dir_for_worker)
            .map_err(|error| loaf_core::archive::ArchiveError::Failed(error.to_string()))
            .and_then(|_| loaf_core::archive::extract_member(
                &archive_for_worker,
                &member_for_worker,
                &output_dir_for_worker,
                &password_value,
            ));
        let _ = sender.send(result);
    });
    let parent = parent.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        match receiver.try_recv() {
            Ok(Ok(output)) => {
                progress.close();
                show_quick_look_internal(&parent, &output, true);
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(loaf_core::archive::ArchiveError::NeedPassword)) => {
                progress.close();
                let _ = std::fs::remove_dir_all(&output_dir);
                let dialog = gtk::Dialog::builder()
                    .transient_for(&parent)
                    .modal(true)
                    .title("Archive Password")
                    .build();
                dialog.add_button("Cancel", gtk::ResponseType::Cancel);
                dialog.add_button("Open", gtk::ResponseType::Accept);
                let password = gtk::PasswordEntry::new();
                password.set_show_peek_icon(true);
                password.set_placeholder_text(Some("Enter archive password"));
                password.set_margin_top(12);
                password.set_margin_bottom(12);
                password.set_margin_start(12);
                password.set_margin_end(12);
                dialog.content_area().append(&password);
                let archive = archive_path.clone();
                let member = member.clone();
                let parent = parent.clone();
                dialog.connect_response(move |dialog, response| {
                    if response == gtk::ResponseType::Accept {
                        let value = password.text().to_string();
                        if value.is_empty() { return; }
                        dialog.close();
                        remember_archive_preview_password(&archive, value.clone());
                        preview_archive_member_with_password(&parent, archive.clone(), member.clone(), value);
                    } else {
                        dialog.close();
                    }
                });
                dialog.present();
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                progress.close();
                let _ = std::fs::remove_dir_all(&output_dir);
                let dialog = gtk::Dialog::builder()
                    .transient_for(&parent)
                    .modal(true)
                    .title("Preview Unavailable")
                    .build();
                dialog.add_button("Close", gtk::ResponseType::Close);
                let message = gtk::Label::new(Some(&format!("Could not preview this archive member: {error:?}")));
                message.set_wrap(true);
                message.set_margin_top(16);
                message.set_margin_bottom(16);
                message.set_margin_start(16);
                message.set_margin_end(16);
                dialog.content_area().append(&message);
                dialog.connect_response(|dialog, _| dialog.close());
                dialog.present();
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                progress.close();
                let _ = std::fs::remove_dir_all(&output_dir);
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn archive_preview_children(
    entries: &[loaf_core::archive::Entry],
    directory: &str,
) -> Vec<loaf_core::archive::Entry> {
    let normalized = directory.trim_matches('/');
    let prefix = if normalized.is_empty() { String::new() } else { format!("{normalized}/") };
    let mut visible: Vec<_> = entries.iter().filter_map(|entry| {
        let relative = entry.path.strip_prefix(&prefix)?;
        if relative.is_empty() || relative.contains('/') { return None; }
        Some(entry.clone())
    }).collect();
    visible.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir)
            .then_with(|| a.path.rsplit('/').next().unwrap_or(&a.path).to_lowercase()
                .cmp(&b.path.rsplit('/').next().unwrap_or(&b.path).to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    visible
}

fn render_archive_preview_directory(
    list: &gtk::ListBox,
    entries: Rc<Vec<loaf_core::archive::Entry>>,
    current: Rc<RefCell<String>>,
    breadcrumb: &gtk::Label,
    status: &gtk::Label,
    up: gtk::Button,
    archive: PathBuf,
    parent: gtk::Window,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let directory = current.borrow().clone();
    breadcrumb.set_text(if directory.is_empty() { "Archive root" } else { &directory });
    up.set_sensitive(!directory.is_empty());
    let visible = archive_preview_children(entries.as_ref(), &directory);
    for entry in visible.iter().cloned() {
        let name = entry.path.rsplit('/').next().unwrap_or(&entry.path);
        let label = if entry.is_dir {
            format!("▸  {name}")
        } else {
            let size = if entry.size >= 1024 * 1024 {
                format!("{:.1} MiB", entry.size as f64 / (1024.0 * 1024.0))
            } else if entry.size >= 1024 {
                format!("{:.0} KiB", entry.size as f64 / 1024.0)
            } else {
                format!("{} B", entry.size)
            };
            format!("{name}    {size}")
        };
        let button = gtk::Button::new();
        button.set_halign(gtk::Align::Fill);
        button.set_hexpand(true);
        button.add_css_class("flat");
        button.set_tooltip_text(Some(&entry.path));
        let row_content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row_content.set_margin_start(8);
        row_content.set_margin_end(8);
        row_content.set_margin_top(3);
        row_content.set_margin_bottom(3);
        let icon = gtk::Image::from_icon_name(if entry.is_dir { "folder-symbolic" } else { "text-x-generic-symbolic" });
        icon.set_pixel_size(20);
        let name_label = gtk::Label::new(Some(&label));
        name_label.set_xalign(0.0);
        name_label.set_hexpand(true);
        name_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        row_content.append(&icon);
        row_content.append(&name_label);
        button.set_child(Some(&row_content));
        let row = gtk::ListBoxRow::new();
        row.set_child(Some(&button));
        list.append(&row);
        if entry.is_dir {
            let list = list.clone();
            let entries = entries.clone();
            let current = current.clone();
            let breadcrumb = breadcrumb.clone();
            let status = status.clone();
            let up = up.clone();
            let archive = archive.clone();
            let parent = parent.clone();
            button.connect_clicked(move |_| {
                *current.borrow_mut() = entry.path.clone();
                render_archive_preview_directory(&list, entries.clone(), current.clone(), &breadcrumb, &status, up.clone(), archive.clone(), parent.clone());
            });
        } else {
            let archive = archive.clone();
            let parent = parent.clone();
            button.connect_clicked(move |_| {
                let uri = archive_member_uri(&archive, &entry.path, false);
                show_quick_look(&parent, &uri);
            });
        }
    }
    status.set_text(&format!("{} item(s)", visible.len()));
}

fn load_archive_preview_entries(
    archive: PathBuf,
    password_value: String,
    list: gtk::ListBox,
    breadcrumb: gtk::Label,
    status: gtk::Label,
    up: gtk::Button,
    parent: gtk::Window,
    current: Rc<RefCell<String>>,
    entries_state: Rc<RefCell<Option<Rc<Vec<loaf_core::archive::Entry>>>>>,
) {
    status.set_text("Reading archive contents…");
    let (sender, receiver) = std::sync::mpsc::channel();
    let archive_for_worker = archive.clone();
    std::thread::spawn(move || {
        let result = loaf_core::archive::list(&archive_for_worker, &password_value);
        let _ = sender.send(result);
    });
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
        match receiver.try_recv() {
            Ok(Ok(entries)) => {
                let entries = Rc::new(loaf_core::archive::with_implied_dirs(entries));
                *entries_state.borrow_mut() = Some(entries.clone());
                render_archive_preview_directory(
                    &list, entries, current.clone(), &breadcrumb, &status,
                    up.clone(), archive.clone(), parent.clone(),
                );
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(loaf_core::archive::ArchiveError::NeedPassword)) => {
                let dialog = gtk::Dialog::builder()
                    .transient_for(&parent)
                    .modal(true)
                    .title("Archive Password")
                    .build();
                dialog.add_button("Cancel", gtk::ResponseType::Cancel);
                dialog.add_button("Open", gtk::ResponseType::Accept);
                let password = gtk::PasswordEntry::new();
                password.set_show_peek_icon(true);
                password.set_placeholder_text(Some("Enter archive password"));
                password.set_margin_top(12);
                password.set_margin_bottom(12);
                password.set_margin_start(12);
                password.set_margin_end(12);
                dialog.content_area().append(&password);
                let archive = archive.clone();
                let list = list.clone();
                let breadcrumb = breadcrumb.clone();
                let status = status.clone();
                let up = up.clone();
                let parent = parent.clone();
                let current = current.clone();
                let entries_state = entries_state.clone();
                dialog.connect_response(move |dialog, response| {
                    if response == gtk::ResponseType::Accept {
                        let value = password.text().to_string();
                        if value.is_empty() {
                            status.set_text("Enter the archive password");
                            return;
                        }
                        dialog.close();
                        remember_archive_preview_password(&archive, value.clone());
                        load_archive_preview_entries(
                            archive.clone(), value, list.clone(), breadcrumb.clone(),
                            status.clone(), up.clone(), parent.clone(), current.clone(),
                            entries_state.clone(),
                        );
                    } else {
                        dialog.close();
                        status.set_text("Archive preview cancelled");
                    }
                });
                dialog.present();
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                status.set_text(&format!("Could not read archive: {error}"));
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("Archive listing stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn append_archive_preview(body: &gtk::Box, archive: &Path, parent: &gtk::Window) {
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let up = gtk::Button::with_label("Up");
    up.set_sensitive(false);
    let breadcrumb = gtk::Label::new(Some("Archive root"));
    breadcrumb.set_xalign(0.0);
    breadcrumb.set_hexpand(true);
    toolbar.append(&up);
    toolbar.append(&breadcrumb);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&list)
        .build();
    let status = gtk::Label::new(Some("Reading archive contents…"));
    status.add_css_class("dim-label");
    status.set_halign(gtk::Align::Start);
    body.append(&toolbar);
    body.append(&scroll);
    body.append(&status);
    let current = Rc::new(RefCell::new(String::new()));
    let entries_state: Rc<RefCell<Option<Rc<Vec<loaf_core::archive::Entry>>>>> = Rc::new(RefCell::new(None));
    {
        let entries_state = entries_state.clone();
        let current = current.clone();
        let list = list.clone();
        let breadcrumb = breadcrumb.clone();
        let status = status.clone();
        let up_for_signal = up.clone();
        let up_for_render = up.clone();
        let archive = archive.to_path_buf();
        let parent = parent.clone();
        up_for_signal.connect_clicked(move |_| {
            let Some(entries) = entries_state.borrow().clone() else { return };
            let directory = current.borrow().clone();
            if directory.is_empty() { return; }
            let parent_directory = Path::new(&directory).parent().unwrap_or(Path::new(""));
            *current.borrow_mut() = parent_directory.to_string_lossy().to_string();
            render_archive_preview_directory(
                &list, entries, current.clone(), &breadcrumb, &status,
                up_for_render.clone(), archive.clone(), parent.clone(),
            );
        });
    }
    load_archive_preview_entries(
        archive.to_path_buf(), archive_preview_password(archive), list, breadcrumb, status, up,
        parent.clone(), current, entries_state,
    );
}

fn append_image_preview(body: &gtk::Box, path: &Path) {
    let file = gtk::gio::File::for_path(path);
    let texture = match gtk::gdk::Texture::from_file(&file) {
        Ok(texture) => texture,
        Err(error) => {
            append_quick_look_fallback(body, path, &format!("Image preview unavailable: {error}"));
            return;
        }
    };
    let natural_width = texture.width().max(1);
    let natural_height = texture.height().max(1);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_halign(gtk::Align::Center);
    let zoom_out = gtk::Button::with_label("−");
    zoom_out.set_tooltip_text(Some("Zoom out"));
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.add_css_class("numeric");
    let zoom_in = gtk::Button::with_label("+");
    zoom_in.set_tooltip_text(Some("Zoom in"));
    let zoom_reset = gtk::Button::with_label("100%");
    zoom_reset.set_tooltip_text(Some("Reset image size"));
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_label);
    toolbar.append(&zoom_in);
    toolbar.append(&zoom_reset);

    let picture = gtk::Picture::new();
    picture.set_paintable(Some(&texture));
    picture.set_can_shrink(false);
    picture.set_keep_aspect_ratio(true);
    picture.set_halign(gtk::Align::Center);
    picture.set_valign(gtk::Align::Start);
    picture.set_size_request(natural_width, natural_height);
    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&picture)
        .build();
    body.append(&toolbar);
    body.append(&scroll);
    let scale = Rc::new(Cell::new(1.0f64));
    let apply_zoom = {
        let picture = picture.clone();
        let label = zoom_label.clone();
        let scale = scale.clone();
        move || {
            let value = scale.get();
            picture.set_size_request(
                ((natural_width as f64 * value).round() as i32).max(1),
                ((natural_height as f64 * value).round() as i32).max(1),
            );
            label.set_text(&format!("{}%", (value * 100.0).round() as u32));
        }
    };
    {
        let scale = scale.clone();
        let apply = apply_zoom.clone();
        zoom_out.connect_clicked(move |_| {
            scale.set((scale.get() - 0.1).max(0.1));
            apply();
        });
    }
    {
        let scale = scale.clone();
        let apply = apply_zoom.clone();
        zoom_in.connect_clicked(move |_| {
            scale.set((scale.get() + 0.1).min(5.0));
            apply();
        });
    }
    zoom_reset.connect_clicked(move |_| {
        scale.set(1.0);
        apply_zoom();
    });
}

fn preview_mime_type(path: &Path) -> String {
    use std::io::Read;
    let mut sample = [0u8; 16 * 1024];
    let length = std::fs::File::open(path)
        .and_then(|mut file| file.read(&mut sample))
        .unwrap_or(0);
    let (content_type, _) = gtk::gio::content_type_guess(Some(path), Some(&sample[..length]));
    gtk::gio::content_type_get_mime_type(&content_type)
        .map(|mime| mime.to_string())
        .unwrap_or_default()
}

fn show_quick_look(parent: &impl IsA<gtk::Window>, path: &Path) {
    show_quick_look_internal(parent, path, false);
}

fn show_quick_look_internal(parent: &impl IsA<gtk::Window>, path: &Path, back_to_archive: bool) {
    if parse_archive_location(path).is_some() {
        preview_archive_member(parent.upcast_ref(), path);
        return;
    }
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("Preview");
    let preview = gtk::Window::builder()
        .title(name)
        .transient_for(parent)
        .default_width(760)
        .default_height(560)
        .build();

    if let Some(directory) = path.ancestors().find(|directory| {
        directory.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("loaf-archive-preview-"))
    }) {
        let cleanup = directory.to_path_buf();
        preview.connect_close_request(move |_| {
            let _ = std::fs::remove_dir_all(&cleanup);
            gtk::glib::Propagation::Proceed
        });
    }

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = gtk::HeaderBar::new();
    let title = gtk::Label::new(Some(name));
    title.add_css_class("title");
    title.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    header.set_title_widget(Some(&title));
    if back_to_archive {
        let back = gtk::Button::with_label("Back to Archive");
        back.set_icon_name("go-previous-symbolic");
        back.set_tooltip_text(Some("Return to the archive preview"));
        let preview = preview.downgrade();
        let parent_window = parent.upcast_ref::<gtk::Window>().downgrade();
        back.connect_clicked(move |_| {
            if let Some(preview) = preview.upgrade() {
                preview.close();
            }
            if let Some(parent) = parent_window.upgrade() {
                parent.present();
            }
        });
        header.pack_start(&back);
    }
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.set_tooltip_text(Some("Close preview"));
    {
        let preview = preview.downgrade();
        close.connect_clicked(move |_| {
            if let Some(preview) = preview.upgrade() {
                preview.close();
            }
        });
    }
    header.pack_end(&close);
    root.append(&header);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(18);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    body.set_vexpand(true);

    let extension = listing::extension(name);
    let mime = preview_mime_type(path);
    let is_archive = loaf_core::archive::is_archive(path);
    let is_pdf = extension == "pdf";
    let is_epub = extension == "epub";
    let is_office = is_office_preview_extension(&extension);
    let is_markdown = matches!(extension.as_str(), "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdwn" | "mdx" | "rmd" | "qmd");
    let is_gif = extension == "gif" || mime == "image/gif";
    let is_audio = listing::is_audio_ext(&extension) || mime.starts_with("audio/");
    let is_video = !is_audio && !is_gif && (
        listing::is_video_file(path)
            || (mime.starts_with("video/") && !matches!(extension.as_str(), "ts" | "mts"))
    );
    if is_archive {
        append_archive_preview(&body, path, &preview);
    } else if is_pdf {
        append_pdf_preview(&body, path);
    } else if is_epub {
        append_epub_preview(&body, path);
    } else if is_office {
        append_office_preview(&body, path);
    } else if is_markdown {
        match std::fs::read_to_string(path) {
            Ok(contents) if contents.len() <= 1024 * 1024 => append_markdown_preview(&body, path, &contents),
            Ok(_) => append_quick_look_fallback(&body, path, "Markdown preview is limited to files up to 1 MiB"),
            Err(_) => append_quick_look_fallback(&body, path, "Markdown preview is unavailable"),
        }
    } else if is_audio || is_video || is_gif {
        append_media_preview(&body, path, is_audio, is_gif);
    } else {
        let image_file = is_previewable_image(name) || mime.starts_with("image/");
    if image_file && std::fs::metadata(path).is_ok_and(|meta| meta.len() <= MAX_IMAGE_PREVIEW_BYTES) {
        append_image_preview(&body, path);
    } else {
        let text_file = is_previewable_text(name);
        if text_file {
            match read_text_preview(path) {
                Ok((contents, truncated)) => {
                    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    toolbar.set_halign(gtk::Align::Center);
                    let zoom_out = gtk::Button::with_label("−");
                    let zoom_label = gtk::Label::new(Some("100%"));
                    zoom_label.add_css_class("numeric");
                    let zoom_in = gtk::Button::with_label("+");
                    let zoom_reset = gtk::Button::with_label("Reset");
                    toolbar.append(&zoom_out);
                    toolbar.append(&zoom_label);
                    toolbar.append(&zoom_in);
                    toolbar.append(&zoom_reset);
                    let text = gtk::TextView::new();
                    text.set_editable(false);
                    text.set_cursor_visible(false);
                    text.set_monospace(true);
                    text.set_wrap_mode(gtk::WrapMode::WordChar);
                    text.add_css_class("quicklook-text");
                    highlight_text_view(&text, &contents, preview_code_language(name));
                    let css = gtk::CssProvider::new();
                    css.load_from_data("textview.quicklook-text { font-size: 12pt; }");
                    text.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
                    let scroll = gtk::ScrolledWindow::builder()
                        .hexpand(true)
                        .vexpand(true)
                        .child(&text)
                        .build();
                    body.append(&toolbar);
                    body.append(&scroll);
                    let scale = Rc::new(Cell::new(1.0f64));
                    {
                        let scale = scale.clone();
                        let css = css.clone();
                        let label = zoom_label.clone();
                        zoom_out.connect_clicked(move |_| {
                            scale.set((scale.get() - 0.1).max(0.5));
                            css.load_from_data(&format!("textview.quicklook-text {{ font-size: {:.2}pt; }}", 12.0 * scale.get()));
                            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
                        });
                    }
                    {
                        let scale = scale.clone();
                        let css = css.clone();
                        let label = zoom_label.clone();
                        zoom_in.connect_clicked(move |_| {
                            scale.set((scale.get() + 0.1).min(3.0));
                            css.load_from_data(&format!("textview.quicklook-text {{ font-size: {:.2}pt; }}", 12.0 * scale.get()));
                            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
                        });
                    }
                    zoom_reset.connect_clicked(move |_| {
                        scale.set(1.0);
                        css.load_from_data("textview.quicklook-text { font-size: 12pt; }");
                        zoom_label.set_text("100%");
                    });
                    if truncated {
                        let note = gtk::Label::new(Some("Preview truncated after the first 256 KiB"));
                        note.add_css_class("dim-label");
                        note.set_halign(gtk::Align::Start);
                        body.append(&note);
                    }
                }
                Err(error) => append_quick_look_fallback(&body, path, &error),
            }
        } else {
            let message = if path.is_dir() {
                "Folder preview"
            } else if image_file {
                "Image preview is limited to files up to 32 MiB"
            } else {
                "No inline preview is available for this file type"
            };
            append_quick_look_fallback(&body, path, message);
        }
    }

    }
    root.append(&body);
    preview.set_child(Some(&root));
    let preview_keys = gtk::EventControllerKey::new();
    let preview_weak = preview.downgrade();
    preview_keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            if let Some(preview) = preview_weak.upgrade() {
                preview.close();
            }
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    preview.add_controller(preview_keys);
    preview.present();
}

fn code_highlight_spans(source: &str, language: &str) -> Vec<(usize, usize, &'static str)> {
    let lang = language.to_ascii_lowercase();
    let chars: Vec<char> = source.chars().collect();
    let mut spans = Vec::new();
    let mut i = 0usize;
    let hash_comments = matches!(lang.as_str(), "python" | "py" | "shell" | "bash" | "sh" | "yaml" | "toml" | "ini" | "nix" | "perl" | "conf" | "cfg" | "env");
    let keywords: &[&str] = match lang.as_str() {
        "rust" | "rs" => &["as","async","await","break","const","continue","crate","dyn","else","enum","extern","false","fn","for","if","impl","in","let","loop","match","mod","move","mut","pub","ref","return","self","Self","static","struct","super","trait","true","type","unsafe","use","where","while"],
        "python" | "py" => &["and","as","assert","async","await","break","class","continue","def","del","elif","else","except","False","finally","for","from","global","if","import","in","is","lambda","None","nonlocal","not","or","pass","raise","return","True","try","while","with","yield"],
        "javascript" | "js" | "typescript" | "ts" => &["as","async","await","break","case","catch","class","const","continue","debugger","default","delete","do","else","export","extends","false","finally","for","from","function","if","import","in","instanceof","let","new","null","of","return","static","super","switch","this","throw","true","try","typeof","undefined","var","void","while","yield"],
        "c" | "cpp" | "c++" => &["auto","bool","break","case","char","class","const","continue","default","do","double","else","enum","extern","false","float","for","if","int","long","namespace","new","nullptr","private","protected","public","return","short","signed","sizeof","static","struct","switch","template","this","throw","true","typedef","typename","union","unsigned","using","virtual","void","volatile","while"],
        "json" => &["true","false","null"],
        "shell" | "bash" | "sh" => &["case","do","done","elif","else","esac","fi","for","function","if","in","local","return","then","while"],
        _ => &["if","else","for","while","return","true","false","null","class","function","const","let","var","import","from","as","new","try","catch"],
    };
    while i < chars.len() {
        let start = i;
        let ch = chars[i];
        if hash_comments && ch == '#' {
            while i < chars.len() && chars[i] != '\n' { i += 1; }
            spans.push((start, i, "comment"));
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < chars.len() && chars[i] != '\n' { i += 1; }
            spans.push((start, i, "comment"));
            continue;
        }
        if ch == '-' && chars.get(i + 1) == Some(&'-')
            && matches!(lang.as_str(), "sql" | "lua" | "haskell" | "elm")
        {
            i += 2;
            while i < chars.len() && chars[i] != '\n' { i += 1; }
            spans.push((start, i, "comment"));
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') { i += 1; }
            i = (i + 2).min(chars.len());
            spans.push((start, i, "comment"));
            continue;
        }
        if matches!(ch, '"' | '\'' | '`') {
            let quote = ch;
            if quote == '\'' && matches!(lang.as_str(), "rust" | "rs") {
                let line_end = chars[i..].iter().position(|value| *value == '\n').map(|offset| i + offset).unwrap_or(chars.len());
                if !chars[i + 1..line_end].contains(&'\'') {
                    i += 1;
                    continue;
                }
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i = (i + 2).min(chars.len());
                } else if chars[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            spans.push((start, i, "string"));
            continue;
        }
        if ch.is_ascii_digit() {
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '.' | '_' )) { i += 1; }
            spans.push((start, i, "number"));
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') { i += 1; }
            let word: String = chars[start..i].iter().collect();
            if keywords.contains(&word.as_str()) {
                spans.push((start, i, "keyword"));
            } else if word.chars().next().is_some_and(char::is_uppercase) {
                spans.push((start, i, "type"));
            }
            continue;
        }
        i += 1;
    }
    spans
}

fn highlight_text_view(view: &gtk::TextView, source: &str, language: &str) {
    let buffer = view.buffer();
    buffer.set_text(source);
    let tags = [
        ("comment", "#6e7781"),
        ("string", "#0a6b3b"),
        ("number", "#0550ae"),
        ("keyword", "#8250df"),
        ("type", "#953800"),
    ];
    let mut created = std::collections::HashMap::new();
    for (name, color) in tags {
        let tag = gtk::TextTag::builder().name(name).foreground(color).build();
        buffer.tag_table().add(&tag);
        created.insert(name, tag);
    }
    for (start, end, kind) in code_highlight_spans(source, language) {
        if let Some(tag) = created.get(kind) {
            let begin = buffer.iter_at_offset(start as i32);
            let finish = buffer.iter_at_offset(end as i32);
            buffer.apply_tag(tag, &begin, &finish);
        }
    }
}

fn preview_code_language(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "makefile" | "gnumakefile" | "dockerfile" | "containerfile" | "justfile"
        | ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" | ".zprofile" => return "shell",
        ".gitignore" | ".gitattributes" | ".editorconfig" | ".npmrc" => return "yaml",
        _ => {}
    }
    match listing::extension(name).as_str() {
        "rs" => "rust",
        "py" | "pyw" => "python",
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "jsx" | "tsx" => "javascript",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "java" | "kt" | "kts" | "scala" | "groovy" | "gradle" => "java",
        "go" => "go",
        "sh" | "bash" | "zsh" | "fish" | "nu" | "ps1" | "bat" | "cmd" => "shell",
        "nix" => "nix",
        "lua" => "lua",
        "sql" => "sql",
        "pl" | "pm" => "perl",
        "asm" | "s" => "asm",
        "diff" | "patch" => "diff",
        "json" | "json5" | "jsonc" => "json",
        "yaml" | "yml" | "toml" | "ini" | "conf" | "cfg" | "properties" | "env" => "yaml",
        "html" | "htm" | "xml" | "svg" | "qml" | "xhtml" | "vue" | "svelte" | "astro" => "markup",
        "css" | "scss" | "sass" | "less" => "css",
        "rb" | "php" | "swift" | "hs" | "ml" | "ex" | "exs" | "erl" | "clj" | "zig" | "dart"
        | "r" | "jl" | "cs" | "fs" | "nim" | "cr" | "v" | "d" | "elm" | "purs" | "sol"
        | "proto" | "graphql" | "gql" | "tf" | "hcl" | "glsl" | "vert" | "frag" | "wgsl"
        | "cmake" | "make" | "meson" => "c_like",
        _ => "text",
    }
}

fn markdown_pango_markup(html: &str) -> String {
    html.replace("<br>", "\n")
        .replace("<code>", "<tt>")
        .replace("</code>", "</tt>")
        .replace("style=\"color:", "foreground=\"")
        .replace("style=\"background-color:", "background=\"")
        .replace(";\">", "\">")
}

fn markdown_label(markup: &str, scale: f64) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_markup(&markdown_pango_markup(markup));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_selectable(true);
    let css = gtk::CssProvider::new();
    css.load_from_data(&format!("label {{ font-size: {:.2}pt; }}", 12.0 * scale));
    label.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    label
}

fn append_markdown_blocks(parent: &gtk::Box, blocks: &[loaf_core::markdown::Block], base: &Path, scale: f64) {
    use loaf_core::markdown::Block;
    for block in blocks {
        match block {
            Block::Heading { level, html } => {
                let label = markdown_label(html, scale);
                label.add_css_class(match level {
                    1 => "title-1",
                    2 => "title-2",
                    3 => "title-3",
                    _ => "heading",
                });
                parent.append(&label);
            }
            Block::Text { html } => {
                let label = markdown_label(html, scale);
                parent.append(&label);
            }
            Block::Code { lang, text } => {
                let frame = gtk::Frame::new(None);
                frame.add_css_class("card");
                let view = gtk::TextView::new();
                view.set_editable(false);
                view.set_cursor_visible(true);
                view.set_monospace(true);
                view.set_wrap_mode(gtk::WrapMode::None);
                view.add_css_class("markdown-code");
                let css = gtk::CssProvider::new();
                css.load_from_data(&format!("textview.markdown-code {{ font-size: {:.2}pt; }}", 12.0 * scale));
                view.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
                view.buffer().set_text(text);
                highlight_text_view(&view, text, lang);
                view.set_left_margin(12);
                view.set_right_margin(12);
                view.set_top_margin(10);
                view.set_bottom_margin(10);
                let scroll = gtk::ScrolledWindow::builder()
                    .min_content_height(48)
                    .max_content_height(360)
                    .child(&view)
                    .build();
                frame.set_child(Some(&scroll));
                if !lang.is_empty() {
                    frame.set_tooltip_text(Some(lang));
                }
                parent.append(&frame);
            }
            Block::Table { head, rows, .. } => {
                let grid = gtk::Grid::new();
                grid.set_column_spacing(12);
                grid.set_row_spacing(6);
                for (column, cell) in head.iter().enumerate() {
                    let label = markdown_label(cell, scale);
                    label.add_css_class("heading");
                    grid.attach(&label, column as i32, 0, 1, 1);
                }
                for (row, values) in rows.iter().enumerate() {
                    for (column, cell) in values.iter().enumerate() {
                        let label = markdown_label(cell, scale);
                        grid.attach(&label, column as i32, (row + 1) as i32, 1, 1);
                    }
                }
                let frame = gtk::Frame::new(None);
                frame.add_css_class("card");
                frame.set_child(Some(&grid));
                parent.append(&frame);
            }
            Block::Quote { blocks } => {
                let quote = gtk::Box::new(gtk::Orientation::Vertical, 8);
                quote.set_margin_start(12);
                quote.add_css_class("card");
                append_markdown_blocks(&quote, blocks, base, scale);
                parent.append(&quote);
            }
            Block::Callout { kind, title, blocks } => {
                let callout = gtk::Box::new(gtk::Orientation::Vertical, 8);
                callout.set_margin_start(8);
                callout.add_css_class("card");
                let heading = markdown_label(if title.is_empty() { kind } else { title }, scale);
                heading.set_xalign(0.0);
                heading.add_css_class("heading");
                callout.append(&heading);
                append_markdown_blocks(&callout, blocks, base, scale);
                parent.append(&callout);
            }
            Block::List { items } => {
                let list = gtk::Box::new(gtk::Orientation::Vertical, 5);
                for item in items {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    row.set_margin_start((item.depth.min(12) * 18) as i32);
                    let marker = match item.kind {
                        "number" => format!("{}.", item.label),
                        "todo" => "☐".to_string(),
                        "done" => "☑".to_string(),
                        _ => "•".to_string(),
                    };
                    let bullet = markdown_label(&marker, scale);
                    bullet.set_valign(gtk::Align::Start);
                    let content = markdown_label(&item.html, scale);
                    row.append(&bullet);
                    row.append(&content);
                    list.append(&row);
                }
                parent.append(&list);
            }
            Block::Image { src, alt } => {
                if src.starts_with("http://") || src.starts_with("https://") {
                    let link = gtk::LinkButton::with_label(src, if alt.is_empty() { "Open image" } else { alt });
                    link.set_halign(gtk::Align::Start);
                    parent.append(&link);
                } else {
                    let file = if src.starts_with("file://") {
                        gtk::gio::File::for_uri(src)
                    } else {
                        gtk::gio::File::for_path(base.join(src))
                    };
                    if let Some(image_path) = file.path().filter(|path| path.is_file()) {
                        let picture = gtk::Picture::for_file(&gtk::gio::File::for_path(image_path));
                        picture.set_can_shrink(true);
                        picture.set_hexpand(true);
                        picture.set_halign(gtk::Align::Start);
                        parent.append(&picture);
                    } else if !alt.is_empty() {
                        let label = markdown_label(alt, scale);
                        label.set_xalign(0.0);
                        label.add_css_class("dim-label");
                        parent.append(&label);
                    }
                }
            }
            Block::Props { rows } => {
                let grid = gtk::Grid::new();
                grid.set_column_spacing(16);
                grid.set_row_spacing(5);
                for (index, (key, value)) in rows.iter().enumerate() {
                    let key_label = markdown_label(key, scale);
                    key_label.set_xalign(0.0);
                    key_label.add_css_class("dim-label");
                    let value_label = markdown_label(value, scale);
                    value_label.set_xalign(0.0);
                    value_label.set_selectable(true);
                    grid.attach(&key_label, 0, index as i32, 1, 1);
                    grid.attach(&value_label, 1, index as i32, 1, 1);
                }
                let frame = gtk::Frame::new(None);
                frame.add_css_class("card");
                frame.set_child(Some(&grid));
                parent.append(&frame);
            }
            Block::Rule => parent.append(&gtk::Separator::new(gtk::Orientation::Horizontal)),
        }
    }
}

fn append_markdown_preview(body: &gtk::Box, path: &Path, source: &str) {
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_halign(gtk::Align::Center);
    let zoom_out = gtk::Button::with_label("−");
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.add_css_class("numeric");
    let zoom_in = gtk::Button::with_label("+");
    let zoom_reset = gtk::Button::with_label("Reset");
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_label);
    toolbar.append(&zoom_in);
    toolbar.append(&zoom_reset);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(8);
    content.set_margin_bottom(8);
    content.set_margin_start(8);
    content.set_margin_end(8);
    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&content)
        .build();
    body.append(&toolbar);
    body.append(&scroll);
    let source = source.to_string();
    let base = path.parent().unwrap_or(Path::new("/")).to_path_buf();
    let scale = Rc::new(Cell::new(1.0f64));
    let render = {
        let content = content.clone();
        let source = source.clone();
        let base = base.clone();
        move |value: f64| {
            while let Some(child) = content.first_child() {
                content.remove(&child);
            }
            let options = loaf_core::markdown::Options {
                muted: "#777777".into(),
                accent: "#3584e4".into(),
                code_bg: "#202020".into(),
                code_fg: "#eeeeee".into(),
                mark_bg: "#fff1a8".into(),
                mono: "monospace".into(),
            };
            let blocks = loaf_core::markdown::blocks(&source, &options);
            append_markdown_blocks(&content, &blocks, &base, value);
        }
    };
    render(scale.get());
    {
        let scale = scale.clone();
        let render = render.clone();
        let label = zoom_label.clone();
        zoom_out.connect_clicked(move |_| {
            scale.set((scale.get() - 0.1).max(0.5));
            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render(scale.get());
        });
    }
    {
        let scale = scale.clone();
        let render = render.clone();
        let label = zoom_label.clone();
        zoom_in.connect_clicked(move |_| {
            scale.set((scale.get() + 0.1).min(3.0));
            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render(scale.get());
        });
    }
    zoom_reset.connect_clicked(move |_| {
        scale.set(1.0);
        zoom_label.set_text("100%");
        render(1.0);
    });
}

fn escape_pango_text(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn decode_epub_entities(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut cursor = 0usize;
    while cursor < value.len() {
        let rest = &value[cursor..];
        if rest.starts_with("&#") {
            if let Some(end) = rest.find(';') {
                let number = &rest[2..end];
                let decoded = if let Some(hex) = number.strip_prefix('x').or_else(|| number.strip_prefix('X')) {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    number.parse::<u32>().ok()
                };
                if let Some(character) = decoded.and_then(char::from_u32) {
                    output.push(character);
                    cursor += end + 1;
                    continue;
                }
            }
        }
        if rest.starts_with('&') {
            if let Some(end) = rest.find(';').filter(|end| *end <= 16) {
                let decoded = match &rest[1..end] {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" | "#39" => Some('\''),
                    "nbsp" => Some(' '),
                    "mdash" => Some('—'),
                    "ndash" => Some('–'),
                    "hellip" => Some('…'),
                    "ldquo" => Some('“'),
                    "rdquo" => Some('”'),
                    "lsquo" => Some('‘'),
                    "rsquo" => Some('’'),
                    "copy" => Some('©'),
                    "reg" => Some('®'),
                    "trade" => Some('™'),
                    _ => None,
                };
                if let Some(character) = decoded {
                    output.push(character);
                    cursor += end + 1;
                    continue;
                }
            }
        }
        let character = rest.chars().next().expect("cursor is before end");
        output.push(character);
        cursor += character.len_utf8();
    }
    output
}

fn escape_pango_attribute(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('"', "&quot;").replace('\'', "&apos;")
}

fn open_safe_external_link(uri: &str) -> bool {
    if !(uri.starts_with("https://") || uri.starts_with("http://") || uri.starts_with("mailto:")) {
        return false;
    }
    gtk::gio::AppInfo::launch_default_for_uri(uri, None::<&gtk::gio::AppLaunchContext>).is_ok()
}

fn safe_epub_color(value: &str) -> Option<String> {
    let value = value.trim();
    let digits = value.strip_prefix('#')?;
    if (digits.len() == 3 || digits.len() == 6) && digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(format!("#{digits}"))
    } else {
        None
    }
}

fn epub_span_open_markup(raw: &str) -> String {
    let mut attributes = Vec::new();
    if let Some(style) = epub_html_attribute(raw, "style") {
        for declaration in style.split(';') {
            let Some((key, value)) = declaration.split_once(':') else { continue };
            match key.trim().to_ascii_lowercase().as_str() {
                "color" => if let Some(color) = safe_epub_color(value) {
                    attributes.push(format!("foreground=\"{color}\""));
                },
                "background-color" => if let Some(color) = safe_epub_color(value) {
                    attributes.push(format!("background=\"{color}\""));
                },
                "font-weight" if matches!(value.trim().to_ascii_lowercase().as_str(), "bold" | "bolder" | "600" | "700" | "800" | "900") => {
                    attributes.push("weight=\"bold\"".into());
                }
                "font-style" if matches!(value.trim().to_ascii_lowercase().as_str(), "italic" | "oblique") => {
                    attributes.push("style=\"italic\"".into());
                }
                "text-decoration" if value.to_ascii_lowercase().contains("underline") => {
                    attributes.push("underline=\"single\"".into());
                }
                "text-decoration" if value.to_ascii_lowercase().contains("line-through") => {
                    attributes.push("strikethrough=\"true\"".into());
                }
                _ => {}
            }
        }
    }
    if attributes.is_empty() {
        "<span>".into()
    } else {
        format!("<span {}>", attributes.join(" "))
    }
}

fn epub_html_to_pango(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 64);
    let mut cursor = 0usize;
    let mut linked_anchor = false;
    while cursor < html.len() {
        let Some(relative) = html[cursor..].find('<') else {
            out.push_str(&escape_pango_text(&decode_epub_entities(&html[cursor..])));
            break;
        };
        let start = cursor + relative;
        out.push_str(&escape_pango_text(&decode_epub_entities(&html[cursor..start])));
        let Some(end_rel) = html[start..].find('>') else {
            out.push_str(&escape_pango_text(&html[start..]));
            break;
        };
        let end = start + end_rel + 1;
        let raw = html[start + 1..end - 1].trim();
        let closing = raw.starts_with('/');
        let tag = raw.trim_start_matches('/').split(|ch: char| ch.is_whitespace() || ch == '/' ).next().unwrap_or("").to_ascii_lowercase();
        if tag == "span" {
            if closing {
                out.push_str("</span>");
            } else {
                let markup = epub_span_open_markup(raw);
                out.push_str(&markup);
            }
            cursor = end;
            continue;
        }
        if tag == "a" {
            if closing {
                out.push_str(if linked_anchor { "</a>" } else { "</u>" });
                linked_anchor = false;
            } else if let Some(href) = epub_html_attribute(raw, "href") {
                let href = decode_epub_entities(&href);
                if href.starts_with("https://") || href.starts_with("http://") || href.starts_with("mailto:") {
                    out.push_str(&format!("<a href=\"{}\">", escape_pango_attribute(&href)));
                    linked_anchor = true;
                } else {
                    out.push_str("<u>");
                    linked_anchor = false;
                }
            } else {
                out.push_str("<u>");
                linked_anchor = false;
            }
            cursor = end;
            continue;
        }
        let replacement = match (tag.as_str(), closing) {
            ("br" | "hr", _) => "\n",
            ("p" | "div" | "section" | "article" | "blockquote", true) => "\n\n",
            ("p" | "div" | "section" | "article" | "blockquote", false) => "\n",
            ("h1", false) => "<span size=\"xx-large\" weight=\"bold\">",
            ("h1", true) => "</span>\n\n",
            ("h2", false) => "<span size=\"x-large\" weight=\"bold\">",
            ("h2", true) => "</span>\n\n",
            ("h3" | "h4" | "h5" | "h6", false) => "<span size=\"large\" weight=\"bold\">",
            ("h3" | "h4" | "h5" | "h6", true) => "</span>\n",
            ("b" | "strong", false) => "<b>",
            ("b" | "strong", true) => "</b>",
            ("i" | "em", false) => "<i>",
            ("i" | "em", true) => "</i>",
            ("u" | "ins", false) => "<u>",
            ("u" | "ins", true) => "</u>",
            ("mark", false) => "<span background=\"#fff1a8\">",
            ("mark", true) => "</span>",
            ("small", false) => "<span size=\"smaller\">",
            ("small", true) => "</span>",
            ("big", false) => "<span size=\"larger\">",
            ("big", true) => "</span>",
            ("s" | "del" | "strike", false) => "<s>",
            ("s" | "del" | "strike", true) => "</s>",
            ("code" | "kbd" | "samp", false) => "<tt>",
            ("code" | "kbd" | "samp", true) => "</tt>",
            ("sup", false) => "<span rise=\"5000\" size=\"smaller\">",
            ("sup", true) => "</span>",
            ("sub", false) => "<span rise=\"-3000\" size=\"smaller\">",
            ("sub", true) => "</span>",
            ("pre", false) => "<tt>",
            ("pre", true) => "</tt>\n",
            ("li", false) => "• ",
            ("li", true) => "\n",
            ("ul" | "ol", true) => "\n",
            ("img", _) => {
                let alt = epub_html_attribute(raw, "alt").unwrap_or_else(|| "Image".into());
                out.push_str(&format!(" [ {} ] ", escape_pango_text(&alt)));
                cursor = end;
                continue;
            }
            _ => "",
        };
        out.push_str(replacement);
        cursor = end;
    }
    out
}

fn epub_html_attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        let at = from + found;
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let rest = tag[at + needle.len()..].trim_start();
        if before_ok && rest.starts_with('=') {
            let value = rest[1..].trim_start();
            let quote = value.chars().next()?;
            if quote == '"' || quote == '\'' {
                let end = value[1..].find(quote)?;
                return Some(value[1..1 + end].to_string());
            }
        }
        from = at + needle.len();
    }
    None
}

fn decode_epub_path(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[index + 1..index + 3], 16) {
                decoded.push(byte);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn resolve_epub_image_path(chapter_path: &Path, source: &str) -> Option<PathBuf> {
    if source.is_empty() || source.starts_with('/') || source.starts_with("data:")
        || source.starts_with("http://") || source.starts_with("https://")
    {
        return None;
    }
    let relative = decode_epub_path(source.split('#').next().unwrap_or(source));
    let candidate = chapter_path.parent()?.join(relative);
    let root = chapter_path.ancestors().find(|ancestor| ancestor.join("META-INF").is_dir())?;
    let root = root.canonicalize().ok()?;
    let image = candidate.canonicalize().ok()?;
    (image.is_file() && image.starts_with(root)).then_some(image)
}

fn epub_rich_label(markup: &str, scale: f64) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_markup(markup);
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_hexpand(true);
    label.add_css_class("epub-reader-text");
    label.connect_activate_link(|_, uri| open_safe_external_link(uri).into());
    let css = gtk::CssProvider::new();
    css.load_from_data(&format!("label.epub-reader-text {{ font-size: {:.2}pt; }}", 12.0 * scale));
    label.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    label
}

fn append_embedded_image_preview(parent: &gtk::Box, path: &Path, alt: &str) {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= 32 * 1024 * 1024 => metadata,
        Ok(_) => {
            let label = gtk::Label::new(Some(&format!("[Image exceeds the 32 MiB preview limit: {alt}]")));
            label.add_css_class("dim-label");
            label.set_xalign(0.0);
            parent.append(&label);
            return;
        }
        Err(error) => {
            let label = gtk::Label::new(Some(&format!("[Image unavailable: {alt} — {error}]")));
            label.add_css_class("dim-label");
            label.set_xalign(0.0);
            parent.append(&label);
            return;
        }
    };
    let _ = metadata;
    let file = gtk::gio::File::for_path(path);
    let texture = match gtk::gdk::Texture::from_file(&file) {
        Ok(texture) => texture,
        Err(error) => {
            let label = gtk::Label::new(Some(&format!("[Image unavailable: {alt} — {error}]")));
            label.add_css_class("dim-label");
            label.set_xalign(0.0);
            parent.append(&label);
            return;
        }
    };
    let natural_width = texture.width().max(1);
    let natural_height = texture.height().max(1);
    let container = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let zoom_out = gtk::Button::with_label("−");
    zoom_out.set_tooltip_text(Some("Zoom out"));
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.add_css_class("numeric");
    let zoom_in = gtk::Button::with_label("+");
    zoom_in.set_tooltip_text(Some("Zoom in"));
    let reset = gtk::Button::with_label("Reset");
    let caption = gtk::Label::new(Some(alt));
    caption.add_css_class("dim-label");
    caption.set_xalign(0.0);
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_label);
    toolbar.append(&zoom_in);
    toolbar.append(&reset);
    let picture = gtk::Picture::for_file(&file);
    picture.set_can_shrink(true);
    picture.set_keep_aspect_ratio(true);
    picture.set_halign(gtk::Align::Start);
    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .min_content_height(140)
        .max_content_height(340)
        .child(&picture)
        .build();
    container.set_margin_top(6);
    container.set_margin_bottom(6);
    container.append(&caption);
    container.append(&toolbar);
    container.append(&scroll);
    parent.append(&container);
    let scale = Rc::new(Cell::new(1.0f64));
    let apply_scale = {
        let picture = picture.clone();
        let label = zoom_label.clone();
        move |value: f64| {
            let width = (natural_width as f64 * value).round().clamp(24.0, 12000.0) as i32;
            let height = (natural_height as f64 * value).round().clamp(24.0, 12000.0) as i32;
            picture.set_size_request(width, height);
            label.set_text(&format!("{}%", (value * 100.0).round() as u32));
        }
    };
    apply_scale(scale.get());
    {
        let scale = scale.clone();
        let apply = apply_scale.clone();
        zoom_out.connect_clicked(move |_| {
            scale.set((scale.get() - 0.1).max(0.25));
            apply(scale.get());
        });
    }
    {
        let scale = scale.clone();
        let apply = apply_scale.clone();
        zoom_in.connect_clicked(move |_| {
            scale.set((scale.get() + 0.1).min(4.0));
            apply(scale.get());
        });
    }
    reset.connect_clicked(move |_| {
        scale.set(1.0);
        apply_scale(1.0);
    });
}

fn append_epub_html_widgets(parent: &gtk::Box, html: &str, chapter_path: &Path, scale: f64) {
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0usize;
    loop {
        let Some(relative) = lower[cursor..].find("<img") else {
            let tail = &html[cursor..];
            if !tail.trim().is_empty() {
                parent.append(&epub_rich_label(&epub_html_to_pango(tail), scale));
            }
            break;
        };
        let start = cursor + relative;
        let text = &html[cursor..start];
        if !text.trim().is_empty() {
            parent.append(&epub_rich_label(&epub_html_to_pango(text), scale));
        }
        let Some(end_rel) = html[start..].find('>') else { break };
        let end = start + end_rel + 1;
        let tag = &html[start + 1..end - 1];
        let alt = epub_html_attribute(tag, "alt").unwrap_or_else(|| "Book illustration".into());
        let source = epub_html_attribute(tag, "src").unwrap_or_default();
        if source.starts_with("http://") || source.starts_with("https://") {
            let link = gtk::LinkButton::with_label(&source, &format!("Open image: {alt}"));
            link.set_halign(gtk::Align::Start);
            parent.append(&link);
        } else if let Some(image_path) = resolve_epub_image_path(chapter_path, &source) {
            append_embedded_image_preview(parent, &image_path, &alt);
        } else {
            let label = gtk::Label::new(Some(&format!("[Image unavailable: {alt}]")));
            label.add_css_class("dim-label");
            label.set_xalign(0.0);
            parent.append(&label);
        }
        cursor = end;
    }
}

fn append_epub_chapter(content: &gtk::Box, heading: &gtk::Label, chapter: loaf_core::epub::Chapter, scale: f64, generation: Rc<Cell<u64>>) {
    let request_id = generation.get().wrapping_add(1);
    generation.set(request_id);
    heading.set_text(if chapter.title.is_empty() { "Untitled chapter" } else { &chapter.title });
    while let Some(child) = content.first_child() {
        content.remove(&child);
    }
    let status = gtk::Label::new(Some("Loading chapter…"));
    status.add_css_class("dim-label");
    status.set_halign(gtk::Align::Start);
    content.append(&status);
    let (sender, receiver) = std::sync::mpsc::channel();
    let path = PathBuf::from(chapter.path);
    std::thread::spawn(move || {
        let html = loaf_core::epub::chapter_html(&path);
        let _ = sender.send((html, path));
    });
    let content = content.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(40), move || {
        if generation.get() != request_id {
            return gtk::glib::ControlFlow::Break;
        }
        match receiver.try_recv() {
            Ok((html, path)) => {
                content.remove(&status);
                let chapter_content = gtk::Box::new(gtk::Orientation::Vertical, 14);
                chapter_content.set_margin_top(12);
                chapter_content.set_margin_bottom(24);
                chapter_content.set_margin_start(18);
                chapter_content.set_margin_end(18);
                append_epub_html_widgets(&chapter_content, &html, &path, scale);
                let scroll = gtk::ScrolledWindow::builder()
                    .hexpand(true)
                    .vexpand(true)
                    .child(&chapter_content)
                    .build();
                scroll.set_tooltip_text(Some(&format!("Chapter source: {}", path.display())));
                content.append(&scroll);
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("Could not read this EPUB chapter");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn append_epub_preview(body: &gtk::Box, path: &Path) {
    let status = gtk::Label::new(Some("Opening EPUB book…"));
    status.add_css_class("dim-label");
    body.append(&status);
    let (sender, receiver) = std::sync::mpsc::channel();
    let book_path = path.to_path_buf();
    let display_path = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = sender.send(loaf_core::epub::open(&book_path));
    });
    let body = body.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        match receiver.try_recv() {
            Ok(book) => {
                body.remove(&status);
                if !book.ok {
                    append_quick_look_fallback(
                        &body,
                        &display_path,
                        if book.error.is_empty() { "This EPUB could not be opened" } else { &book.error },
                    );
                    return gtk::glib::ControlFlow::Break;
                }
                let header = gtk::Box::new(gtk::Orientation::Vertical, 4);
                let title = gtk::Label::new(Some(if book.title.is_empty() { "Untitled book" } else { &book.title }));
                title.add_css_class("title-2");
                title.set_xalign(0.0);
                title.set_wrap(true);
                let author = gtk::Label::new(Some(&book.author));
                author.add_css_class("dim-label");
                author.set_xalign(0.0);
                author.set_visible(!book.author.is_empty());
                header.append(&title);
                header.append(&author);
                body.append(&header);

                let reader_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let zoom_out = gtk::Button::with_label("−");
                zoom_out.set_tooltip_text(Some("Smaller text"));
                let zoom_label = gtk::Label::new(Some("100%"));
                zoom_label.add_css_class("numeric");
                let zoom_in = gtk::Button::with_label("+");
                zoom_in.set_tooltip_text(Some("Larger text"));
                let zoom_reset = gtk::Button::with_label("Reset");
                zoom_reset.set_tooltip_text(Some("Reset text size"));
                reader_toolbar.append(&zoom_out);
                reader_toolbar.append(&zoom_label);
                reader_toolbar.append(&zoom_in);
                reader_toolbar.append(&zoom_reset);
                body.append(&reader_toolbar);
                let chapter_heading = gtk::Label::new(Some("Choose a chapter"));
                chapter_heading.add_css_class("title-3");
                chapter_heading.set_xalign(0.0);
                body.append(&chapter_heading);
                let chapter_list = gtk::ListBox::new();
                chapter_list.set_selection_mode(gtk::SelectionMode::Single);
                chapter_list.add_css_class("boxed-list");
                let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
                content.set_hexpand(true);
                content.set_vexpand(true);
                let scroll = gtk::ScrolledWindow::builder()
                    .min_content_width(170)
                    .max_content_width(230)
                    .child(&chapter_list)
                    .build();
                let split = gtk::Paned::new(gtk::Orientation::Horizontal);
                split.set_start_child(Some(&scroll));
                split.set_end_child(Some(&content));
                split.set_position(205);
                split.set_resize_start_child(false);
                split.set_shrink_start_child(false);
                split.set_vexpand(true);
                body.append(&split);

                let chapters = Rc::new(book.chapters);
                let text_scale = Rc::new(Cell::new(1.0f64));
                let current_chapter = Rc::new(RefCell::new(chapters.first().cloned()));
                let chapter_generation = Rc::new(Cell::new(0u64));
                for (index, chapter) in chapters.iter().enumerate() {
                    let label = if chapter.title.is_empty() {
                        format!("Chapter {}", index + 1)
                    } else {
                        chapter.title.clone()
                    };
                    let button = gtk::Button::with_label(&label);
                    button.set_halign(gtk::Align::Fill);
                    button.set_hexpand(true);
                    button.add_css_class("flat");
                    let row = gtk::ListBoxRow::new();
                    row.set_child(Some(&button));
                    chapter_list.append(&row);
                    let content = content.clone();
                    let heading = chapter_heading.clone();
                    let chapter = chapter.clone();
                    let scale = text_scale.clone();
                    let current = current_chapter.clone();
                    let generation = chapter_generation.clone();
                    button.connect_clicked(move |_| {
                        *current.borrow_mut() = Some(chapter.clone());
                        append_epub_chapter(&content, &heading, chapter.clone(), scale.get(), generation.clone());
                    });
                }
                if let Some(first) = chapters.first() {
                    append_epub_chapter(&content, &chapter_heading, first.clone(), text_scale.get(), chapter_generation.clone());
                }
                let update_scale_label = {
                    let label = zoom_label.clone();
                    let scale = text_scale.clone();
                    move || label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32))
                };
                {
                    let scale = text_scale.clone();
                    let current = current_chapter.clone();
                    let content = content.clone();
                    let heading = chapter_heading.clone();
                    let update = update_scale_label.clone();
                    let generation = chapter_generation.clone();
                    zoom_out.connect_clicked(move |_| {
                        scale.set((scale.get() - 0.1).max(0.7));
                        update();
                        if let Some(chapter) = current.borrow().clone() {
                            append_epub_chapter(&content, &heading, chapter, scale.get(), generation.clone());
                        }
                    });
                }
                {
                    let scale = text_scale.clone();
                    let current = current_chapter.clone();
                    let content = content.clone();
                    let heading = chapter_heading.clone();
                    let update = update_scale_label.clone();
                    let generation = chapter_generation.clone();
                    zoom_in.connect_clicked(move |_| {
                        scale.set((scale.get() + 0.1).min(2.5));
                        update();
                        if let Some(chapter) = current.borrow().clone() {
                            append_epub_chapter(&content, &heading, chapter, scale.get(), generation.clone());
                        }
                    });
                }
                {
                    let scale = text_scale.clone();
                    let current = current_chapter.clone();
                    let content = content.clone();
                    let heading = chapter_heading.clone();
                    let generation = chapter_generation.clone();
                    zoom_reset.connect_clicked(move |_| {
                        scale.set(1.0);
                        update_scale_label();
                        if let Some(chapter) = current.borrow().clone() {
                            append_epub_chapter(&content, &heading, chapter, scale.get(), generation.clone());
                        }
                    });
                }
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("EPUB reader stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn is_office_preview_extension(extension: &str) -> bool {
    matches!(
        extension,
        "doc" | "docx" | "docm" | "dot" | "dotx" | "odt" | "ott" | "rtf"
            | "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "potx" | "odp" | "otp"
            | "xls" | "xlsx" | "xlsm" | "xlt" | "xltx" | "ods" | "ots"
    )
}

fn convert_office_to_pdf(path: &Path) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().hash(&mut hasher);
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let cache = std::env::temp_dir()
        .join("loaf-gtk-office-preview")
        .join(format!("{:016x}-{}", hasher.finish(), modified));
    std::fs::create_dir_all(&cache).map_err(|error| error.to_string())?;
    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("document");
    let output = cache.join(format!("{stem}.pdf"));
    if output.is_file() {
        return Ok(output);
    }
    let profile = cache.join("profile");
    std::fs::create_dir_all(&profile).map_err(|error| error.to_string())?;
    let profile_uri = gtk::gio::File::for_path(&profile).uri();
    let profile_arg = format!("-env:UserInstallation={profile_uri}");
    let mut last_error = String::new();
    for executable in ["soffice", "libreoffice"] {
        let result = std::process::Command::new(executable)
            .arg(profile_arg.as_str())
            .args(["--headless", "--convert-to", "pdf", "--outdir"])
            .arg(&cache)
            .arg(path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output();
        match result {
            Ok(result) if result.status.success() && output.is_file() => return Ok(output),
            Ok(result) => {
                let stderr = String::from_utf8_lossy(&result.stderr);
                let stdout = String::from_utf8_lossy(&result.stdout);
                last_error = stderr.lines().last().or_else(|| stdout.lines().last())
                    .unwrap_or("LibreOffice could not convert this document").to_string();
            }
            Err(error) => last_error = format!("{executable} is unavailable: {error}"),
        }
    }
    Err(if last_error.is_empty() {
        "Install LibreOffice to preview office documents".into()
    } else {
        format!("{last_error}. Install LibreOffice for office previews.")
    })
}

fn office_page_label(html: &str, scale: f64) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_markup(&epub_html_to_pango(html));
    label.set_xalign(0.0);
    label.set_yalign(0.0);
    label.set_wrap(true);
    label.set_selectable(true);
    label.set_hexpand(true);
    label.connect_activate_link(|_, uri| open_safe_external_link(uri).into());
    let css = gtk::CssProvider::new();
    css.load_from_data(&format!("label {{ font-size: {:.2}pt; }}", 12.0 * scale));
    label.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    label
}

fn append_office_html_widgets(parent: &gtk::Box, html: &str, scale: f64) {
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0usize;
    loop {
        let Some(relative) = lower[cursor..].find("<img") else {
            let tail = &html[cursor..];
            if !tail.trim().is_empty() {
                parent.append(&office_page_label(tail, scale));
            }
            break;
        };
        let start = cursor + relative;
        let text = &html[cursor..start];
        if !text.trim().is_empty() {
            parent.append(&office_page_label(text, scale));
        }
        let Some(end_rel) = html[start..].find('>') else { break };
        let end = start + end_rel + 1;
        let tag = &html[start + 1..end - 1];
        let alt = epub_html_attribute(tag, "alt").unwrap_or_else(|| "Document image".into());
        let source = epub_html_attribute(tag, "src").unwrap_or_default();
        let image = if source.starts_with("file://") {
            gtk::gio::File::for_uri(&source).path()
        } else if !source.is_empty() && !source.starts_with('/') {
            PathBuf::from(source.as_str()).canonicalize().ok()
        } else {
            None
        };
        if let Some(path) = image.filter(|path| path.is_file()) {
            append_embedded_image_preview(parent, &path, &alt);
        } else if source.starts_with("http://") || source.starts_with("https://") {
            let link = gtk::LinkButton::with_label(&source, &format!("Open image: {alt}"));
            link.set_halign(gtk::Align::Start);
            parent.append(&link);
        } else {
            let label = gtk::Label::new(Some(&format!("[Image unavailable: {alt}]")));
            label.add_css_class("dim-label");
            label.set_xalign(0.0);
            parent.append(&label);
        }
        cursor = end;
    }
}

fn render_office_document_page(content: &gtk::Box, pages: &[String], index: usize, page_label: &gtk::Label, scale: f64) {
    while let Some(child) = content.first_child() {
        content.remove(&child);
    }
    if let Some(html) = pages.get(index) {
        append_office_html_widgets(content, html, scale);
    }
    page_label.set_text(&format!("Page {} of {}", index + 1, pages.len()));
}

fn append_office_document(body: &gtk::Box, pages: Vec<String>) {
    if pages.is_empty() {
        append_quick_look_fallback(body, Path::new("document"), "This document contains no readable pages");
        return;
    }
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_halign(gtk::Align::Center);
    let previous = gtk::Button::with_label("Previous");
    let page_label = gtk::Label::new(None);
    page_label.add_css_class("numeric");
    let next = gtk::Button::with_label("Next");
    let zoom_out = gtk::Button::with_label("−");
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.add_css_class("numeric");
    let zoom_in = gtk::Button::with_label("+");
    let zoom_reset = gtk::Button::with_label("Reset");
    toolbar.append(&previous);
    toolbar.append(&page_label);
    toolbar.append(&next);
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_label);
    toolbar.append(&zoom_in);
    toolbar.append(&zoom_reset);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(18);
    content.set_margin_end(18);
    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&content)
        .build();
    body.append(&toolbar);
    body.append(&scroll);
    let pages = Rc::new(pages);
    let current = Rc::new(Cell::new(0usize));
    let scale = Rc::new(Cell::new(1.0f64));
    render_office_document_page(&content, &pages, 0, &page_label, scale.get());
    previous.set_sensitive(false);
    next.set_sensitive(pages.len() > 1);
    {
        let pages = pages.clone();
        let current = current.clone();
        let content = content.clone();
        let label = page_label.clone();
        let next_button = next.clone();
        let previous_button = previous.clone();
        let scale = scale.clone();
        previous.connect_clicked(move |_| {
            let index = current.get().saturating_sub(1);
            current.set(index);
            render_office_document_page(&content, &pages, index, &label, scale.get());
            previous_button.set_sensitive(index > 0);
            next_button.set_sensitive(index + 1 < pages.len());
        });
    }
    {
        let pages = pages.clone();
        let current = current.clone();
        let content = content.clone();
        let label = page_label.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let scale = scale.clone();
        next.connect_clicked(move |_| {
            let index = (current.get() + 1).min(pages.len().saturating_sub(1));
            current.set(index);
            render_office_document_page(&content, &pages, index, &label, scale.get());
            previous_button.set_sensitive(index > 0);
            next_button.set_sensitive(index + 1 < pages.len());
        });
    }

    {
        let pages = pages.clone();
        let current = current.clone();
        let content = content.clone();
        let label = page_label.clone();
        let scale = scale.clone();
        let zoom_label = zoom_label.clone();
        zoom_out.connect_clicked(move |_| {
            scale.set((scale.get() - 0.1).max(0.5));
            zoom_label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render_office_document_page(&content, &pages, current.get(), &label, scale.get());
        });
    }
    {
        let pages = pages.clone();
        let current = current.clone();
        let content = content.clone();
        let label = page_label.clone();
        let scale = scale.clone();
        let zoom_label = zoom_label.clone();
        zoom_in.connect_clicked(move |_| {
            scale.set((scale.get() + 0.1).min(3.0));
            zoom_label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render_office_document_page(&content, &pages, current.get(), &label, scale.get());
        });
    }
    {
        let pages = pages.clone();
        let current = current.clone();
        let content = content.clone();
        let label = page_label.clone();
        let scale = scale.clone();
        let zoom_label = zoom_label.clone();
        zoom_reset.connect_clicked(move |_| {
            scale.set(1.0);
            zoom_label.set_text("100%");
            render_office_document_page(&content, &pages, current.get(), &label, scale.get());
        });
    }
}

fn safe_office_color(value: &serde_json::Value) -> Option<&str> {
    let color = value.as_str()?;
    let digits = color.strip_prefix('#')?;
    (matches!(digits.len(), 6 | 8) && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(color)
}

fn office_column_name(mut column: usize) -> String {
    let mut name = String::new();
    loop {
        let remainder = column % 26;
        name.insert(0, (b'A' + remainder as u8) as char);
        if column < 26 { break; }
        column = column / 26 - 1;
    }
    name
}

fn build_office_sheet_grid(sheet: &serde_json::Value, scale: f64) -> (gtk::Grid, bool) {
    let grid = gtk::Grid::new();
    grid.set_row_spacing(1);
    grid.set_column_spacing(1);
    let css = gtk::CssProvider::new();
    css.load_from_data(&format!("label {{ font-size: {:.2}pt; }}", 10.0 * scale));
    grid.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let mut rendered = 0usize;
    let columns = sheet["columns"].as_u64().unwrap_or(0).min(1000) as usize;
    let corner = gtk::Label::new(Some(""));
    corner.add_css_class("dim-label");
    grid.attach(&corner, 0, 0, 1, 1);
    for column in 0..columns {
        let header = gtk::Label::new(Some(&office_column_name(column)));
        header.add_css_class("heading");
        header.set_halign(gtk::Align::Center);
        header.set_margin_start(6);
        header.set_margin_end(6);
        grid.attach(&header, column as i32 + 1, 0, 1, 1);
    }
    if let Some(rows) = sheet["rows"].as_array() {
        for (row_index, row) in rows.iter().enumerate() {
            let row_header = gtk::Label::new(Some(&(row_index + 1).to_string()));
            row_header.add_css_class("dim-label");
            row_header.set_halign(gtk::Align::Center);
            grid.attach(&row_header, 0, row_index as i32 + 1, 1, 1);
            let Some(cells) = row.as_array() else { continue };
            for cell in cells {
                if rendered >= 10000 { break; }
                let column = cell["c"].as_u64().unwrap_or(0).min(999) as i32;
                let value = cell["t"].as_str().unwrap_or("");
                let label = gtk::Label::new(None);
                let mut attributes = String::new();
                if let Some(color) = safe_office_color(&cell["k"]) {
                    attributes.push_str(&format!(" foreground=\"{color}\""));
                }
                if let Some(color) = safe_office_color(&cell["g"]) {
                    attributes.push_str(&format!(" background=\"{color}\""));
                }
                if cell["b"].as_bool().unwrap_or(false) {
                    attributes.push_str(" weight=\"bold\"");
                }
                if cell["i"].as_bool().unwrap_or(false) {
                    attributes.push_str(" style=\"italic\"");
                }
                if attributes.is_empty() {
                    label.set_text(value);
                } else {
                    label.set_markup(&format!("<span{attributes}>{}</span>", escape_pango_text(value)));
                }
                label.set_xalign(match cell["a"].as_str().unwrap_or("") {
                    "right" => 1.0,
                    "center" => 0.5,
                    _ => 0.0,
                });
                label.set_selectable(true);
                label.set_margin_start(6);
                label.set_margin_end(6);
                label.set_margin_top(3);
                label.set_margin_bottom(3);
                if let Some(formula) = cell["f"].as_str() {
                    label.set_tooltip_text(Some(formula));
                }
                if let Some(width) = sheet["widths"].get(column as usize).and_then(serde_json::Value::as_f64) {
                    label.set_size_request((width * scale).clamp(24.0, 1200.0) as i32, -1);
                }
                let span = cell["w"].as_u64().unwrap_or(1).clamp(1, 100) as i32;
                grid.attach(&label, column + 1, row_index as i32 + 1, span, 1);
                rendered += 1;
            }
            if rendered >= 10000 { break; }
        }
    }
    (grid, rendered >= 10000)
}

fn append_office_sheet(body: &gtk::Box, sheet: &serde_json::Value) {
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_halign(gtk::Align::Center);
    let zoom_out = gtk::Button::with_label("−");
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.add_css_class("numeric");
    let zoom_in = gtk::Button::with_label("+");
    let zoom_reset = gtk::Button::with_label("Reset");
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_label);
    toolbar.append(&zoom_in);
    toolbar.append(&zoom_reset);
    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    let note = gtk::Label::new(Some("Sheet preview limited to the first 10,000 visible cells."));
    note.add_css_class("dim-label");
    note.set_halign(gtk::Align::Start);
    note.set_visible(false);
    body.append(&toolbar);
    body.append(&scroll);
    body.append(&note);
    let sheet = Rc::new(sheet.clone());
    let scale = Rc::new(Cell::new(1.0f64));
    let render = {
        let scroll = scroll.clone();
        let note = note.clone();
        let sheet = sheet.clone();
        move |value: f64| {
            let (grid, truncated) = build_office_sheet_grid(&sheet, value);
            scroll.set_child(Some(&grid));
            note.set_visible(truncated);
        }
    };
    render(scale.get());
    {
        let scale = scale.clone();
        let render = render.clone();
        let label = zoom_label.clone();
        zoom_out.connect_clicked(move |_| {
            scale.set((scale.get() - 0.1).max(0.5));
            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render(scale.get());
        });
    }
    {
        let scale = scale.clone();
        let render = render.clone();
        let label = zoom_label.clone();
        zoom_in.connect_clicked(move |_| {
            scale.set((scale.get() + 0.1).min(3.0));
            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render(scale.get());
        });
    }
    zoom_reset.connect_clicked(move |_| {
        scale.set(1.0);
        zoom_label.set_text("100%");
        render(1.0);
    });
}

fn build_office_slides_notebook(slides: &[serde_json::Value], width: f64, height: f64, scale: f64) -> gtk::Notebook {
    let notebook = gtk::Notebook::new();
    notebook.set_hexpand(true);
    notebook.set_vexpand(true);
    for (index, slide) in slides.iter().enumerate() {
        let canvas = gtk::Fixed::new();
        let slide_width = (width.clamp(320.0, 2400.0) * scale).clamp(240.0, 4800.0) as i32;
        let slide_height = (height.clamp(180.0, 1600.0) * scale).clamp(135.0, 3200.0) as i32;
        canvas.set_size_request(slide_width, slide_height);
        let background = safe_office_color(&slide["back"]);
        let background2 = safe_office_color(&slide["back2"]);
        if background.is_some() || background2.is_some() {
            let css = gtk::CssProvider::new();
            let first = background.unwrap_or("#ffffff");
            let style = if let Some(second) = background2 {
                format!("fixed {{ background: linear-gradient(90deg, {first}, {second}); }}")
            } else {
                format!("fixed {{ background-color: {first}; }}")
            };
            css.load_from_data(&style);
            canvas.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        if let Some(items) = slide["items"].as_array() {
            for item in items {
                let x = (item["x"].as_f64().unwrap_or(0.0) * scale).clamp(0.0, slide_width as f64) as f32;
                let y = (item["y"].as_f64().unwrap_or(0.0) * scale).clamp(0.0, slide_height as f64) as f32;
                let w = (item["w"].as_f64().unwrap_or(180.0) * scale).clamp(24.0, slide_width as f64) as i32;
                let h = (item["h"].as_f64().unwrap_or(48.0) * scale).clamp(20.0, slide_height as f64) as i32;
                let widget: gtk::Widget = if let Some(uri) = item["picture"].as_str().filter(|value| value.starts_with("file://")) {
                    let picture = gtk::Picture::for_file(&gtk::gio::File::for_uri(uri));
                    picture.set_can_shrink(true);
                    picture.set_keep_aspect_ratio(true);
                    picture.upcast()
                } else {
                    let label = office_page_label(item["html"].as_str().unwrap_or(""), scale);
                    label.set_size_request(w, h);
                    let frame = gtk::Frame::new(None);
                    frame.set_child(Some(&label));
                    let fill = safe_office_color(&item["fill"]);
                    let line = safe_office_color(&item["line"]);
                    if fill.is_some() || line.is_some() {
                        let css = gtk::CssProvider::new();
                        let mut rules = String::new();
                        if let Some(fill) = fill {
                            rules.push_str(&format!("background-color: {fill};"));
                        }
                        if let Some(line) = line {
                            rules.push_str(&format!("border: 1px solid {line};"));
                        }
                        if item["shape"].as_str() == Some("ellipse") {
                            rules.push_str("border-radius: 9999px;");
                        }
                        css.load_from_data(&format!("frame {{ {rules} }}"));
                        frame.style_context().add_provider(&css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
                    }
                    frame.upcast()
                };
                widget.set_size_request(w, h);
                canvas.put(&widget, x as f64, y as f64);
            }
        }
        let scroll = gtk::ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .child(&canvas)
            .build();
        notebook.append_page(&scroll, Some(&gtk::Label::new(Some(&format!("Slide {}", index + 1)))));
    }
    notebook
}

fn append_office_slides(body: &gtk::Box, slides: &[serde_json::Value], width: f64, height: f64) {
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_halign(gtk::Align::Center);
    let zoom_out = gtk::Button::with_label("−");
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.add_css_class("numeric");
    let zoom_in = gtk::Button::with_label("+");
    let zoom_reset = gtk::Button::with_label("Reset");
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_label);
    toolbar.append(&zoom_in);
    toolbar.append(&zoom_reset);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.set_hexpand(true);
    content.set_vexpand(true);
    body.append(&toolbar);
    body.append(&content);
    let slides = Rc::new(slides.to_vec());
    let scale = Rc::new(Cell::new(1.0f64));
    let render = {
        let content = content.clone();
        let slides = slides.clone();
        move |value: f64| {
            while let Some(child) = content.first_child() {
                content.remove(&child);
            }
            content.append(&build_office_slides_notebook(&slides, width, height, value));
        }
    };
    render(scale.get());
    {
        let scale = scale.clone();
        let render = render.clone();
        let label = zoom_label.clone();
        zoom_out.connect_clicked(move |_| {
            scale.set((scale.get() - 0.1).max(0.5));
            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render(scale.get());
        });
    }
    {
        let scale = scale.clone();
        let render = render.clone();
        let label = zoom_label.clone();
        zoom_in.connect_clicked(move |_| {
            scale.set((scale.get() + 0.1).min(3.0));
            label.set_text(&format!("{}%", (scale.get() * 100.0).round() as u32));
            render(scale.get());
        });
    }
    zoom_reset.connect_clicked(move |_| {
        scale.set(1.0);
        zoom_label.set_text("100%");
        render(1.0);
    });
}

fn append_office_json(body: &gtk::Box, document: &serde_json::Value) {
    if !document["ok"].as_bool().unwrap_or(false) {
        append_quick_look_fallback(
            body,
            Path::new("document"),
            document["error"].as_str().filter(|value| !value.is_empty()).unwrap_or("The Office document could not be read"),
        );
        return;
    }
    let truncated = document["truncated"].as_bool().unwrap_or(false);
    match document["kind"].as_str().unwrap_or("") {
        "document" => {
            let pages = document["pages"].as_array().map(|values| {
                values.iter().filter_map(|value| value.as_str().map(str::to_string)).collect()
            }).unwrap_or_default();
            append_office_document(body, pages);
        }
        "sheet" => {
            let notebook = gtk::Notebook::new();
            notebook.set_hexpand(true);
            notebook.set_vexpand(true);
            if let Some(sheets) = document["sheets"].as_array() {
                for sheet in sheets {
                    let page = gtk::Box::new(gtk::Orientation::Vertical, 6);
                    append_office_sheet(&page, sheet);
                    let name = sheet["name"].as_str().unwrap_or("Sheet");
                    notebook.append_page(&page, Some(&gtk::Label::new(Some(name))));
                }
            }
            body.append(&notebook);
        }
        "slides" => {
            let slides = document["slides"].as_array().cloned().unwrap_or_default();
            append_office_slides(
                body,
                &slides,
                document["slide_width"].as_f64().unwrap_or(960.0),
                document["slide_height"].as_f64().unwrap_or(540.0),
            );
        }
        _ => append_quick_look_fallback(body, Path::new("document"), "This Office format has no GTK preview renderer yet"),
    }
    if truncated {
        let note = gtk::Label::new(Some("Some document content was truncated by the reader."));
        note.add_css_class("dim-label");
        note.set_halign(gtk::Align::Start);
        body.append(&note);
    }
}

fn append_office_pdf_fallback(body: &gtk::Box, path: &Path, reason: String) {
    let status = gtk::Label::new(Some(&format!("Native Office preview unavailable ({reason}). Trying PDF conversion…")));
    status.add_css_class("dim-label");
    status.set_wrap(true);
    body.append(&status);
    let (sender, receiver) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = sender.send(convert_office_to_pdf(&path));
    });
    let body = body.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
        match receiver.try_recv() {
            Ok(Ok(pdf)) => {
                body.remove(&status);
                append_pdf_preview(&body, &pdf);
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                status.set_text(&format!("Office preview unavailable: {error}"));
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("Office document conversion stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn append_office_preview(body: &gtk::Box, path: &Path) {
    let status = gtk::Label::new(Some("Reading Office document…"));
    status.add_css_class("dim-label");
    status.set_wrap(true);
    body.append(&status);
    let path = path.to_path_buf();
    let body = body.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
        let json = loaf_core::office::open_json(&path);
        if json.is_empty() {
            return gtk::glib::ControlFlow::Continue;
        }
        body.remove(&status);
        match serde_json::from_str::<serde_json::Value>(&json) {
            Ok(document) if document["ok"].as_bool().unwrap_or(false) => append_office_json(&body, &document),
            Ok(document) => {
                let reason = document["error"].as_str().filter(|value| !value.is_empty())
                    .unwrap_or("the native reader could not parse this file").to_string();
                append_office_pdf_fallback(&body, &path, reason);
            }
            Err(error) => append_quick_look_fallback(&body, &path, &format!("Office reader returned invalid data: {error}")),
        }
        gtk::glib::ControlFlow::Break
    });
}

fn audio_artwork_cache_path(path: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().hash(&mut hasher);
    let metadata = std::fs::metadata(path).ok();
    let modified = metadata.as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let size = metadata.map(|meta| meta.len()).unwrap_or(0);
    std::env::temp_dir()
        .join("loaf-gtk-audio-artwork")
        .join(format!("{:016x}-{modified}-{size}.jpg", hasher.finish()))
}

fn extract_audio_artwork(path: &Path) -> Option<PathBuf> {
    let output = audio_artwork_cache_path(path);
    if output.is_file() && std::fs::metadata(&output).ok()?.len() > 0 {
        return Some(output);
    }
    let parent = output.parent()?;
    std::fs::create_dir_all(parent).ok()?;
    let result = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-frames:v", "1", "-vf", "scale=512:512:force_original_aspect_ratio=decrease"])
        .arg(&output)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if result.status.success() && output.is_file() && std::fs::metadata(&output).ok()?.len() > 0 {
        Some(output)
    } else {
        let _ = std::fs::remove_file(output);
        None
    }
}

fn format_media_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return String::new();
    }
    let total = seconds.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

fn read_audio_tags(path: &Path) -> (String, String, String, String) {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v", "error", "-show_entries", "format=duration:format_tags=title,artist,album",
            "-of", "json",
        ])
        .arg(path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(output) = output else { return (String::new(), String::new(), String::new(), String::new()) };
    if !output.status.success() {
        return (String::new(), String::new(), String::new(), String::new());
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    let tags = &value["format"]["tags"];
    let get = |wanted: &str| {
        tags.as_object()
            .and_then(|object| object.iter().find(|(key, _)| key.eq_ignore_ascii_case(wanted)))
            .and_then(|(_, value)| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("")
            .to_string()
    };
    let duration = value["format"]["duration"].as_str()
        .and_then(|value| value.parse::<f64>().ok())
        .map(format_media_duration)
        .unwrap_or_default();
    (get("title"), get("artist"), get("album"), duration)
}

fn append_media_preview(body: &gtk::Box, path: &Path, is_audio: bool, is_gif: bool) {
    let file = gtk::gio::File::for_path(path);
    if is_audio {
        let media = gtk::MediaFile::for_file(&file);
        media.set_volume(0.8);
        media.play();

        let artwork = gtk::Image::from_icon_name("audio-x-generic-symbolic");
        artwork.set_pixel_size(96);
        artwork.set_halign(gtk::Align::Center);
        let title = gtk::Label::new(Some(
            path.file_name().and_then(|value| value.to_str()).unwrap_or("Audio"),
        ));
        title.add_css_class("title-2");
        title.set_wrap(true);
        title.set_justify(gtk::Justification::Center);
        let artist = gtk::Label::new(None);
        artist.add_css_class("dim-label");
        artist.set_visible(false);
        let album = gtk::Label::new(None);
        album.add_css_class("dim-label");
        album.set_visible(false);
        let duration = gtk::Label::new(None);
        duration.add_css_class("dim-label");
        duration.set_visible(false);
        let controls = gtk::MediaControls::new(Some(&media));
        controls.set_hexpand(true);
        body.set_valign(gtk::Align::Center);
        body.append(&artwork);
        body.append(&title);
        body.append(&artist);
        body.append(&album);
        body.append(&duration);
        body.append(&controls);
        let (sender, receiver) = std::sync::mpsc::channel();
        let metadata_path = path.to_path_buf();
        std::thread::spawn(move || {
            let tags = read_audio_tags(&metadata_path);
            let artwork_path = extract_audio_artwork(&metadata_path);
            let _ = sender.send((tags, artwork_path));
        });
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
            match receiver.try_recv() {
                Ok(((tag_title, tag_artist, tag_album, tag_duration), artwork_path)) => {
                    if let Some(artwork_path) = artwork_path {
                        if let Some(path) = artwork_path.to_str() {
                            artwork.set_from_file(Some(path));
                            artwork.set_pixel_size(240);
                        }
                    }
                    if !tag_title.is_empty() { title.set_text(&tag_title); }
                    if !tag_artist.is_empty() {
                        artist.set_text(&tag_artist);
                        artist.set_visible(true);
                    }
                    if !tag_album.is_empty() {
                        album.set_text(&tag_album);
                        album.set_visible(true);
                    }
                    if !tag_duration.is_empty() {
                        duration.set_text(&format!("Duration · {tag_duration}"));
                        duration.set_visible(true);
                    }
                    gtk::glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => gtk::glib::ControlFlow::Break,
            }
        });
    } else {
        let video = gtk::Video::for_file(Some(&file));
        video.set_autoplay(true);
        video.set_loop(is_gif);
        video.set_hexpand(true);
        video.set_vexpand(true);
        video.set_halign(gtk::Align::Fill);
        video.set_valign(gtk::Align::Fill);
        body.append(&video);
        if let Some(stream) = video.media_stream() {
            let controls = gtk::MediaControls::new(Some(&stream));
            controls.set_hexpand(true);
            body.append(&controls);
        }
    }
}

fn pdf_cache_path(path: &Path, page: u32, width: u32) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().hash(&mut hasher);
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir()
        .join("loaf-gtk-pdf-preview")
        .join(format!("{:016x}-{}", hasher.finish(), modified))
        .join(format!("page-{page}-{width}.png"))
}

fn render_pdf_page(path: &Path, page: u32, width: u32) -> Result<(PathBuf, u32), String> {
    let output = pdf_cache_path(path, page, width);
    if output.is_file() {
        let count = pdf_page_count(path).unwrap_or(page);
        return Ok((output, count));
    }
    let parent = output.parent().ok_or("Invalid PDF preview cache path")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let count = pdf_page_count(path).unwrap_or(page);
    if count > 0 && page > count {
        return Err(format!("Page {page} is outside this document's {count} pages"));
    }
    let prefix = output.with_extension("");
    let result = std::process::Command::new("pdftoppm")
        .args([
            "-png", "-singlefile", "-cropbox", "-f", &page.to_string(),
            "-l", &page.to_string(), "-scale-to-x", &width.to_string(), "-scale-to-y", "-1",
        ])
        .arg(path)
        .arg(&prefix)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|error| format!("Could not start pdftoppm: {error}. Install poppler-utils."))?;
    if !result.status.success() || !output.is_file() {
        let detail = String::from_utf8_lossy(&result.stderr);
        return Err(detail.lines().last().unwrap_or("PDF page rendering failed").to_string());
    }
    Ok((output, count))
}

fn pdf_page_count(path: &Path) -> Option<u32> {
    let output = std::process::Command::new("pdfinfo").arg(path).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|value| value.trim().parse().ok())
}

fn request_pdf_page(
    path: PathBuf,
    page: u32,
    picture: gtk::Picture,
    page_label: gtk::Label,
    status: gtk::Label,
    page_count: Rc<Cell<u32>>,
    previous: gtk::Button,
    next: gtk::Button,
    render_width: u32,
) {
    status.set_text(&format!("Rendering page {page}…"));
    previous.set_sensitive(false);
    next.set_sensitive(false);
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(render_pdf_page(&path, page, render_width));
    });
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(40), move || {
        match receiver.try_recv() {
            Ok(Ok((rendered, count))) => {
                picture.set_file(Some(&gtk::gio::File::for_path(rendered)));
                page_count.set(count.max(page));
                page_label.set_text(&format!("Page {page} of {}", page_count.get()));
                previous.set_sensitive(page > 1);
                next.set_sensitive(page < page_count.get());
                status.set_text("");
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                page_label.set_text(&format!("Page {page}"));
                previous.set_sensitive(page > 1);
                next.set_sensitive(page < page_count.get());
                status.set_text(&format!("PDF preview unavailable: {error}"));
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("PDF page rendering stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn pdf_matching_pages(extracted_text: &str, query: &str) -> Vec<u32> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() { return Vec::new(); }
    extracted_text.split('\u{000c}').enumerate()
        .filter_map(|(index, page)| page.to_lowercase().contains(&needle).then_some(index as u32 + 1))
        .collect()
}

fn pdf_match_index_after_move(current: usize, length: usize, delta: isize) -> usize {
    if length == 0 { return 0; }
    (current as isize + delta).rem_euclid(length as isize) as usize
}

fn navigate_pdf_match(
    delta: isize,
    path: &Path,
    matches: &Rc<RefCell<Vec<u32>>>,
    match_index: &Rc<Cell<usize>>,
    current_page: &Rc<Cell<u32>>,
    picture: &gtk::Picture,
    page_label: &gtk::Label,
    status: &gtk::Label,
    page_count: &Rc<Cell<u32>>,
    previous: &gtk::Button,
    next: &gtk::Button,
    render_width: &Rc<Cell<u32>>,
    match_label: &gtk::Label,
) {
    let pages = matches.borrow();
    if pages.is_empty() { return; }
    let index = pdf_match_index_after_move(match_index.get(), pages.len(), delta);
    match_index.set(index);
    let page = pages[index];
    current_page.set(page);
    match_label.set_text(&format!("{} / {}", index + 1, pages.len()));
    request_pdf_page(
        path.to_path_buf(), page, picture.clone(), page_label.clone(), status.clone(),
        page_count.clone(), previous.clone(), next.clone(), render_width.get(),
    );
}

fn pdf_clamp_page_number(requested: i32, page_count: u32) -> u32 {
    let requested = requested.max(1) as u32;
    if page_count == 0 { requested } else { requested.min(page_count) }
}

fn pdf_fit_width_render_size(viewport_width: i32) -> u32 {
    viewport_width.saturating_sub(32).clamp(700, 2800) as u32
}

fn append_pdf_preview(body: &gtk::Box, path: &Path) {
    let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    toolbar.set_halign(gtk::Align::Center);
    let previous = gtk::Button::with_label("Previous");
    previous.set_sensitive(false);
    let page_label = gtk::Label::new(Some("Loading document…"));
    page_label.add_css_class("numeric");
    let next = gtk::Button::with_label("Next");
    next.set_sensitive(false);
    let zoom_out = gtk::Button::with_label("−");
    zoom_out.set_tooltip_text(Some("Zoom out"));
    let zoom_label = gtk::Label::new(Some("100%"));
    zoom_label.add_css_class("numeric");
    let zoom_in = gtk::Button::with_label("+");
    zoom_in.set_tooltip_text(Some("Zoom in"));
    let zoom_reset = gtk::Button::with_label("Reset");
    zoom_reset.set_tooltip_text(Some("Reset zoom to 100%"));
    let fit_width = gtk::Button::with_label("Fit Width");
    fit_width.set_tooltip_text(Some("Fit the PDF page to the available viewer width"));
    toolbar.append(&previous);
    toolbar.append(&page_label);
    toolbar.append(&next);
    toolbar.append(&zoom_out);
    toolbar.append(&zoom_label);
    toolbar.append(&zoom_in);
    toolbar.append(&zoom_reset);
    toolbar.append(&fit_width);
    let page_jump = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    let page_jump_label = gtk::Label::new(Some("Go to:"));
    let page_jump_input = gtk::SpinButton::with_range(1.0, 9999.0, 1.0);
    page_jump_input.set_value(1.0);
    page_jump_input.set_size_request(72, -1);
    page_jump_input.set_numeric(true);
    let page_jump_button = gtk::Button::with_label("Go");
    page_jump.append(&page_jump_label);
    page_jump.append(&page_jump_input);
    page_jump.append(&page_jump_button);
    toolbar.append(&page_jump);
    let search_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Find text in PDF"));
    search_entry.set_size_request(220, -1);
    let find_button = gtk::Button::with_label("Find");
    let previous_match = gtk::Button::with_label("Previous match");
    previous_match.set_sensitive(false);
    let match_label = gtk::Label::new(Some("No matches"));
    match_label.add_css_class("numeric");
    let next_match = gtk::Button::with_label("Next match");
    next_match.set_sensitive(false);
    search_toolbar.append(&search_entry);
    search_toolbar.append(&find_button);
    search_toolbar.append(&previous_match);
    search_toolbar.append(&match_label);
    search_toolbar.append(&next_match);

    let status = gtk::Label::new(Some("Preparing PDF preview…"));
    status.add_css_class("dim-label");
    let picture = gtk::Picture::new();
    picture.set_can_shrink(true);
    picture.set_keep_aspect_ratio(true);
    picture.set_hexpand(true);
    picture.set_vexpand(true);
    picture.set_halign(gtk::Align::Center);
    picture.set_valign(gtk::Align::Start);
    let scroll = gtk::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&picture)
        .build();
    body.append(&toolbar);
    body.append(&search_toolbar);
    body.append(&status);
    body.append(&scroll);

    let current_page = Rc::new(Cell::new(1u32));
    let page_count = Rc::new(Cell::new(0u32));
    let render_width = Rc::new(Cell::new(1400u32));
    let matching_pages = Rc::new(RefCell::new(Vec::<u32>::new()));
    let match_index = Rc::new(Cell::new(0usize));
    let search_generation = Rc::new(Cell::new(0u64));
    {
        let path = path.to_path_buf();
        let page_input = page_jump_input.clone();
        let current = current_page.clone();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let count = page_count.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let width = render_width.clone();
        page_jump_button.connect_clicked(move |_| {
            let requested = page_input.value_as_int();
            let page = pdf_clamp_page_number(requested, count.get());
            page_input.set_value(page as f64);
            current.set(page);
            request_pdf_page(
                path.clone(), page, picture.clone(), page_label.clone(), status.clone(),
                count.clone(), previous_button.clone(), next_button.clone(), width.get(),
            );
        });
    }
    {
        let path = path.to_path_buf();
        let query_entry = search_entry.clone();
        let status = status.clone();
        let generation = search_generation.clone();
        let matches = matching_pages.clone();
        let match_index = match_index.clone();
        let current = current_page.clone();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let page_count = page_count.clone();
        let previous = previous.clone();
        let next = next.clone();
        let width = render_width.clone();
        let match_label = match_label.clone();
        let previous_match = previous_match.clone();
        let next_match = next_match.clone();
        find_button.connect_clicked(move |_| {
            let query = query_entry.text().to_string();
            if query.trim().is_empty() {
                status.set_text("Enter text to search for");
                return;
            }
            let request_id = generation.get().wrapping_add(1);
            generation.set(request_id);
            status.set_text("Searching PDF text…");
            match_label.set_text("Searching…");
            previous_match.set_sensitive(false);
            next_match.set_sensitive(false);
            matches.borrow_mut().clear();
            let (sender, receiver) = std::sync::mpsc::channel();
            let worker_path = path.clone();
            let worker_query = query.clone();
            std::thread::spawn(move || {
                let result = std::process::Command::new("pdftotext")
                    .args(["-layout"])
                    .arg(&worker_path)
                    .arg("-")
                    .output()
                    .map_err(|error| format!("PDF text search requires Poppler pdftotext: {error}"))
                    .and_then(|output| {
                        if !output.status.success() {
                            return Err(String::from_utf8_lossy(&output.stderr).lines().last()
                                .unwrap_or("Could not extract searchable PDF text").to_string());
                        }
                        let text = String::from_utf8_lossy(&output.stdout);
                        Ok(pdf_matching_pages(&text, &worker_query))
                    });
                let _ = sender.send(result);
            });
            let generation = generation.clone();
            let matches = matches.clone();
            let match_index = match_index.clone();
            let current = current.clone();
            let picture = picture.clone();
            let page_label = page_label.clone();
            let status = status.clone();
            let page_count = page_count.clone();
            let previous = previous.clone();
            let next = next.clone();
            let width = width.clone();
            let match_label = match_label.clone();
            let previous_match = previous_match.clone();
            let next_match = next_match.clone();
            let query = query.clone();
            let search_path = path.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                if generation.get() != request_id {
                    return gtk::glib::ControlFlow::Break;
                }
                match receiver.try_recv() {
                    Ok(Ok(found)) => {
                        *matches.borrow_mut() = found;
                        match_index.set(0);
                        let found_count = matches.borrow().len();
                        previous_match.set_sensitive(found_count > 1);
                        next_match.set_sensitive(found_count > 1);
                        if found_count == 0 {
                            match_label.set_text("No matches");
                            status.set_text(&format!("No matches for “{query}”"));
                        } else {
                            let page = matches.borrow()[0];
                            current.set(page);
                            match_label.set_text(&format!("1 / {found_count}"));
                            status.set_text(&format!("Found matches on {found_count} page(s)"));
                            request_pdf_page(
                                search_path.clone(), page, picture.clone(), page_label.clone(), status.clone(),
                                page_count.clone(), previous.clone(), next.clone(), width.get(),
                            );
                        }
                        gtk::glib::ControlFlow::Break
                    }
                    Ok(Err(error)) => {
                        status.set_text(&error);
                        match_label.set_text("Search unavailable");
                        previous_match.set_sensitive(false);
                        next_match.set_sensitive(false);
                        gtk::glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        status.set_text("PDF text search stopped unexpectedly");
                        gtk::glib::ControlFlow::Break
                    }
                }
            });
        });
    }
    {
        let path = path.to_path_buf();
        let matches = matching_pages.clone();
        let match_index = match_index.clone();
        let current = current_page.clone();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let page_count = page_count.clone();
        let previous = previous.clone();
        let next = next.clone();
        let width = render_width.clone();
        let label = match_label.clone();
        previous_match.connect_clicked(move |_| {
            navigate_pdf_match(-1, &path, &matches, &match_index, &current, &picture, &page_label, &status, &page_count, &previous, &next, &width, &label);
        });
    }
    {
        let path = path.to_path_buf();
        let matches = matching_pages.clone();
        let match_index = match_index.clone();
        let current = current_page.clone();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let page_count = page_count.clone();
        let previous = previous.clone();
        let next = next.clone();
        let width = render_width.clone();
        let label = match_label.clone();
        next_match.connect_clicked(move |_| {
            navigate_pdf_match(1, &path, &matches, &match_index, &current, &picture, &page_label, &status, &page_count, &previous, &next, &width, &label);
        });
    }
    {
        let path = path.to_path_buf();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let count = page_count.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let current = current_page.clone();
        let width = render_width.clone();
        previous.connect_clicked(move |_| {
            let page = current.get().saturating_sub(1).max(1);
            current.set(page);
            request_pdf_page(path.clone(), page, picture.clone(), page_label.clone(), status.clone(), count.clone(), previous_button.clone(), next_button.clone(), width.get());
        });
    }
    {
        let path = path.to_path_buf();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let count = page_count.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let current = current_page.clone();
        let width = render_width.clone();
        next.connect_clicked(move |_| {
            let page = (current.get() + 1).min(count.get().max(1));
            current.set(page);
            request_pdf_page(path.clone(), page, picture.clone(), page_label.clone(), status.clone(), count.clone(), previous_button.clone(), next_button.clone(), width.get());
        });
    }
    let update_zoom = {
        let zoom_label = zoom_label.clone();
        let width = render_width.clone();
        move || zoom_label.set_text(&format!("{}%", width.get() * 100 / 1400))
    };
    {
        let path = path.to_path_buf();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let count = page_count.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let current = current_page.clone();
        let width = render_width.clone();
        let update_zoom = update_zoom.clone();
        zoom_out.connect_clicked(move |_| {
            width.set(width.get().saturating_sub(140).max(700));
            update_zoom();
            request_pdf_page(path.clone(), current.get(), picture.clone(), page_label.clone(), status.clone(), count.clone(), previous_button.clone(), next_button.clone(), width.get());
        });
    }
    {
        let path = path.to_path_buf();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let count = page_count.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let current = current_page.clone();
        let width = render_width.clone();
        let update_zoom = update_zoom.clone();
        zoom_in.connect_clicked(move |_| {
            width.set((width.get() + 140).min(2800));
            update_zoom();
            request_pdf_page(path.clone(), current.get(), picture.clone(), page_label.clone(), status.clone(), count.clone(), previous_button.clone(), next_button.clone(), width.get());
        });
    }
    {
        let path = path.to_path_buf();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let count = page_count.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let current = current_page.clone();
        let width = render_width.clone();
        let update_zoom = update_zoom.clone();
        zoom_reset.connect_clicked(move |_| {
            width.set(1400);
            update_zoom();
            request_pdf_page(path.clone(), current.get(), picture.clone(), page_label.clone(), status.clone(), count.clone(), previous_button.clone(), next_button.clone(), width.get());
        });
    }
    {
        let path = path.to_path_buf();
        let picture = picture.clone();
        let page_label = page_label.clone();
        let status = status.clone();
        let count = page_count.clone();
        let previous_button = previous.clone();
        let next_button = next.clone();
        let current = current_page.clone();
        let width = render_width.clone();
        let scroll = scroll.clone();
        let zoom_label = zoom_label.clone();
        fit_width.connect_clicked(move |_| {
            let target = pdf_fit_width_render_size(scroll.width());
            width.set(target);
            zoom_label.set_text("Fit width");
            request_pdf_page(path.clone(), current.get(), picture.clone(), page_label.clone(), status.clone(), count.clone(), previous_button.clone(), next_button.clone(), width.get());
        });
    }
    request_pdf_page(path.to_path_buf(), 1, picture, page_label, status, page_count, previous, next, render_width.get());
}

fn append_quick_look_fallback(body: &gtk::Box, path: &Path, message: &str) {
    let icon_name = if path.is_dir() { "folder-symbolic" } else { "text-x-generic-symbolic" };
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(64);
    icon.add_css_class("dim-label");
    icon.set_halign(gtk::Align::Center);
    let title = gtk::Label::new(Some(
        path.file_name().and_then(|value| value.to_str()).unwrap_or("Item"),
    ));
    title.add_css_class("title-2");
    title.set_wrap(true);
    title.set_justify(gtk::Justification::Center);
    let detail = gtk::Label::new(Some(message));
    detail.add_css_class("dim-label");
    detail.set_wrap(true);
    detail.set_justify(gtk::Justification::Center);
    body.set_valign(gtk::Align::Center);
    body.append(&icon);
    body.append(&title);
    body.append(&detail);
}

fn sync_list_selection(
    list: &gtk::ListBox,
    selected: &std::collections::HashSet<PathBuf>,
    current: &Path,
) {
    list.unselect_all();
    let mut child = list.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() else { continue };
        let Some(name) = row.tooltip_text() else { continue };
        if selected.contains(&entry_path(&current, name.as_str())) {
            list.select_row(Some(row));
        }
    }
}

fn sync_grid_selection(
    grid: &gtk::FlowBox,
    selected: &std::collections::HashSet<PathBuf>,
    current: &Path,
) {
    grid.unselect_all();
    let mut child = grid.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        let Some(card) = widget.downcast_ref::<gtk::FlowBoxChild>() else { continue };
        let Some(name) = card.tooltip_text() else { continue };
        if selected.contains(&entry_path(&current, name.as_str())) {
            grid.select_child(card);
        }
    }
}

fn connect_sort_header(
    button: &gtk::Button,
    sort_index: u32,
    sort_by: &gtk::DropDown,
    sort_direction: &gtk::ToggleButton,
) {
    let sort_by = sort_by.clone();
    let direction = sort_direction.clone();
    button.set_tooltip_text(Some("Sort by this column"));
    button.connect_clicked(move |_| {
        if sort_by.selected() == sort_index {
            direction.set_active(!direction.is_active());
        } else {
            sort_by.set_selected(sort_index);
            direction.set_active(true);
        }
    });
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}

fn switch_tab_by_id<F: Fn(), S: Fn()>(
    nav: &Rc<RefCell<Navigation>>, secondary: &Rc<RefCell<Navigation>>,
    buttons: &Rc<RefCell<Vec<gtk::Button>>>, tab_id: u64, refresh: &F, refresh_secondary: &S,
) {
    let secondary_snapshot = SecondarySnapshot::from_navigation(&secondary.borrow());
    let (index, target, restored_view, restored_secondary) = {
        let mut state = nav.borrow_mut();
        let Some(index) = state.tab_ids.iter().position(|id| *id == tab_id) else { return; };
        let old = state.active_tab;
        if old < state.tab_back.len() {
            state.tab_back[old] = state.back.clone();
            state.tab_forward[old] = state.forward.clone();
            state.tab_views[old] = state.view.clone();
            state.tab_secondary[old] = secondary_snapshot;
        }
        state.active_tab = index;
        state.back = state.tab_back[index].clone();
        state.forward = state.tab_forward[index].clone();
        (index, state.tabs[index].clone(), state.tab_views[index].clone(), state.tab_secondary[index].clone())
    };
    restored_secondary.restore_into(&mut secondary.borrow_mut());
    set_active_tab_button(buttons, index);
    navigate(nav, &target, false);
    nav.borrow_mut().view = restored_view;
    refresh();
    refresh_secondary();
}

fn move_active_tab(
    nav: &Rc<RefCell<Navigation>>,
    strip: &gtk::Box,
    buttons: &Rc<RefCell<Vec<gtk::Button>>>,
    delta: isize,
) {
    let (from, to) = {
        let mut state = nav.borrow_mut();
        let len = state.tabs.len();
        if len < 2 {
            return;
        }
        let from = state.active_tab;
        let to = (from as isize + delta).clamp(0, len as isize - 1) as usize;
        if from == to {
            return;
        }
        state.tabs.swap(from, to);
        state.tab_back.swap(from, to);
        state.tab_forward.swap(from, to);
        state.tab_views.swap(from, to);
        state.tab_secondary.swap(from, to);
        state.tab_labels.swap(from, to);
        state.tab_ids.swap(from, to);
        state.active_tab = to;
        (from, to)
    };

    let mut tab_buttons = buttons.borrow_mut();
    tab_buttons.swap(from, to);
    let moved = tab_buttons[to].clone();
    strip.remove(&moved);
    if to == 0 {
        strip.prepend(&moved);
    } else {
        let previous = tab_buttons[to - 1].clone();
        strip.insert_child_after(&moved, Some(&previous));
    }
    drop(tab_buttons);
    set_active_tab_button(buttons, to);
}

fn close_tab_by_id<F: Fn(), S: Fn()>(
    nav: &Rc<RefCell<Navigation>>, secondary: &Rc<RefCell<Navigation>>,
    strip: &gtk::Box, buttons: &Rc<RefCell<Vec<gtk::Button>>>, tab_id: u64,
    refresh: &F, refresh_secondary: &S,
) {
    let secondary_snapshot = SecondarySnapshot::from_navigation(&secondary.borrow());
    let (removed_index, active_index, was_active, target, restored_view, restored_secondary) = {
        let mut state = nav.borrow_mut();
        if state.tabs.len() <= 1 { return; }
        let Some(removed_index) = state.tab_ids.iter().position(|id| *id == tab_id) else { return; };
        let old_active = state.active_tab;
        if old_active < state.tab_back.len() {
            state.tab_back[old_active] = state.back.clone();
            state.tab_forward[old_active] = state.forward.clone();
            state.tab_views[old_active] = state.view.clone();
            state.tab_secondary[old_active] = secondary_snapshot;
        }
        let was_active = removed_index == old_active;
        state.tabs.remove(removed_index);
        state.tab_back.remove(removed_index);
        state.tab_forward.remove(removed_index);
        state.tab_views.remove(removed_index);
        state.tab_secondary.remove(removed_index);
        state.tab_labels.remove(removed_index);
        state.tab_ids.remove(removed_index);
        let active_index = if removed_index < old_active { old_active - 1 } else if was_active { removed_index.min(state.tabs.len() - 1) } else { old_active };
        state.active_tab = active_index;
        if was_active {
            state.back = state.tab_back[active_index].clone();
            state.forward = state.tab_forward[active_index].clone();
        }
        (removed_index, active_index, was_active, state.tabs[active_index].clone(),
         state.tab_views[active_index].clone(), state.tab_secondary[active_index].clone())
    };
    let removed_button = buttons.borrow_mut().remove(removed_index);
    strip.remove(&removed_button);
    set_active_tab_button(buttons, active_index);
    if was_active {
        restored_secondary.restore_into(&mut secondary.borrow_mut());
        navigate(nav, &target, false);
        nav.borrow_mut().view = restored_view;
        refresh();
        refresh_secondary();
    }
}

fn add_tab_middle_click_close<F: Fn() + 'static, S: Fn() + 'static>(
    button: &gtk::Button, nav: Rc<RefCell<Navigation>>, secondary: Rc<RefCell<Navigation>>,
    strip: gtk::Box, buttons: Rc<RefCell<Vec<gtk::Button>>>, tab_id: u64,
    refresh: F, refresh_secondary: S,
) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(2);
    gesture.connect_pressed(move |_, _, _, _| {
        close_tab_by_id(&nav, &secondary, &strip, &buttons, tab_id, &refresh, &refresh_secondary);
    });
    button.add_controller(gesture);
}

fn update_navigation_buttons(
    nav: &Rc<RefCell<Navigation>>,
    back: &gtk::Button,
    forward: &gtk::Button,
    up: &gtk::Button,
) {
    let state = nav.borrow();
    back.set_sensitive(!state.back.is_empty());
    forward.set_sensitive(!state.forward.is_empty());
    up.set_sensitive(parent_location(&state.current).is_some());
}

fn navigate(nav: &Rc<RefCell<Navigation>>, path: &Path, remember: bool) {
    let mut state = nav.borrow_mut();
    state.trash_mode = false;
    if let Some(button) = state.trash_action.as_ref() { button.set_visible(false); }
    if state.tabs.is_empty() {
        state.tabs.push(path.to_path_buf());
        state.tab_back.push(Vec::new());
        state.tab_forward.push(Vec::new());
        let initial_view = state.view.clone();
        state.tab_views.push(initial_view);
        state.tab_labels.push(gtk::Label::new(Some(&tab_title(path))));
        let recovered_tab_id = state.next_tab_id;
        state.next_tab_id = recovered_tab_id.saturating_add(1);
        state.tab_ids.push(recovered_tab_id);
        state.active_tab = 0;
    }
    let active = state.active_tab;
    if active < state.tabs.len() {
        state.tabs[active] = path.to_path_buf();
    }
    if state.current != path {
        // Selection is scoped to the directory being viewed. Keeping paths
        // selected across navigation can make bulk actions target files from
        // a previous folder (especially when switching tabs).
        state.view.clear_selection();
        state.view.set_filter("");
    }
    if remember && state.current != path {
        let old = state.current.clone();
        state.back.push(old);
        state.forward.clear();
    }
    state.current = path.to_path_buf();
    if let Some(label) = state.tab_labels.get(active) {
        label.set_text(&tab_title(path));
    }
}



fn set_active_tab_button(buttons: &Rc<RefCell<Vec<gtk::Button>>>, active: usize) {
    for (index, button) in buttons.borrow().iter().enumerate() {
        if index == active {
            button.add_css_class("suggested-action");
        } else {
            button.remove_css_class("suggested-action");
        }
    }
}

fn tab_title(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_str().unwrap_or("/"))
        .to_string()
}

fn archive_root_uri(archive_path: &Path) -> PathBuf {
    let uri = gtk::gio::File::for_path(archive_path).uri();
    PathBuf::from(format!("archive://{uri}!/"))
}

fn archive_member_uri(archive_path: &Path, member: &str, is_dir: bool) -> PathBuf {
    let uri = gtk::gio::File::for_path(archive_path).uri();
    let mut value = format!("archive://{uri}!/{}", member.trim_matches('/'));
    if is_dir && !value.ends_with('/') {
        value.push('/');
    }
    PathBuf::from(value)
}

fn parse_archive_location(location: &Path) -> Option<(PathBuf, String)> {
    let value = location.to_string_lossy();
    let rest = value.strip_prefix("archive://")?;
    let (archive_uri, member) = rest.split_once("!/")?;
    let archive_path = gtk::gio::File::for_uri(archive_uri).path()?;
    Some((archive_path, member.trim_matches('/').to_string()))
}

fn parent_location(path: &Path) -> Option<PathBuf> {
    if path == Path::new("recent://") || path == Path::new("starred://") {
        return None;
    }
    if let Some((archive, member)) = parse_archive_location(path) {
        if member.is_empty() {
            return None;
        }
        let parent = Path::new(&member).parent().unwrap_or(Path::new(""));
        return Some(archive_member_uri(&archive, &parent.to_string_lossy(), true));
    }
    path.parent().map(Path::to_path_buf)
}

fn archive_modified_epoch(value: &str) -> i64 {
    let Some((date, time)) = value.split_once(' ') else { return 0 };
    let mut date_parts = date.split('-');
    let (Some(year), Some(month), Some(day)) = (date_parts.next(), date_parts.next(), date_parts.next()) else { return 0 };
    let mut time_parts = time.split(':');
    let (Some(hour), Some(minute), Some(second)) = (time_parts.next(), time_parts.next(), time_parts.next()) else { return 0 };
    let parsed = (
        year.parse::<i32>(), month.parse::<u32>(), day.parse::<u32>(),
        hour.parse::<u32>(), minute.parse::<u32>(), second.parse::<u32>(),
    );
    match parsed {
        (Ok(y), Ok(m), Ok(d), Ok(h), Ok(min), Ok(sec)) => {
            listing::days_from_civil(y, m, d).saturating_mul(86_400)
                .saturating_add((h * 3600 + min * 60 + sec) as i64)
        }
        _ => 0,
    }
}

fn show_archive_browse_password_dialog(
    parent: &gtk::Window,
    archive_path: PathBuf,
    location_path: PathBuf,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let dialog = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(true)
        .title("Archive Password")
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Open", gtk::ResponseType::Accept);
    let password = gtk::PasswordEntry::new();
    password.set_show_peek_icon(true);
    password.set_placeholder_text(Some("Password"));
    dialog.content_area().append(&password);
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    let location_path = location_path.clone();
    let archive_path = archive_path.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let value = password.text().to_string();
            if value.is_empty() {
                status.set_text("Enter the archive password");
                return;
            }
            nav.borrow_mut().archive_passwords.insert(archive_path.clone(), value);
            dialog.close();
            populate_files(&list, &location_path, &nav, &location, &status);
        } else {
            dialog.close();
            status.set_text("Archive browsing cancelled");
        }
    });
    dialog.present();
}

fn populate_starred(
    list: &gtk::ListBox,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let mut entries = Vec::new();
    for path in loaf_core::xdg::starred() {
        let Ok(metadata) = std::fs::symlink_metadata(&path) else { continue };
        let name = path.file_name().map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let is_dir = metadata.is_dir();
        let is_symlink = metadata.file_type().is_symlink();
        let (icon, system_icon, category, thumbable) = listing::classify(&name, is_dir);
        let modified = metadata.modified().ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
            .unwrap_or(0);
        entries.push(listing::Entry {
            name: name.clone(),
            name_lower: name.to_lowercase(),
            path: path.to_string_lossy().to_string(),
            is_dir,
            is_symlink,
            is_hidden: name.starts_with('.'),
            size: metadata.len(),
            modified,
            icon,
            system_icon,
            category,
            thumbable,
            detail: "Starred".into(),
            display_name: name,
        });
    }
    {
        let mut state = nav.borrow_mut();
        state.directory_monitor = None;
        state.recursive_search_active = false;
        state.trash_mode = false;
        state.view.set_filter("");
        state.view.set_entries(entries.clone());
    }
    render_files(list, entries.clone(), nav, location, status);
    location.set_text("Starred");
    status.set_text(&format!("{} starred item(s)", entries.len()));
}

fn populate_recent(
    list: &gtk::ListBox,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let mut entries = Vec::new();
    for path in loaf_core::xdg::recent_files(500) {
        let Ok(metadata) = std::fs::symlink_metadata(&path) else { continue };
        let name = path.file_name().map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let is_dir = metadata.is_dir();
        let is_symlink = metadata.file_type().is_symlink();
        let (icon, system_icon, category, thumbable) = listing::classify(&name, is_dir);
        let modified = metadata.modified().ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
            .unwrap_or(0);
        entries.push(listing::Entry {
            name: name.clone(),
            name_lower: name.to_lowercase(),
            path: path.to_string_lossy().to_string(),
            is_dir,
            is_symlink,
            is_hidden: name.starts_with('.'),
            size: metadata.len(),
            modified,
            icon,
            system_icon,
            category,
            thumbable,
            detail: "Recent".into(),
            display_name: name,
        });
    }
    {
        let mut state = nav.borrow_mut();
        state.directory_monitor = None;
        state.recursive_search_active = false;
        state.trash_mode = false;
        state.view.set_filter("");
        state.view.set_entries(entries.clone());
    }
    render_files(list, entries.clone(), nav, location, status);
    location.set_text("Recent");
    status.set_text(&format!("{} recent item(s)", entries.len()));
}

fn populate_archive(
    list: &gtk::ListBox,
    location_path: &Path,
    archive_path: &Path,
    inner: &str,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let password = nav.borrow().archive_passwords.get(archive_path).cloned().unwrap_or_default();
    let archive_entries = match loaf_core::archive::list(archive_path, &password) {
        Ok(entries) => loaf_core::archive::with_implied_dirs(entries),
        Err(loaf_core::archive::ArchiveError::NeedPassword) => {
            if let Some(parent) = list.root().and_downcast::<gtk::Window>() {
                show_archive_browse_password_dialog(
                    &parent,
                    archive_path.to_path_buf(),
                    location_path.to_path_buf(),
                    nav,
                    list,
                    location,
                    status,
                );
            } else {
                status.set_text("This archive requires a password");
            }
            return;
        }
        Err(error) => {
            status.set_text(&format!("Could not read archive: {error}"));
            return;
        }
    };
    let prefix = if inner.is_empty() { String::new() } else { format!("{inner}/") };
    let mut entries = Vec::new();
    if !inner.is_empty() {
        let parent = Path::new(inner).parent().unwrap_or(Path::new(""));
        let parent_member = parent.to_string_lossy();
        let parent_uri = archive_member_uri(archive_path, &parent_member, true);
        entries.push(listing::Entry {
            name: "..".into(),
            name_lower: "..".into(),
            path: parent_uri.to_string_lossy().to_string(),
            is_dir: true,
            is_symlink: false,
            is_hidden: false,
            size: 0,
            modified: 0,
            icon: "folder",
            system_icon: "folder",
            category: "folder",
            thumbable: false,
            detail: archive_path.to_string_lossy().to_string(),
            display_name: "..".into(),
        });
    }
    for item in archive_entries {
        if !item.path.starts_with(&prefix) {
            continue;
        }
        let relative = &item.path[prefix.len()..];
        if relative.is_empty() || relative.contains('/') {
            continue;
        }
        let name = relative.to_string();
        let (icon, system_icon, category, thumbable) = listing::classify(&name, item.is_dir);
        let member_uri = archive_member_uri(archive_path, &item.path, item.is_dir);
        entries.push(listing::Entry {
            name: name.clone(),
            name_lower: name.to_lowercase(),
            path: member_uri.to_string_lossy().to_string(),
            is_dir: item.is_dir,
            is_symlink: false,
            is_hidden: name.starts_with('.'),
            size: item.size,
            modified: archive_modified_epoch(&item.modified),
            icon,
            system_icon,
            category,
            thumbable,
            detail: archive_path.to_string_lossy().to_string(),
            display_name: name,
        });
    }
    {
        let mut state = nav.borrow_mut();
        state.directory_monitor = None;
        state.recursive_search_active = false;
        state.trash_mode = false;
        state.view.set_filter("");
        state.view.set_entries(entries.clone());
    }
    render_files(list, entries.clone(), nav, location, status);
    location.set_text(&location_path.to_string_lossy());
    status.set_text(&format!(
        "{} — {} item(s)",
        archive_path.file_name().unwrap_or_default().to_string_lossy(),
        entries.len()
    ));
}

fn open_archive_member(uri: &Path, password: &str, status: &gtk::Label) {
    let Some((archive_path, member)) = parse_archive_location(uri) else {
        status.set_text("Invalid archive member location");
        return;
    };
    if member.is_empty() {
        return;
    }
    static NEXT_MEMBER_OPEN_ID: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_MEMBER_OPEN_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let output_dir = std::env::temp_dir().join(format!("loaf-archive-member-{}-{id}", std::process::id()));
    status.set_text("Extracting archive member…");
    let (sender, receiver) = std::sync::mpsc::channel();
    let archive_for_worker = archive_path.clone();
    let member_for_worker = member.clone();
    let password_for_worker = password.to_string();
    let output_dir_for_worker = output_dir.clone();
    std::thread::spawn(move || {
        let result = std::fs::create_dir_all(&output_dir_for_worker)
            .map_err(|error| error.to_string())
            .and_then(|_| loaf_core::archive::extract_member(
                &archive_for_worker,
                &member_for_worker,
                &output_dir_for_worker,
                &password_for_worker,
            ).map_err(|error| error.to_string()));
        let _ = sender.send(result);
    });
    let status = status.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        match receiver.try_recv() {
            Ok(Ok(output)) => {
                let uri = gtk::gio::File::for_path(&output).uri();
                match gtk::gio::AppInfo::launch_default_for_uri(&uri, None::<&gtk::gio::AppLaunchContext>) {
                    Ok(()) => status.set_text("Opened archive member"),
                    Err(error) => status.set_text(&format!("Could not open archive member: {error}")),
                }
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                status.set_text(&format!("Could not extract archive member: {error}"));
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("Archive member extraction stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn populate_trash(
    list: &gtk::ListBox,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    {
        let mut state = nav.borrow_mut();
        state.trash_mode = true;
        if let Some(button) = state.trash_action.as_ref() { button.set_visible(true); }
        state.recursive_search_active = false;
        state.directory_monitor = None;
        state.view.set_filter("");
        state.view.clear_selection();
    }
    let hidden = std::collections::HashSet::new();
    let mut entries = Vec::new();
    for item in loaf_core::trash::list() {
        let name = item.trashed.file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| item.original.file_name()
                .map(|value| value.to_string_lossy().to_string())
                .unwrap_or_else(|| item.trashed.to_string_lossy().to_string()));
        if let Some(mut entry) = listing::entry_for(&item.trashed, &name, &hidden) {
            entry.detail = format!(
                "Original location: {}\nDeleted: {}",
                item.original.display(),
                item.deleted
            );
            entry.display_name = name;
            entries.push(entry);
        }
    }
    {
        let mut state = nav.borrow_mut();
        state.view.set_entries(entries.clone());
    }
    render_files(list, entries.clone(), nav, location, status);
    location.set_text("Trash");
    status.set_text(&format!("{} item(s) in Trash", entries.len()));
}

fn show_permanent_delete_dialog(
    parent: &gtk::Window,
    paths: Vec<PathBuf>,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    if paths.is_empty() {
        return;
    }
    let (in_trash, archive_view) = {
        let state = nav.borrow();
        (state.trash_mode, state.current.to_string_lossy().starts_with("archive://"))
    };
    if archive_view {
        status.set_text("Permanent deletion inside archives is not available yet");
        return;
    }
    let title = if paths.len() == 1 {
        let name = paths[0].file_name().map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| paths[0].to_string_lossy().to_string());
        format!("Permanently delete “{name}”?")
    } else {
        format!("Permanently delete {} items?", paths.len())
    };
    let dialog = gtk::Dialog::with_buttons(
        Some(&title),
        Some(parent),
        gtk::DialogFlags::MODAL,
        &[("Cancel", gtk::ResponseType::Cancel), ("Delete", gtk::ResponseType::Accept)],
    );
    dialog.set_default_response(gtk::ResponseType::Cancel);
    let message = gtk::Label::new(Some("Deleted items cannot be restored."));
    message.set_wrap(true);
    message.set_margin_top(12);
    message.set_margin_bottom(12);
    message.set_margin_start(16);
    message.set_margin_end(16);
    dialog.content_area().append(&message);
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    dialog.connect_response(move |dialog, response| {
        dialog.close();
        if response != gtk::ResponseType::Accept {
            return;
        }
        status.set_text("Deleting permanently…");
        let paths = paths.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut deleted = 0usize;
            let mut failures = Vec::new();
            for path in paths {
                let result = if in_trash {
                    match loaf_core::trash::lookup(&path) {
                        Some(item) => loaf_core::trash::erase(&item),
                        None => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Trash entry no longer exists")),
                    }
                } else {
                    loaf_core::fsops::remove_tree(&path)
                };
                match result {
                    Ok(()) => deleted += 1,
                    Err(error) => failures.push(format!("{}: {error}", path.display())),
                }
            }
            let _ = sender.send((deleted, failures));
        });
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
            match receiver.try_recv() {
                Ok((deleted, failures)) => {
                    nav.borrow_mut().view.clear_selection();
                    if nav.borrow().trash_mode {
                        populate_trash(&list, &nav, &location, &status);
                    } else {
                        let current = nav.borrow().current.clone();
                        populate_files(&list, &current, &nav, &location, &status);
                    }
                    if failures.is_empty() {
                        status.set_text(&format!("Permanently deleted {deleted} item(s)"));
                    } else {
                        status.set_text(&format!("Deleted {deleted} item(s); {} failed: {}",
                            failures.len(), failures.join("; ")));
                    }
                    gtk::glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    status.set_text("Permanent deletion stopped unexpectedly");
                    gtk::glib::ControlFlow::Break
                }
            }
        });
    });
    dialog.present();
}

fn trash_action_paths(
    target: &Path,
    selected: &std::collections::HashSet<PathBuf>,
) -> Vec<PathBuf> {
    if selected.len() > 1 && selected.contains(target) {
        let mut paths = selected.iter().cloned().collect::<Vec<_>>();
        paths.sort();
        paths
    } else {
        vec![target.to_path_buf()]
    }
}

fn run_trash_items_action(
    paths: Vec<PathBuf>,
    restore: bool,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let mut unique = paths;
    unique.sort();
    unique.dedup();
    if unique.is_empty() {
        return;
    }
    let total = unique.len();
    let (sender, receiver) = std::sync::mpsc::channel::<(usize, Vec<String>)>();
    status.set_text(if restore { "Restoring selected items…" } else { "Deleting selected items…" });
    std::thread::spawn(move || {
        let mut completed = 0usize;
        let mut failures = Vec::new();
        for path in unique {
            let result = match loaf_core::trash::lookup(&path) {
                Some(item) if restore => loaf_core::trash::restore(&item).map(|_| ()),
                Some(item) => loaf_core::trash::erase(&item),
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Trash entry no longer exists",
                )),
            };
            match result {
                Ok(()) => completed += 1,
                Err(error) => failures.push(format!("{}: {error}", path.display())),
            }
        }
        let _ = sender.send((completed, failures));
    });
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(45), move || {
        match receiver.try_recv() {
            Ok((completed, failures)) => {
                nav.borrow_mut().view.clear_selection();
                populate_trash(&list, &nav, &location, &status);
                let action = if restore { "Restored" } else { "Permanently deleted" };
                if failures.is_empty() {
                    status.set_text(&format!("{action} {completed} of {total} item(s)"));
                } else {
                    status.set_text(&format!(
                        "{action} {completed} of {total} item(s); {} failed: {}",
                        failures.len(),
                        failures.join("; ")
                    ));
                }
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                status.set_text("Trash operation stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn populate_files(
    list: &gtk::ListBox,
    directory: &Path,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    if directory == Path::new("recent://") {
        populate_recent(list, nav, location, status);
        return;
    }
    if directory == Path::new("starred://") {
        populate_starred(list, nav, location, status);
        return;
    }
    if let Some((archive_path, inner)) = parse_archive_location(directory) {
        populate_archive(list, directory, &archive_path, &inner, nav, location, status);
        return;
    }
    // A normal directory scan ends recursive-search mode and reinstalls the
    // pane-local monitor for the newly displayed folder.
    nav.borrow_mut().recursive_search_active = false;
    // Replace the previous directory watch before starting this scan. The
    // monitor is pane-local, so split panes can watch unrelated locations.
    {
        let mut state = nav.borrow_mut();
        state.directory_monitor = None;
        let pending = state.monitor_refresh_pending.clone();
        let watched_directory = directory.to_path_buf();
        let monitor_file = gtk::gio::File::for_path(&watched_directory);
        if let Ok(monitor) = monitor_file.monitor_directory(
            gtk::gio::FileMonitorFlags::WATCH_MOVES,
            None::<&gtk::gio::Cancellable>,
        ) {
            let list = list.clone();
            let nav = nav.clone();
            let location = location.clone();
            let status = status.clone();
            monitor.connect_changed(move |_, _, _, _| {
                // A single filesystem operation can emit several events
                // (rename, move-in, move-out, metadata). Coalesce the burst.
                if pending.replace(true) {
                    return;
                }
                let pending_again = pending.clone();
                let list = list.clone();
                let nav = nav.clone();
                let location = location.clone();
                let status = status.clone();
                let watched = watched_directory.clone();
                gtk::glib::timeout_add_local(
                    std::time::Duration::from_millis(220),
                    move || {
                        pending_again.set(false);
                        let should_refresh = {
                            let state = nav.borrow();
                            state.current == watched && !state.recursive_search_active
                        };
                        if should_refresh {
                            populate_files(&list, &watched, &nav, &location, &status);
                        }
                        gtk::glib::ControlFlow::Break
                    },
                );
            });
            state.directory_monitor = Some(monitor);
        }
    }
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    if let Some(grid) = nav.borrow().grid.as_ref() {
        while let Some(child) = grid.first_child() {
            grid.remove(&child);
        }
    }
    status.set_text("Loading…");
    let request_id = NEXT_LOAD_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let request_key = format!("loaf-load-{request_id}");
    list.set_widget_name(&request_key);
    let scan_generation = nav.borrow().scan_generation.clone();
    scan_generation.store(request_id, std::sync::atomic::Ordering::Relaxed);

    // Scanning can touch slow network mounts. Keep filesystem work off the GTK
    // thread and cancel a superseded scan so rapid navigation does not leave
    // background workers walking directories the user has already left.
    let directory = directory.to_path_buf();
    let worker_directory = directory.clone();
    let worker_generation = scan_generation.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = listing::scan(&worker_directory, &|| {
            worker_generation.load(std::sync::atomic::Ordering::Relaxed) != request_id
        }).map(|mut items| {
            // Keep directories first and preserve the same natural order as Qt.
            items.sort_by(|a, b| {
                a.is_dir
                    .cmp(&b.is_dir)
                    .reverse()
                    .then_with(|| listing::natural_cmp(&a.name_lower, &b.name_lower))
            });
            items
        });
        let _ = sender.send(result);
    });

    let list = list.clone();
    let nav = nav.clone();
    let location = location.clone();
    let status = status.clone();
    let request_key_for_result = request_key.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(35), move || {
        match receiver.try_recv() {
            Ok(Ok(items)) => {
                // Ignore an old result if the user navigated elsewhere while
                // the worker was scanning.
                if nav.borrow().current == directory
                    && list.widget_name() == request_key_for_result
                {
                    render_files(&list, items, &nav, &location, &status);
                }
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                if nav.borrow().current == directory
                    && list.widget_name() == request_key_for_result
                {
                    status.set_text(&format!("Cannot read folder: {error}"));
                }
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if nav.borrow().current == directory
                    && list.widget_name() == request_key_for_result
                {
                    status.set_text("Folder scan stopped unexpectedly");
                }
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn file_drag_source(
    path: &Path,
    nav: &Rc<RefCell<Navigation>>,
) -> gtk::DragSource {
    let source = gtk::DragSource::new();
    // COPY only: the receiving application owns the operation, so Loaf must
    // never acknowledge MOVE and let an external target delete our source.
    source.set_actions(gtk::gdk::DragAction::COPY);
    let path = path.to_path_buf();
    let nav = Rc::downgrade(nav);
    source.connect_prepare(move |_, _, _| {
        let mut paths: Vec<PathBuf> = if let Some(nav) = nav.upgrade() {
            let state = nav.borrow();
            if state.view.selected_paths().contains(&path) {
                state.view.selected_paths().iter().cloned().collect()
            } else {
                vec![path.clone()]
            }
        } else {
            vec![path.clone()]
        };
        paths.retain(|candidate| std::fs::symlink_metadata(candidate).is_ok());
        paths.sort();
        if paths.is_empty() {
            return None;
        }
        let files: Vec<gtk::gio::File> = paths.iter()
            .map(gtk::gio::File::for_path)
            .collect();
        let file_list = gtk::gdk::FileList::from_array(&files);
        Some(gtk::gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    source
}

fn folder_drop_target(
    target_dir: &Path,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) -> gtk::DropTarget {
    let drop_target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY,
    );
    let target_dir = target_dir.to_path_buf();
    let parent_weak = list.root().and_downcast::<gtk::Window>()
        .map(|window| window.downgrade());
    let drop_nav = Rc::downgrade(nav);
    let drop_list = list.downgrade();
    let drop_location = location.clone();
    let drop_status = status.clone();
    drop_target.connect_drop(move |_, value, _, _| {
        let Ok(files) = value.get::<gtk::gdk::FileList>() else { return false };
        let sources: Vec<PathBuf> = files.files().into_iter()
            .filter_map(|file| file.path()).collect();
        if sources.is_empty() { return false; }
        let (Some(parent), Some(nav), Some(list)) = (
            parent_weak.as_ref().and_then(|weak| weak.upgrade()),
            drop_nav.upgrade(),
            drop_list.upgrade(),
        ) else { return false };
        let mut reserved = std::collections::HashSet::<PathBuf>::new();
        let mut transfers = Vec::new();
        let mut skipped = 0usize;
        for source in sources {
            if std::fs::symlink_metadata(&source).is_err()
                || source == target_dir || target_dir.starts_with(&source)
            {
                skipped += 1;
                continue;
            }
            let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
                skipped += 1;
                continue;
            };
            let destination = loaf_core::fsops::unique_name_avoiding(
                &target_dir, name, &|candidate| reserved.contains(candidate),
            );
            reserved.insert(destination.clone());
            transfers.push((source, destination));
        }
        if transfers.is_empty() { return false; }
        let refresh_dir = target_dir.clone();
        let refresh_nav = nav.clone();
        let refresh_list = list.clone();
        let refresh_location = drop_location.clone();
        let refresh_status = drop_status.clone();
        start_transfer_with_progress(
            &parent, transfers, false, skipped,
            move |completed, failed, skipped, cancelled, error| {
                populate_files(&refresh_list, &refresh_dir, &refresh_nav,
                    &refresh_location, &refresh_status);
                let message = if cancelled {
                    format!("Drop cancelled after {completed} item(s)")
                } else if failed > 0 {
                    format!("Dropped {completed} item(s), {failed} failed, {skipped} skipped")
                } else {
                    format!("Dropped {completed} item(s), {skipped} skipped")
                };
                refresh_status.set_text(&message);
                if let Some(error) = error {
                    refresh_status.set_tooltip_text(Some(&error));
                }
            },
        );
        true
    });
    drop_target
}

fn current_folder_drop_target(
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY,
    );
    target.set_propagation_phase(gtk::PropagationPhase::Bubble);
    let nav = Rc::downgrade(nav);
    let list = list.downgrade();
    let location = location.clone();
    let status = status.clone();
    target.connect_drop(move |_, value, _, _| {
        let Ok(files) = value.get::<gtk::gdk::FileList>() else { return false };
        let sources = files.files().into_iter()
            .filter_map(|file| file.path())
            .filter(|path| std::fs::symlink_metadata(path).is_ok())
            .collect::<Vec<_>>();
        if sources.is_empty() { return false; }
        let (Some(nav), Some(list)) = (nav.upgrade(), list.upgrade()) else { return false };
        let (destination_dir, parent) = {
            let state = nav.borrow();
            if state.trash_mode || state.recursive_search_active
                || state.current.to_string_lossy().starts_with("archive://")
                || state.current == Path::new("recent://")
                || state.current == Path::new("starred://")
            {
                status.set_text("Drop files into a writable folder, not this virtual view");
                return false;
            }
            let Some(parent) = list.root().and_downcast::<gtk::Window>() else { return false };
            (state.current.clone(), parent)
        };
        let mut reserved = std::collections::HashSet::<PathBuf>::new();
        let mut transfers = Vec::new();
        let mut skipped = 0usize;
        for source in sources {
            if source == destination_dir || source.parent() == Some(destination_dir.as_path())
                || destination_dir.starts_with(&source)
            {
                skipped += 1;
                continue;
            }
            let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
                skipped += 1;
                continue;
            };
            let destination = loaf_core::fsops::unique_name_avoiding(
                &destination_dir,
                name,
                &|candidate| reserved.contains(candidate),
            );
            reserved.insert(destination.clone());
            transfers.push((source, destination));
        }
        if transfers.is_empty() {
            status.set_text("Nothing to drop — items are already here or cannot be transferred");
            return false;
        }
        let refresh_nav = nav.clone();
        let refresh_list = list.clone();
        let refresh_location = location.clone();
        let refresh_status = status.clone();
        let refresh_dir = destination_dir.clone();
        start_transfer_with_progress(
            &parent,
            transfers,
            false,
            skipped,
            move |completed, failed, skipped, cancelled, error| {
                if refresh_nav.borrow().current == refresh_dir {
                    populate_files(
                        &refresh_list,
                        &refresh_dir,
                        &refresh_nav,
                        &refresh_location,
                        &refresh_status,
                    );
                }
                let message = if cancelled {
                    format!("Drop cancelled after {completed} item(s)")
                } else if failed > 0 {
                    format!("Dropped {completed} item(s), {failed} failed, {skipped} skipped")
                } else {
                    format!("Dropped {completed} item(s), {skipped} skipped")
                };
                refresh_status.set_text(&error.map(|detail| format!("{message}: {detail}")).unwrap_or(message));
            },
        );
        true
    });
    target
}


fn attach_trash_drop_target(
    button: &gtk::Button,
    primary_nav: &Rc<RefCell<Navigation>>,
    primary_list: &gtk::ListBox,
    primary_entry: &gtk::Entry,
    primary_status: &gtk::Label,
    secondary_nav: &Rc<RefCell<Navigation>>,
    secondary_list: &gtk::ListBox,
    secondary_entry: &gtk::Entry,
    secondary_status: &gtk::Label,
) {
    let target = gtk::DropTarget::new(
        gtk::gdk::FileList::static_type(),
        gtk::gdk::DragAction::COPY,
    );
    let primary_nav = Rc::downgrade(primary_nav);
    let primary_list = primary_list.downgrade();
    let primary_entry = primary_entry.clone();
    let primary_status = primary_status.clone();
    let secondary_nav = Rc::downgrade(secondary_nav);
    let secondary_list = secondary_list.downgrade();
    let secondary_entry = secondary_entry.clone();
    let secondary_status = secondary_status.clone();
    target.connect_drop(move |_, value, _, _| {
        let Ok(files) = value.get::<gtk::gdk::FileList>() else { return false };
        let paths = files.files().into_iter()
            .filter_map(|file| file.path())
            .filter(|path| std::fs::symlink_metadata(path).is_ok())
            .collect::<Vec<_>>();
        if paths.is_empty() { return false; }
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        let total = unique.len();
        let (sender, receiver) = std::sync::mpsc::channel();
        primary_status.set_text("Moving dropped items to Trash…");
        std::thread::spawn(move || {
            let mut moved = 0usize;
            let mut failed = 0usize;
            let mut first_error = None;
            let mut affected_parents = std::collections::HashSet::<PathBuf>::new();
            for path in unique {
                if path.to_string_lossy().starts_with("archive://") { failed += 1; continue; }
                let parent = path.parent().map(Path::to_path_buf);
                match loaf_core::trash::trash(&path) {
                    Ok(_) => {
                        moved += 1;
                        if let Some(parent) = parent { affected_parents.insert(parent); }
                    }
                    Err(error) => {
                        failed += 1;
                        if first_error.is_none() {
                            first_error = Some(format!("{}: {error}", path.display()));
                        }
                    }
                }
            }
            let _ = sender.send((moved, failed, affected_parents, first_error));
        });
        let primary_nav = primary_nav.clone();
        let primary_list = primary_list.clone();
        let primary_entry = primary_entry.clone();
        let primary_status = primary_status.clone();
        let secondary_nav = secondary_nav.clone();
        let secondary_list = secondary_list.clone();
        let secondary_entry = secondary_entry.clone();
        let secondary_status = secondary_status.clone();
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(45), move || {
            match receiver.try_recv() {
                Ok((moved, failed, affected, error)) => {
                    if let (Some(nav), Some(list)) = (primary_nav.upgrade(), primary_list.upgrade()) {
                        let current = nav.borrow().current.clone();
                        if affected.contains(&current) {
                            populate_files(&list, &current, &nav, &primary_entry, &primary_status);
                        }
                    }
                    if let (Some(nav), Some(list)) = (secondary_nav.upgrade(), secondary_list.upgrade()) {
                        let current = nav.borrow().current.clone();
                        if affected.contains(&current) {
                            populate_files(&list, &current, &nav, &secondary_entry, &secondary_status);
                        }
                    }
                    let message = format!("Moved {moved} of {total} dropped item(s) to Trash; {failed} failed");
                    primary_status.set_text(&error.map(|detail| format!("{message}: {detail}")).unwrap_or(message));
                    gtk::glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    primary_status.set_text("Moving dropped items to Trash stopped unexpectedly");
                    gtk::glib::ControlFlow::Break
                }
            }
        });
        true
    });
    button.add_controller(target);
}

fn render_files(
    list: &gtk::ListBox,
    items: Vec<listing::Entry>,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let zoom = nav.borrow().view.zoom();
    nav.borrow_mut().view.set_entries(items.clone());
    let grid = nav.borrow().grid.clone();
    if let Some(grid) = grid.as_ref() {
        while let Some(child) = grid.first_child() {
            grid.remove(&child);
        }
    }
    let (items, selected_paths, visible_paths, filter_active) = {
        let state = nav.borrow();
        (
            state.view.entries().to_vec(),
            state.view.selected_paths().clone(),
            state.view.visible_entries().map(|entry| PathBuf::from(&entry.path))
                .collect::<std::collections::HashSet<_>>(),
            !state.view.filter().is_empty(),
        )
    };
    let total = items.len();
    let count = visible_paths.len();
    let custom_icons = load_custom_icon_map();
    let type_icons = load_file_type_icon_map();
    for entry in items {
        let path = PathBuf::from(&entry.path);
        let custom_icon = custom_icons.get(&entry.path).cloned()
            .filter(|icon| icon.starts_with("theme:") || icon.starts_with("{") || Path::new(icon).is_file());
        let is_dir = entry.is_dir;
        let type_icon = file_type_icon_key(&path, is_dir).and_then(|key| type_icons.get(&key).cloned());
        let name = entry.name.clone();

        let row = gtk::ListBoxRow::new();
        row.set_widget_name(if entry.is_hidden { "hidden-entry" } else { "normal-entry" });
        row.set_tooltip_text(Some(if nav.borrow().trash_mode {
            entry.detail.as_str()
        } else if entry.detail.is_empty() {
            entry.name.as_str()
        } else {
            entry.path.as_str()
        }));
        row.set_visible(visible_paths.contains(&path));
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        line.set_margin_top(7);
        line.set_margin_bottom(7);
        line.set_margin_start(12);
        line.set_margin_end(12);

        let image: gtk::Widget = if let Some(icon) = custom_icon.as_ref() {
            if parse_phosphor_icon_spec(icon).is_some() {
                phosphor_icon_label(icon, (24.0 * zoom.max(0.85)).round() as i32)
                    .map(|label| label.upcast())
                    .unwrap_or_else(|| gtk::Image::from_icon_name(entry.system_icon).upcast())
            } else if let Some(name) = icon.strip_prefix("theme:") {
                let image = gtk::Image::from_icon_name(name);
                image.set_pixel_size((24.0 * zoom.max(0.85)).round() as i32);
                image.upcast()
            } else {
                gtk::Image::from_file(icon).upcast()
            }
        } else if let Some(icon) = type_icon.as_deref() {
            if parse_phosphor_icon_spec(icon).is_some() {
                phosphor_icon_label(icon, (24.0 * zoom.max(0.85)).round() as i32)
                    .map(|label| label.upcast())
                    .unwrap_or_else(|| gtk::Image::from_icon_name(entry.system_icon).upcast())
            } else {
                let image = gtk::Image::from_icon_name(icon);
                image.set_pixel_size((24.0 * zoom.max(0.85)).round() as i32);
                image.upcast()
            }
        } else {
            let image = gtk::Image::from_icon_name(entry.system_icon);
            image.set_pixel_size((24.0 * zoom.max(0.85)).round() as i32);
            image.upcast()
        };
        let label = gtk::Label::new(Some(&name));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        line.append(&image);
        line.append(&label);

        let kind_text = if nav.borrow().trash_mode { "Trash" } else { entry.category };
        let kind = gtk::Label::new(Some(kind_text));
        kind.set_width_request(90);
        kind.set_xalign(0.0);
        kind.add_css_class("dim-label");
        line.append(&kind);

        let modified = if nav.borrow().trash_mode {
            entry.detail.rsplit_once("Deleted: ")
                .map(|(_, deleted)| deleted.to_string())
                .unwrap_or_default()
        } else {
            gtk::glib::DateTime::from_unix_local(entry.modified)
                .ok()
                .and_then(|date| date.format("%x %H:%M").ok())
                .map(|value| value.to_string())
                .unwrap_or_default()
        };
        let modified_label = gtk::Label::new(Some(&modified));
        modified_label.set_width_request(125);
        modified_label.set_xalign(1.0);
        modified_label.add_css_class("dim-label");
        line.append(&modified_label);

        let size_text = if is_dir {
            "—".to_string()
        } else {
            format_size(entry.size)
        };
        let size = gtk::Label::new(Some(&size_text));
        size.set_width_request(82);
        size.set_xalign(1.0);
        size.add_css_class("dim-label");
        line.append(&size);

        row.set_activatable(true);
        if nav.borrow().cut_paths.contains(&path) {
            row.add_css_class("loaf-cut-item");
        }
        row.set_child(Some(&line));
        if !nav.borrow().trash_mode
            && !nav.borrow().current.to_string_lossy().starts_with("archive://")
        {
            row.add_controller(file_drag_source(&path, nav));
        }

        if is_dir && !nav.borrow().trash_mode
            && !nav.borrow().current.to_string_lossy().starts_with("archive://")
        {
            row.add_controller(folder_drop_target(&path, nav, list, location, status));
        }

        // A native GTK popover exposes the existing freedesktop Trash service.
        let popover = gtk::Popover::new();
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 4);
        menu.set_margin_top(6);
        menu.set_margin_bottom(6);
        menu.set_margin_start(6);
        menu.set_margin_end(6);
        let properties_button = gtk::Button::with_label("Properties…");
        properties_button.add_css_class("flat");
        properties_button.set_visible(!nav.borrow().current.to_string_lossy().starts_with("archive://"));
        menu.append(&properties_button);
        let copy_path_button = gtk::Button::with_label("Copy Path");
        copy_path_button.add_css_class("flat");
        copy_path_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://"));
        menu.append(&copy_path_button);
        let browse_archive_button = gtk::Button::with_label("Browse Archive");
        browse_archive_button.add_css_class("flat");
        browse_archive_button.set_visible(!nav.borrow().trash_mode && loaf_core::archive::is_archive(&path));
        menu.append(&browse_archive_button);
        let open_with_button = gtk::Button::with_label("Open With…");
        open_with_button.add_css_class("flat");
        open_with_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://") && path.is_file());
        menu.append(&open_with_button);
        let extract_here_button = gtk::Button::with_label("Extract Here");
        extract_here_button.add_css_class("flat");
        extract_here_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://") && loaf_core::archive::is_archive(&path));
        menu.append(&extract_here_button);
        let extract_folder_button = gtk::Button::with_label("Extract to Folder");
        extract_folder_button.add_css_class("flat");
        extract_folder_button.set_visible(!nav.borrow().trash_mode && loaf_core::archive::is_archive(&path));
        menu.append(&extract_folder_button);
        let create_archive_button = gtk::Button::with_label("Create Archive…");
        create_archive_button.add_css_class("flat");
        create_archive_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://"));
        menu.append(&create_archive_button);
        let already_starred = loaf_core::xdg::starred().contains(&path);
        let star_button = gtk::Button::with_label(if already_starred { "Remove from Starred" } else { "Add to Starred" });
        star_button.add_css_class("flat");
        star_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://"));
        menu.append(&star_button);
        let rename_button = gtk::Button::with_label("Rename…");
        let create_link_button = gtk::Button::with_label("Create Symbolic Link");
        let duplicate_button = gtk::Button::with_label("Duplicate");
        rename_button.add_css_class("flat");
        menu.append(&rename_button);
        create_link_button.add_css_class("flat");
        menu.append(&create_link_button);
        duplicate_button.add_css_class("flat");
        menu.append(&duplicate_button);
        let copy_button = gtk::Button::with_label("Copy to…");
        copy_button.add_css_class("flat");
        menu.append(&copy_button);
        let move_button = gtk::Button::with_label("Move to…");
        move_button.add_css_class("flat");
        menu.append(&move_button);
        let trash_button = gtk::Button::with_label("Move to Trash");
        trash_button.add_css_class("flat");
        menu.append(&trash_button);
        let restore_button = gtk::Button::with_label("Restore");
        restore_button.add_css_class("flat");
        menu.append(&restore_button);
        let delete_forever_button = gtk::Button::with_label("Delete Permanently");
        delete_forever_button.add_css_class("flat");
        menu.append(&delete_forever_button);
        let in_trash = nav.borrow().trash_mode;
        let in_archive = nav.borrow().current.to_string_lossy().starts_with("archive://");
        for button in [&rename_button, &create_link_button, &duplicate_button, &copy_button, &move_button, &trash_button] {
            button.set_visible(!in_trash && !in_archive);
        }
        restore_button.set_visible(in_trash);
        delete_forever_button.set_visible(in_trash);
        popover.set_child(Some(&menu));
        popover.set_parent(&row);

        let gesture = gtk::GestureClick::new();
        gesture.set_button(3);
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
        let popover_weak = popover.downgrade();
        let list_weak = list.downgrade();
        let row_weak = row.downgrade();
        gesture.connect_pressed(move |_, _, _, _| {
            if let (Some(list), Some(row)) = (list_weak.upgrade(), row_weak.upgrade()) {
                let already_selected = list.selected_rows().iter()
                    .any(|selected| selected == &row);
                if !already_selected {
                    list.unselect_all();
                    list.select_row(Some(&row));
                }
            }
            if let Some(popover) = popover_weak.upgrade() {
                popover.popup();
            }
        });
        row.add_controller(gesture);

        let target = path.clone();
        let nav_weak = Rc::downgrade(nav);
        let list_weak = list.downgrade();
        let window_weak = list.root().and_downcast::<gtk::Window>().map(|window| window.downgrade());
        let location_ref = location.clone();
        let status_ref = status.clone();

        let star_target = target.clone();
        let star_nav = nav_weak.clone();
        let star_list = list_weak.clone();
        let star_location = location_ref.clone();
        let star_status = status_ref.clone();
        star_button.connect_clicked(move |_| {
            let starred = loaf_core::xdg::starred().contains(&star_target);
            match loaf_core::xdg::set_starred(&star_target, !starred) {
                Ok(()) => {
                    star_status.set_text(if starred { "Removed from Starred" } else { "Added to Starred" });
                    if let (Some(nav), Some(list)) = (star_nav.upgrade(), star_list.upgrade()) {
                        let current = nav.borrow().current.clone();
                        populate_files(&list, &current, &nav, &star_location, &star_status);
                    }
                }
                Err(error) => star_status.set_text(&format!("Could not update Starred: {error}")),
            }
        });

        let browse_target = target.clone();
        let browse_nav = nav_weak.clone();
        let browse_list = list_weak.clone();
        let browse_location = location_ref.clone();
        let browse_status = status_ref.clone();
        browse_archive_button.connect_clicked(move |_| {
            if let (Some(nav), Some(list)) = (browse_nav.upgrade(), browse_list.upgrade()) {
                let archive_root = archive_root_uri(&browse_target);
                navigate(&nav, &archive_root, true);
                browse_location.set_text(&archive_root.to_string_lossy());
                populate_files(&list, &archive_root, &nav, &browse_location, &browse_status);
            }
        });

        let properties_target = target.clone();
        let properties_window = window_weak.clone();
        let properties_nav = nav_weak.clone();
        let properties_list = list_weak.clone();
        let properties_location = location_ref.clone();
        let properties_status = status_ref.clone();
        properties_button.connect_clicked(move |_| {
            if let Some(window) = properties_window.as_ref().and_then(|weak| weak.upgrade()) {
                if let (Some(nav), Some(list)) = (properties_nav.upgrade(), properties_list.upgrade()) {
                    show_properties_dialog(&window, &properties_target, &nav, &list, &properties_location, &properties_status);
                }
            }
        });
        let copy_path_target = target.clone();
        let copy_path_nav = nav_weak.clone();
        let copy_path_status = status_ref.clone();
        copy_path_button.connect_clicked(move |_| {
            let mut paths = if let Some(nav) = copy_path_nav.upgrade() {
                let state = nav.borrow();
                if state.view.selected_paths().contains(&copy_path_target) {
                    state.view.selected_paths().iter().cloned().collect::<Vec<_>>()
                } else {
                    vec![copy_path_target.clone()]
                }
            } else {
                vec![copy_path_target.clone()]
            };
            paths.sort();
            copy_paths_to_clipboard(&paths, &copy_path_status);
        });
        let open_with_target = target.clone();
        let open_with_nav = nav_weak.clone();
        let open_with_window = window_weak.clone();
        let open_with_status = status_ref.clone();
        open_with_button.connect_clicked(move |_| {
            if let Some(window) = open_with_window.as_ref().and_then(|weak| weak.upgrade()) {
                let paths = if let Some(nav) = open_with_nav.upgrade() {
                    let state = nav.borrow();
                    if state.view.selected_paths().contains(&open_with_target) {
                        state.view.selected_paths().iter().filter(|path| path.is_file()).cloned().collect::<Vec<_>>()
                    } else {
                        vec![open_with_target.clone()]
                    }
                } else {
                    vec![open_with_target.clone()]
                };
                show_open_with_dialog(&window, &paths, &open_with_status);
            }
        });

        let extract_target = target.clone();
        let extract_nav = nav_weak.clone();
        let extract_list = list_weak.clone();
        let extract_window = window_weak.clone();
        let extract_location = location_ref.clone();
        let extract_status = status_ref.clone();
        extract_here_button.connect_clicked(move |_| {
            if let (Some(window), Some(nav), Some(list)) = (
                extract_window.as_ref().and_then(|weak| weak.upgrade()),
                extract_nav.upgrade(),
                extract_list.upgrade(),
            ) {
                extract_archive(&window, &extract_target, false, &nav, &list, &extract_location, &extract_status);
            }
        });
        let extract_target_folder = target.clone();
        let extract_nav_folder = nav_weak.clone();
        let extract_list_folder = list_weak.clone();
        let extract_window_folder = window_weak.clone();
        let extract_location_folder = location_ref.clone();
        let extract_status_folder = status_ref.clone();
        extract_folder_button.connect_clicked(move |_| {
            if let (Some(window), Some(nav), Some(list)) = (
                extract_window_folder.as_ref().and_then(|weak| weak.upgrade()),
                extract_nav_folder.upgrade(),
                extract_list_folder.upgrade(),
            ) {
                extract_archive(&window, &extract_target_folder, true, &nav, &list, &extract_location_folder, &extract_status_folder);
            }
        });

        let create_archive_target = target.clone();
        let create_archive_nav = nav_weak.clone();
        let create_archive_list = list_weak.clone();
        let create_archive_window = window_weak.clone();
        let create_archive_location = location_ref.clone();
        let create_archive_status = status_ref.clone();
        create_archive_button.connect_clicked(move |_| {
            if let (Some(window), Some(nav), Some(list)) = (
                create_archive_window.as_ref().and_then(|weak| weak.upgrade()),
                create_archive_nav.upgrade(),
                create_archive_list.upgrade(),
            ) {
                let items = {
                    let state = nav.borrow();
                    if state.view.selected_paths().contains(&create_archive_target) {
                        state.view.selected_paths().iter().cloned().collect::<Vec<_>>()
                    } else {
                        vec![create_archive_target.clone()]
                    }
                };
                show_create_archive_dialog(&window, &items, &nav, &list, &create_archive_location, &create_archive_status);
            }
        });

        let link_target = target.clone();
    let link_nav = nav_weak.clone();
    let link_list = list_weak.clone();
    let link_location = location_ref.clone();
    let link_status = status_ref.clone();
    create_link_button.connect_clicked(move |_| {
        if let (Some(nav), Some(list)) = (link_nav.upgrade(), link_list.upgrade()) {
            create_symbolic_link(&link_target, &nav, &list, &link_location, &link_status);
        }
    });

    let duplicate_target = target.clone();
    let duplicate_nav = nav_weak.clone();
    let duplicate_list = list_weak.clone();
    let duplicate_location = location_ref.clone();
    let duplicate_status = status_ref.clone();
    duplicate_button.connect_clicked(move |_| {
        if let (Some(nav), Some(list)) = (duplicate_nav.upgrade(), duplicate_list.upgrade()) {
            duplicate_item(&duplicate_target, &nav, &list, &duplicate_location, &duplicate_status);
        }
    });

    let rename_target = target.clone();
        let rename_nav = nav_weak.clone();
        let rename_list = list_weak.clone();
        let rename_window = window_weak.clone();
        let rename_location = location_ref.clone();
        let rename_status = status_ref.clone();
        rename_button.connect_clicked(move |_| {
            if let (Some(window), Some(nav), Some(list)) = (
                rename_window.as_ref().and_then(|weak| weak.upgrade()),
                rename_nav.upgrade(),
                rename_list.upgrade(),
            ) {
                show_rename_dialog(
                    &window,
                    &rename_target,
                    &nav,
                    &list,
                    &rename_location,
                    &rename_status,
                );
            }
        });

        let copy_target = target.clone();
        let copy_nav = nav_weak.clone();
        let copy_list = list_weak.clone();
        let copy_window = window_weak.clone();
        let copy_location = location_ref.clone();
        let copy_status = status_ref.clone();
        copy_button.connect_clicked(move |_| {
            if let (Some(window), Some(nav), Some(list)) = (
                copy_window.as_ref().and_then(|weak| weak.upgrade()),
                copy_nav.upgrade(),
                copy_list.upgrade(),
            ) {
                choose_transfer_destination(
                    &window,
                    &copy_target,
                    false,
                    &nav,
                    &list,
                    &copy_location,
                    &copy_status,
                );
            }
        });

        let move_target = target.clone();
        let move_nav = nav_weak.clone();
        let move_list = list_weak.clone();
        let move_window = window_weak.clone();
        let move_location = location_ref.clone();
        let move_status = status_ref.clone();
        move_button.connect_clicked(move |_| {
            if let (Some(window), Some(nav), Some(list)) = (
                move_window.as_ref().and_then(|weak| weak.upgrade()),
                move_nav.upgrade(),
                move_list.upgrade(),
            ) {
                choose_transfer_destination(
                    &window,
                    &move_target,
                    true,
                    &nav,
                    &list,
                    &move_location,
                    &move_status,
                );
            }
        });

        let restore_target = target.clone();
        let restore_nav = nav_weak.clone();
        let restore_list = list_weak.clone();
        let restore_location = location_ref.clone();
        let restore_status = status_ref.clone();
        restore_button.connect_clicked(move |_| {
            if let (Some(nav), Some(list)) = (restore_nav.upgrade(), restore_list.upgrade()) {
                let paths = trash_action_paths(&restore_target, nav.borrow().view.selected_paths());
                run_trash_items_action(paths, true, &nav, &list, &restore_location, &restore_status);
            }
        });
        let delete_target = target.clone();
        let delete_nav = nav_weak.clone();
        let delete_list = list_weak.clone();
        let delete_window = window_weak.clone();
        let delete_location = location_ref.clone();
        let delete_status = status_ref.clone();
        delete_forever_button.connect_clicked(move |_| {
            let (Some(window), Some(nav), Some(list)) = (
                delete_window.as_ref().and_then(|weak| weak.upgrade()),
                delete_nav.upgrade(),
                delete_list.upgrade(),
            ) else {
                return;
            };
            let paths = trash_action_paths(&delete_target, nav.borrow().view.selected_paths());
            show_permanent_delete_dialog(&window, paths, &nav, &list, &delete_location, &delete_status);
        });

        let trash_target = target;
        let trash_nav = nav_weak;
        let trash_list = list_weak;
        let trash_location = location_ref;
        let trash_status = status_ref;
        trash_button.connect_clicked(move |_| {
            let (Some(nav), Some(list)) = (trash_nav.upgrade(), trash_list.upgrade()) else {
                return;
            };
            trash_selected(&trash_target, &nav, &list, &trash_location, &trash_status);
        });
        let restore_selection = selected_paths.contains(&path);
        list.append(&row);
        if restore_selection {
            list.select_row(Some(&row));
        }

        if let Some(grid) = grid.as_ref() {
            let child = gtk::FlowBoxChild::new();
            child.set_widget_name(if entry.is_hidden { "hidden-entry" } else { "normal-entry" });
            child.set_tooltip_text(Some(if nav.borrow().trash_mode {
                entry.detail.as_str()
            } else if entry.detail.is_empty() {
                entry.name.as_str()
            } else {
                entry.path.as_str()
            }));
            child.set_visible(visible_paths.contains(&path));

            let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
            card.set_size_request((132.0 * zoom).max(124.0).round() as i32, (124.0 * zoom).max(110.0).round() as i32);
            card.set_halign(gtk::Align::Fill);
            card.set_valign(gtk::Align::Fill);
            card.set_margin_top(10);
            card.set_margin_bottom(10);
            card.set_margin_start(8);
            card.set_margin_end(8);
            card.add_css_class("card");
            card.add_css_class("loaf-file-card");

            // Match the Qt grid's thumbnail-first presentation for common
            // raster images. Keep themed file icons for folders, videos,
            // documents, and formats GTK's image loaders may not support.
            let supports_preview = !is_dir
                && entry.size <= MAX_IMAGE_PREVIEW_BYTES
                && is_previewable_image(&entry.name);
            let icon_widget: gtk::Widget = if let Some(icon) = custom_icon.as_ref() {
                if icon.starts_with("glyph|") {
                    phosphor_icon_label(icon, (56.0 * zoom).round() as i32)
                        .map(|label| label.upcast())
                        .unwrap_or_else(|| gtk::Image::from_icon_name(entry.system_icon).upcast())
                } else if let Some(name) = icon.strip_prefix("theme:") {
                    let image = gtk::Image::from_icon_name(name);
                    image.set_pixel_size((56.0 * zoom).round() as i32);
                    image.set_halign(gtk::Align::Center);
                    image.set_valign(gtk::Align::Center);
                    image.set_vexpand(true);
                    image.set_tooltip_text(Some("Custom theme icon"));
                    image.upcast()
                } else {
                    let picture = gtk::Picture::for_file(&gtk::gio::File::for_path(icon));
                    picture.set_size_request((76.0 * zoom).round() as i32, (68.0 * zoom).round() as i32);
                    picture.set_can_shrink(true);
                    picture.set_keep_aspect_ratio(true);
                    picture.set_halign(gtk::Align::Center);
                    picture.set_valign(gtk::Align::Center);
                    picture.set_vexpand(true);
                    picture.set_tooltip_text(Some("Custom image icon"));
                    picture.upcast()
                }
            } else if let Some(icon_name) = type_icon.as_deref() {
                if parse_phosphor_icon_spec(icon_name).is_some() {
                    phosphor_icon_label(icon_name, (56.0 * zoom).round() as i32)
                        .map(|label| label.upcast())
                        .unwrap_or_else(|| gtk::Image::from_icon_name(entry.system_icon).upcast())
                } else {
                    let icon = gtk::Image::from_icon_name(icon_name);
                    icon.set_pixel_size((56.0 * zoom).round() as i32);
                    icon.set_halign(gtk::Align::Center);
                    icon.set_valign(gtk::Align::Center);
                    icon.set_vexpand(true);
                    icon.set_tooltip_text(Some("File type icon override"));
                    icon.upcast()
                }
            } else if supports_preview {
                let picture = gtk::Picture::for_file(&gtk::gio::File::for_path(&path));
                picture.set_size_request((76.0 * zoom).round() as i32, (68.0 * zoom).round() as i32);
                picture.set_can_shrink(true);
                picture.set_keep_aspect_ratio(true);
                picture.set_halign(gtk::Align::Center);
                picture.set_valign(gtk::Align::Center);
                picture.set_vexpand(true);
                picture.set_tooltip_text(Some("Image preview"));
                picture.upcast()
            } else {
                let icon = gtk::Image::from_icon_name(entry.system_icon);
                icon.set_pixel_size((56.0 * zoom).round() as i32);
                icon.set_halign(gtk::Align::Center);
                icon.set_valign(gtk::Align::Center);
                icon.set_vexpand(true);
                icon.upcast()
            };

            let title = gtk::Label::new(Some(&entry.name));
            title.set_xalign(0.5);
            title.set_justify(gtk::Justification::Center);
            title.set_wrap(true);
            title.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            title.set_lines(2);
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            title.set_max_width_chars(18);

            let details = if nav.borrow().trash_mode {
                entry.detail.rsplit_once("Deleted: ")
                    .map(|(_, deleted)| format!("Deleted {deleted}"))
                    .unwrap_or_else(|| "Trash item".to_string())
            } else if is_dir {
                "Folder".to_string()
            } else {
                format!("{} · {}", entry.category, format_size(entry.size))
            };
            let detail_label = gtk::Label::new(Some(&details));
            detail_label.add_css_class("dim-label");
            detail_label.add_css_class("caption");
            detail_label.set_xalign(0.5);
            detail_label.set_ellipsize(gtk::pango::EllipsizeMode::End);

            card.append(&icon_widget);
            card.append(&title);
            card.append(&detail_label);
            if entry.is_symlink {
                let link_badge = gtk::Label::new(Some("Symbolic link"));
                link_badge.add_css_class("dim-label");
                link_badge.add_css_class("caption");
                card.append(&link_badge);
            }
            if nav.borrow().cut_paths.contains(&path) {
                child.add_css_class("loaf-cut-item");
            }
            child.set_child(Some(&card));
            if !nav.borrow().trash_mode
                && !nav.borrow().current.to_string_lossy().starts_with("archive://")
            {
                child.add_controller(file_drag_source(&path, nav));
            }
            if is_dir && !nav.borrow().trash_mode
                && !nav.borrow().current.to_string_lossy().starts_with("archive://")
            {
                child.add_controller(folder_drop_target(&path, nav, list, location, status));
            }
            attach_grid_actions(&child, &path, nav, location, status, list);
            grid.insert(&child, -1);
            if restore_selection {
                grid.select_child(&child);
            }
        }
    }

    if count == 0 && total > 0 {
        let message = if filter_active {
            "No matching files"
        } else {
            "No visible files — try Show Hidden or Show Backups"
        };
        let row = gtk::ListBoxRow::new();
        row.set_widget_name("empty-state");
        row.set_selectable(false);
        row.set_activatable(false);
        let label = gtk::Label::new(Some(message));
        label.add_css_class("dim-label");
        label.set_margin_top(24);
        label.set_margin_bottom(24);
        row.set_child(Some(&label));
        list.append(&row);

        if let Some(grid) = grid.as_ref() {
            let placeholder = gtk::FlowBoxChild::new();
            placeholder.set_widget_name("empty-state");
            placeholder.set_sensitive(false);
            let label = gtk::Label::new(Some(message));
            label.add_css_class("dim-label");
            label.set_size_request(240, 120);
            label.set_halign(gtk::Align::Center);
            label.set_valign(gtk::Align::Center);
            placeholder.set_child(Some(&label));
            grid.insert(&placeholder, -1);
        }
    }

    if total == 0 {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        empty.set_halign(gtk::Align::Center);
        empty.set_valign(gtk::Align::Center);
        empty.set_margin_top(48);
        empty.set_margin_bottom(48);
        let image = gtk::Image::from_icon_name("folder-open-symbolic");
        image.set_pixel_size(48);
        image.add_css_class("dim-label");
        let title = gtk::Label::new(Some("This folder is empty"));
        title.add_css_class("title-3");
        let subtitle = gtk::Label::new(Some("Items you add here will appear in this folder."));
        subtitle.add_css_class("dim-label");
        empty.append(&image);
        empty.append(&title);
        empty.append(&subtitle);
        row.set_child(Some(&empty));
        list.append(&row);

        if let Some(grid) = grid.as_ref() {
            let grid_child = gtk::FlowBoxChild::new();
            grid_child.set_sensitive(false);
            let grid_empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
            grid_empty.set_halign(gtk::Align::Center);
            grid_empty.set_valign(gtk::Align::Center);
            grid_empty.set_size_request(260, 220);
            let grid_image = gtk::Image::from_icon_name("folder-open-symbolic");
            grid_image.set_pixel_size(56);
            grid_image.add_css_class("dim-label");
            let grid_title = gtk::Label::new(Some("This folder is empty"));
            grid_title.add_css_class("title-3");
            let grid_subtitle = gtk::Label::new(Some("Items you add here will appear in this folder."));
            grid_subtitle.add_css_class("dim-label");
            grid_empty.append(&grid_image);
            grid_empty.append(&grid_title);
            grid_empty.append(&grid_subtitle);
            grid_child.set_child(Some(&grid_empty));
            grid.insert(&grid_child, -1);
        }
    }

    let selected_count = nav.borrow().view.selected_count();
    let summary = if selected_count > 0 {
        format!("{selected_count} selected")
    } else if total == 0 {
        "This folder is empty".to_string()
    } else if count == 0 && total > 0 && filter_active {
        "No matching files".to_string()
    } else if count == 0 && total > 0 {
        "No visible items — try Show Hidden or Show Backups".to_string()
    } else if filter_active {
        format!("{count} of {total} items")
    } else {
        format!("{count} items")
    };
    status.set_text(&summary);
}


fn attach_grid_actions(
    child: &gtk::FlowBoxChild,
    path: &Path,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
    list: &gtk::ListBox,
) {
    let popover = gtk::Popover::new();
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 4);
    menu.set_margin_top(6);
    menu.set_margin_bottom(6);
    menu.set_margin_start(6);
    menu.set_margin_end(6);
    let properties_button = gtk::Button::with_label("Properties…");
    properties_button.set_visible(!nav.borrow().current.to_string_lossy().starts_with("archive://"));
    let copy_path_button = gtk::Button::with_label("Copy Path");
    copy_path_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://"));
    let browse_archive_button = gtk::Button::with_label("Browse Archive");
    browse_archive_button.set_visible(!nav.borrow().trash_mode && loaf_core::archive::is_archive(path));
    let open_with_button = gtk::Button::with_label("Open With…");
    open_with_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://") && path.is_file());
    let extract_here_button = gtk::Button::with_label("Extract Here");
    extract_here_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://") && loaf_core::archive::is_archive(path));
    let extract_folder_button = gtk::Button::with_label("Extract to Folder");
    extract_folder_button.set_visible(!nav.borrow().trash_mode && loaf_core::archive::is_archive(path));
    let create_archive_button = gtk::Button::with_label("Create Archive…");
    create_archive_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://"));
    let already_starred = loaf_core::xdg::starred().iter().any(|starred| starred == path);
    let star_button = gtk::Button::with_label(if already_starred { "Remove from Starred" } else { "Add to Starred" });
    star_button.set_visible(!nav.borrow().trash_mode && !nav.borrow().current.to_string_lossy().starts_with("archive://"));
    let rename_button = gtk::Button::with_label("Rename…");
    let create_link_button = gtk::Button::with_label("Create Symbolic Link");
    let duplicate_button = gtk::Button::with_label("Duplicate");
    let copy_button = gtk::Button::with_label("Copy to…");
    let move_button = gtk::Button::with_label("Move to…");
    let trash_button = gtk::Button::with_label("Move to Trash");
    let restore_button = gtk::Button::with_label("Restore");
    let delete_forever_button = gtk::Button::with_label("Delete Permanently");
    for button in [&properties_button, &copy_path_button, &browse_archive_button, &open_with_button, &extract_here_button, &extract_folder_button, &create_archive_button, &star_button, &rename_button, &create_link_button, &duplicate_button, &copy_button, &move_button, &trash_button, &restore_button, &delete_forever_button] {
        button.add_css_class("flat");
        menu.append(button);
    }
    let in_trash = nav.borrow().trash_mode;
    let in_archive = nav.borrow().current.to_string_lossy().starts_with("archive://");
    for button in [&rename_button, &create_link_button, &duplicate_button, &copy_button, &move_button, &trash_button] {
        button.set_visible(!in_trash && !in_archive);
    }
    restore_button.set_visible(in_trash);
    delete_forever_button.set_visible(in_trash);
    popover.set_child(Some(&menu));
    popover.set_parent(child);

    let gesture = gtk::GestureClick::new();
    gesture.set_button(3);
    gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
    let popover_weak = popover.downgrade();
    let grid_weak = nav.borrow().grid.as_ref().map(|grid| grid.downgrade());
    let child_weak = child.downgrade();
    gesture.connect_pressed(move |_, _, _, _| {
        if let (Some(grid), Some(child)) = (
            grid_weak.as_ref().and_then(|weak| weak.upgrade()),
            child_weak.upgrade(),
        ) {
            let already_selected = grid.selected_children().iter()
                .any(|selected| selected == &child);
            if !already_selected {
                grid.unselect_all();
                grid.select_child(&child);
            }
        }
        if let Some(popover) = popover_weak.upgrade() {
            popover.popup();
        }
    });
    child.add_controller(gesture);

    let target = path.to_path_buf();
    let nav_weak = Rc::downgrade(nav);
    let list_weak = list.downgrade();
    let window_weak = list.root().and_downcast::<gtk::Window>().map(|window| window.downgrade());
    let location_ref = location.clone();
    let status_ref = status.clone();

    let star_target = path.to_path_buf();
    let star_nav = nav_weak.clone();
    let star_list = list_weak.clone();
    let star_location = location_ref.clone();
    let star_status = status_ref.clone();
    star_button.connect_clicked(move |_| {
        let starred = loaf_core::xdg::starred().contains(&star_target);
        match loaf_core::xdg::set_starred(&star_target, !starred) {
            Ok(()) => {
                star_status.set_text(if starred { "Removed from Starred" } else { "Added to Starred" });
                if let (Some(nav), Some(list)) = (star_nav.upgrade(), star_list.upgrade()) {
                    let current = nav.borrow().current.clone();
                    populate_files(&list, &current, &nav, &star_location, &star_status);
                }
            }
            Err(error) => star_status.set_text(&format!("Could not update Starred: {error}")),
        }
    });

    let browse_target = path.to_path_buf();
    let browse_nav = nav_weak.clone();
    let browse_list = list_weak.clone();
    let browse_location = location_ref.clone();
    let browse_status = status_ref.clone();
    browse_archive_button.connect_clicked(move |_| {
        if let (Some(nav), Some(list)) = (browse_nav.upgrade(), browse_list.upgrade()) {
            let archive_root = archive_root_uri(&browse_target);
            navigate(&nav, &archive_root, true);
            browse_location.set_text(&archive_root.to_string_lossy());
            populate_files(&list, &archive_root, &nav, &browse_location, &browse_status);
        }
    });

    let properties_target = target.clone();
    let properties_window = window_weak.clone();
    let properties_nav = nav_weak.clone();
    let properties_list = list_weak.clone();
    let properties_location = location_ref.clone();
    let properties_status = status_ref.clone();
    properties_button.connect_clicked(move |_| {
        if let Some(window) = properties_window.as_ref().and_then(|weak| weak.upgrade()) {
            if let (Some(nav), Some(list)) = (properties_nav.upgrade(), properties_list.upgrade()) {
                show_properties_dialog(&window, &properties_target, &nav, &list, &properties_location, &properties_status);
            }
        }
    });
    let copy_path_target = target.to_path_buf();
    let copy_path_nav = nav_weak.clone();
    let copy_path_status = status_ref.clone();
    copy_path_button.connect_clicked(move |_| {
        let mut paths = if let Some(nav) = copy_path_nav.upgrade() {
            let state = nav.borrow();
            if state.view.selected_paths().contains(&copy_path_target) {
                state.view.selected_paths().iter().cloned().collect::<Vec<_>>()
            } else {
                vec![copy_path_target.clone()]
            }
        } else {
            vec![copy_path_target.clone()]
        };
        paths.sort();
        copy_paths_to_clipboard(&paths, &copy_path_status);
    });
    let open_with_target = target.to_path_buf();
    let open_with_nav = nav_weak.clone();
    let open_with_window = window_weak.clone();
    let open_with_status = status_ref.clone();
    open_with_button.connect_clicked(move |_| {
        if let Some(window) = open_with_window.as_ref().and_then(|weak| weak.upgrade()) {
            let paths = if let Some(nav) = open_with_nav.upgrade() {
                let state = nav.borrow();
                if state.view.selected_paths().contains(&open_with_target) {
                    state.view.selected_paths().iter().filter(|path| path.is_file()).cloned().collect::<Vec<_>>()
                } else {
                    vec![open_with_target.clone()]
                }
            } else {
                vec![open_with_target.clone()]
            };
            show_open_with_dialog(&window, &paths, &open_with_status);
        }
    });

    let extract_target = target.to_path_buf();
    let extract_nav = nav_weak.clone();
    let extract_list = list_weak.clone();
    let extract_window = window_weak.clone();
    let extract_location = location_ref.clone();
    let extract_status = status_ref.clone();
    extract_here_button.connect_clicked(move |_| {
        if let (Some(window), Some(nav), Some(list)) = (
            extract_window.as_ref().and_then(|weak| weak.upgrade()),
            extract_nav.upgrade(),
            extract_list.upgrade(),
        ) {
            extract_archive(&window, &extract_target, false, &nav, &list, &extract_location, &extract_status);
        }
    });
    let extract_target_folder = target.to_path_buf();
    let extract_nav_folder = nav_weak.clone();
    let extract_list_folder = list_weak.clone();
    let extract_window_folder = window_weak.clone();
    let extract_location_folder = location_ref.clone();
    let extract_status_folder = status_ref.clone();
    extract_folder_button.connect_clicked(move |_| {
        if let (Some(window), Some(nav), Some(list)) = (
            extract_window_folder.as_ref().and_then(|weak| weak.upgrade()),
            extract_nav_folder.upgrade(),
            extract_list_folder.upgrade(),
        ) {
            extract_archive(&window, &extract_target_folder, true, &nav, &list, &extract_location_folder, &extract_status_folder);
        }
    });

    let create_archive_target = target.to_path_buf();
    let create_archive_nav = nav_weak.clone();
    let create_archive_list = list_weak.clone();
    let create_archive_window = window_weak.clone();
    let create_archive_location = location_ref.clone();
    let create_archive_status = status_ref.clone();
    create_archive_button.connect_clicked(move |_| {
        if let (Some(window), Some(nav), Some(list)) = (
            create_archive_window.as_ref().and_then(|weak| weak.upgrade()),
            create_archive_nav.upgrade(),
            create_archive_list.upgrade(),
        ) {
            let items = {
                let state = nav.borrow();
                if state.view.selected_paths().contains(&create_archive_target) {
                    state.view.selected_paths().iter().cloned().collect::<Vec<_>>()
                } else {
                    vec![create_archive_target.clone()]
                }
            };
            show_create_archive_dialog(&window, &items, &nav, &list, &create_archive_location, &create_archive_status);
        }
    });

    let restore_target = target.clone();
    let restore_nav = nav_weak.clone();
    let restore_list = list_weak.clone();
    let restore_location = location_ref.clone();
    let restore_status = status_ref.clone();
    restore_button.connect_clicked(move |_| {
        if let (Some(nav), Some(list)) = (restore_nav.upgrade(), restore_list.upgrade()) {
            let paths = trash_action_paths(&restore_target, nav.borrow().view.selected_paths());
            run_trash_items_action(paths, true, &nav, &list, &restore_location, &restore_status);
        }
    });
    let delete_target = target.clone();
    let delete_nav = nav_weak.clone();
    let delete_list = list_weak.clone();
    let delete_window = window_weak.clone();
    let delete_location = location_ref.clone();
    let delete_status = status_ref.clone();
    delete_forever_button.connect_clicked(move |_| {
        let (Some(window), Some(nav), Some(list)) = (
            delete_window.as_ref().and_then(|weak| weak.upgrade()),
            delete_nav.upgrade(),
            delete_list.upgrade(),
        ) else {
            return;
        };
        let paths = trash_action_paths(&delete_target, nav.borrow().view.selected_paths());
        show_permanent_delete_dialog(&window, paths, &nav, &list, &delete_location, &delete_status);
    });

    let link_target = target.clone();
    let link_nav = nav_weak.clone();
    let link_list = list_weak.clone();
    let link_location = location_ref.clone();
    let link_status = status_ref.clone();
    create_link_button.connect_clicked(move |_| {
        if let (Some(nav), Some(list)) = (link_nav.upgrade(), link_list.upgrade()) {
            create_symbolic_link(&link_target, &nav, &list, &link_location, &link_status);
        }
    });

    let duplicate_target = target.clone();
    let duplicate_nav = nav_weak.clone();
    let duplicate_list = list_weak.clone();
    let duplicate_location = location_ref.clone();
    let duplicate_status = status_ref.clone();
    duplicate_button.connect_clicked(move |_| {
        if let (Some(nav), Some(list)) = (duplicate_nav.upgrade(), duplicate_list.upgrade()) {
            duplicate_item(&duplicate_target, &nav, &list, &duplicate_location, &duplicate_status);
        }
    });

    let rename_target = target.clone();
    let rename_nav = nav_weak.clone();
    let rename_list = list_weak.clone();
    let rename_window = window_weak.clone();
    let rename_location = location_ref.clone();
    let rename_status = status_ref.clone();
    rename_button.connect_clicked(move |_| {
        if let (Some(window), Some(nav), Some(list)) = (
            rename_window.as_ref().and_then(|weak| weak.upgrade()),
            rename_nav.upgrade(),
            rename_list.upgrade(),
        ) {
            show_rename_dialog(&window, &rename_target, &nav, &list, &rename_location, &rename_status);
        }
    });

    let copy_target = target.clone();
    let copy_nav = nav_weak.clone();
    let copy_list = list_weak.clone();
    let copy_window = window_weak.clone();
    let copy_location = location_ref.clone();
    let copy_status = status_ref.clone();
    copy_button.connect_clicked(move |_| {
        if let (Some(window), Some(nav), Some(list)) = (
            copy_window.as_ref().and_then(|weak| weak.upgrade()),
            copy_nav.upgrade(),
            copy_list.upgrade(),
        ) {
            choose_transfer_destination(&window, &copy_target, false, &nav, &list, &copy_location, &copy_status);
        }
    });

    let move_target = target.clone();
    let move_nav = nav_weak.clone();
    let move_list = list_weak.clone();
    let move_window = window_weak.clone();
    let move_location = location_ref.clone();
    let move_status = status_ref.clone();
    move_button.connect_clicked(move |_| {
        if let (Some(window), Some(nav), Some(list)) = (
            move_window.as_ref().and_then(|weak| weak.upgrade()),
            move_nav.upgrade(),
            move_list.upgrade(),
        ) {
            choose_transfer_destination(&window, &move_target, true, &nav, &list, &move_location, &move_status);
        }
    });

    let trash_target = target;
    let trash_nav = nav_weak;
    let trash_list = list_weak;
    let trash_location = location_ref;
    let trash_status = status_ref;
    trash_button.connect_clicked(move |_| {
        let (Some(nav), Some(list)) = (trash_nav.upgrade(), trash_list.upgrade()) else {
            return;
        };
        trash_selected(&trash_target, &nav, &list, &trash_location, &trash_status);
    });
}

fn batch_rename_preview(
    items: &[(PathBuf, String, bool)],
    mode: u32,
    find: &str,
    replace: &str,
    pattern: &str,
    start_number: u64,
    case_mode: u32,
    use_regex: bool,
    match_case: bool,
) -> Result<(Vec<(PathBuf, PathBuf)>, String), String> {
    let matcher = if mode == 0 && !find.is_empty() {
        let expression = if use_regex { find.to_string() } else { regex::escape(find) };
        Some(regex::RegexBuilder::new(&expression)
            .case_insensitive(!match_case)
            .build()
            .map_err(|error| format!("Invalid regular expression: {error}"))?)
    } else {
        None
    };
    let number_pattern = regex::Regex::new(r"#+").expect("static numbering regex");
    let mut proposals = Vec::with_capacity(items.len());

    for (index, (path, original, is_dir)) in items.iter().enumerate() {
        let (base, extension) = if !is_dir {
            match original.rfind('.') {
                Some(dot) if dot > 0 => (&original[..dot], &original[dot..]),
                _ => (original.as_str(), ""),
            }
        } else {
            (original.as_str(), "")
        };
        let new_name = match mode {
            0 => matcher.as_ref().map_or_else(
                || original.clone(),
                |re| format!("{}{}", re.replace_all(base, replace), extension),
            ),
            1 => {
                let number = start_number.saturating_add(index as u64);
                let mut value = number_pattern.replace_all(pattern, |captures: &regex::Captures<'_>| {
                    format!("{:0width$}", number, width = captures[0].len())
                }).to_string();
                value = value.replace("[name]", base)
                    .replace("[ext]", extension.strip_prefix('.').unwrap_or(extension));
                if !pattern.contains("[ext]") {
                    value.push_str(extension);
                }
                value
            }
            _ => {
                let converted = match case_mode {
                    0 => base.to_lowercase(),
                    1 => base.to_uppercase(),
                    _ => {
                        let mut out = String::new();
                        let mut capitalize = true;
                        for ch in base.chars() {
                            if ch.is_alphanumeric() {
                                if capitalize {
                                    out.extend(ch.to_uppercase());
                                } else {
                                    out.extend(ch.to_lowercase());
                                }
                                capitalize = false;
                            } else {
                                out.push(ch);
                                capitalize = true;
                            }
                        }
                        out
                    }
                };
                format!("{converted}{extension}")
            }
        }.trim().to_string();

        if new_name.is_empty() || new_name == "." || new_name == ".."
            || new_name.contains('/') || new_name.contains('\0')
        {
            return Err(format!("Invalid new name for {original}"));
        }
        proposals.push((path.clone(), original.clone(), new_name));
    }

    let changed_sources: std::collections::HashSet<PathBuf> = proposals.iter()
        .filter_map(|(path, _, new_name)| {
            let target = path.parent().unwrap_or(Path::new("/")).join(new_name);
            (target != *path).then_some(path.clone())
        })
        .collect();
    let mut targets = std::collections::HashSet::new();
    let mut pairs = Vec::new();
    let mut lines = Vec::new();
    for (path, original, new_name) in proposals {
        let target = path.parent().unwrap_or(Path::new("/")).join(&new_name);
        if target != path {
            if !targets.insert(target.clone()) {
                return Err(format!("Several items would be renamed to {new_name}"));
            }
            if std::fs::symlink_metadata(&target).is_ok() && !changed_sources.contains(&target) {
                return Err(format!("An item named {new_name} already exists"));
            }
            pairs.push((path, target));
        }
        lines.push(format!("{original}  →  {new_name}"));
    }
    if pairs.is_empty() {
        return Err("The preview contains no changes".into());
    }
    Ok((pairs, lines.join("\\n")))
}

fn show_batch_rename_dialog(
    parent: &gtk::Window,
    items: &[(PathBuf, String, bool)],
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let dialog = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(true)
        .title(format!("Batch Rename — {} items", items.len()))
        .default_width(620)
        .default_height(540)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(14);
    content.set_margin_bottom(14);
    content.set_margin_start(16);
    content.set_margin_end(16);

    let mode = gtk::DropDown::from_strings(&["Find & Replace", "Numbered Pattern", "Change Case"]);
    let find = gtk::Entry::builder().placeholder_text("Find text or regular expression").build();
    let replace = gtk::Entry::builder().placeholder_text("Replace with").build();
    let pattern = gtk::Entry::builder().text("[name] ###").build();
    let start = gtk::Entry::builder().text("1").build();
    let case_mode = gtk::DropDown::from_strings(&["lowercase", "UPPERCASE", "Title Case"]);
    let use_regex = gtk::CheckButton::with_label("Regular expression");
    let match_case = gtk::CheckButton::with_label("Match case");
    let preview = gtk::Label::new(None);
    preview.set_xalign(0.0);
    preview.set_selectable(true);
    preview.set_wrap(true);
    preview.set_valign(gtk::Align::Start);
    let preview_scroll = gtk::ScrolledWindow::builder()
        .min_content_height(150)
        .max_content_height(250)
        .vexpand(true)
        .child(&preview)
        .build();
    let error_label = gtk::Label::new(None);
    error_label.set_xalign(0.0);
    error_label.add_css_class("error");
    error_label.set_wrap(true);
    let rename_button = gtk::Button::with_label("Rename");
    rename_button.add_css_class("suggested-action");
    rename_button.set_sensitive(false);

    let find_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    find_row.append(&find);
    find_row.append(&replace);
    find.set_hexpand(true);
    replace.set_hexpand(true);
    let pattern_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    pattern.set_hexpand(true);
    pattern_row.append(&pattern);
    start.set_width_chars(8);
    start.set_tooltip_text(Some("First number in the sequence"));
    pattern_row.append(&start);
    content.append(&mode);
    content.append(&find_row);
    content.append(&use_regex);
    content.append(&match_case);
    content.append(&pattern_row);
    content.append(&case_mode);
    content.append(&gtk::Label::new(Some("Preview")));
    content.append(&preview_scroll);
    content.append(&error_label);
    content.append(&rename_button);
    dialog.content_area().append(&content);

    let preview_pairs = Rc::new(RefCell::new(Vec::<(PathBuf, PathBuf)>::new()));
    let items_owned = items.to_vec();
    let mode_ref = mode.clone();
    let find_ref = find.clone();
    let replace_ref = replace.clone();
    let pattern_ref = pattern.clone();
    let start_ref = start.clone();
    let case_ref = case_mode.clone();
    let regex_ref = use_regex.clone();
    let match_case_ref = match_case.clone();
    let preview_ref = preview.clone();
    let error_ref = error_label.clone();
    let rename_ref = rename_button.clone();
    let pairs_ref = preview_pairs.clone();

    let refresh_preview: Rc<dyn Fn()> = Rc::new(move || {
        let start_number = start_ref.text().parse::<u64>().unwrap_or(1);
        match batch_rename_preview(
            &items_owned,
            mode_ref.selected(),
            &find_ref.text(),
            &replace_ref.text(),
            &pattern_ref.text(),
            start_number,
            case_ref.selected(),
            regex_ref.is_active(),
            match_case_ref.is_active(),
        ) {
            Ok((pairs, text)) => {
                *pairs_ref.borrow_mut() = pairs;
                preview_ref.set_text(&text);
                error_ref.set_text("");
                rename_ref.set_sensitive(true);
            }
            Err(error) => {
                pairs_ref.borrow_mut().clear();
                preview_ref.set_text("");
                error_ref.set_text(&error);
                rename_ref.set_sensitive(false);
            }
        }
    });
    for entry in [&find, &replace, &pattern, &start] {
        let refresh = refresh_preview.clone();
        entry.connect_changed(move |_| refresh());
    }
    for dropdown in [&mode, &case_mode] {
        let refresh = refresh_preview.clone();
        dropdown.connect_selected_notify(move |_| refresh());
    }
    for checkbox in [&use_regex, &match_case] {
        let refresh = refresh_preview.clone();
        checkbox.connect_toggled(move |_| refresh());
    }
    let update_visibility = {
        let mode = mode.clone();
        let find_row = find_row.clone();
        let use_regex = use_regex.clone();
        let match_case = match_case.clone();
        let pattern_row = pattern_row.clone();
        let case_mode = case_mode.clone();
        move || {
            let selected = mode.selected();
            find_row.set_visible(selected == 0);
            use_regex.set_visible(selected == 0);
            match_case.set_visible(selected == 0);
            pattern_row.set_visible(selected == 1);
            case_mode.set_visible(selected == 2);
        }
    };
    update_visibility();
    {
        let update = update_visibility.clone();
        mode.connect_selected_notify(move |_| update());
    }
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    let dialog_ref = dialog.clone();
    let rename_button_callback = rename_button.clone();
    let error_label_callback = error_label.clone();
    rename_button.connect_clicked(move |_| {
        let pairs = preview_pairs.borrow().clone();
        if pairs.is_empty() {
            return;
        }
        rename_button_callback.set_sensitive(false);
        error_label_callback.set_text("Renaming…");
        let (sender, receiver) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::spawn(move || {
            let _ = sender.send(loaf_core::fsops::batch_rename_pairs(&pairs));
        });
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        let dialog = dialog_ref.clone();
        let error_label = error_label_callback.clone();
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(45), move || {
            match receiver.try_recv() {
                Ok(Ok(())) => {
                    let current = nav.borrow().current.clone();
                    dialog.close();
                    status.set_text("Items renamed");
                    populate_files(&list, &current, &nav, &location, &status);
                    gtk::glib::ControlFlow::Break
                }
                Ok(Err(error)) => {
                    error_label.set_text(&error);
                    gtk::glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    error_label.set_text("Batch rename stopped unexpectedly");
                    gtk::glib::ControlFlow::Break
                }
            }
        });
    });
    dialog.connect_response(|dialog, _| dialog.close());
    refresh_preview();
    dialog.present();
}


fn disk_usage_ring_at(rings: &[disk_usage::Ring], x: f64, y: f64, width: f64, height: f64) -> Option<usize> {
    if !x.is_finite() || !y.is_finite() || width <= 0.0 || height <= 0.0 { return None; }
    let cx = width / 2.0;
    let cy = height / 2.0;
    let outer = (width.min(height) / 2.0 - 4.0).max(24.0);
    let inner = outer * 0.41;
    let span = (outer - inner) / 3.0;
    let dx = x - cx;
    let dy = y - cy;
    let radius = (dx * dx + dy * dy).sqrt();
    if radius < inner || radius > outer { return None; }
    let depth = ((radius - inner) / span).floor() as usize;
    if depth >= 3 { return None; }
    let angle = (dy.atan2(dx) + std::f64::consts::FRAC_PI_2 + std::f64::consts::TAU)
        % std::f64::consts::TAU;
    let fraction = angle / std::f64::consts::TAU;
    rings.iter().position(|ring| ring.depth == depth && fraction >= ring.start && fraction < ring.end)
}

fn render_disk_usage_focus(
    tree: Rc<disk_usage::DiskUsageTree>,
    node_id: usize,
    breadcrumbs_box: &gtk::Box,
    metrics: &gtk::Label,
    entries_box: &gtk::Box,
    focus_data: &Rc<RefCell<Option<disk_usage::Focus>>>,
    selected_ring: &Rc<Cell<Option<usize>>>,
    chart: &gtk::DrawingArea,
    status: &gtk::Label,
) {
    let focus = tree.focus(node_id);
    *focus_data.borrow_mut() = Some(focus.clone());
    selected_ring.set(None);
    while let Some(child) = breadcrumbs_box.first_child() { breadcrumbs_box.remove(&child); }
    for crumb in &focus.breadcrumbs {
        let button = gtk::Button::with_label(&crumb.name);
        button.add_css_class("flat");
        button.set_sensitive(crumb.node_id != focus.node_id);
        let tree = tree.clone();
        let node = crumb.node_id;
        let crumbs = breadcrumbs_box.clone();
        let metrics = metrics.clone();
        let entries = entries_box.clone();
        let focus_data = focus_data.clone();
        let selected = selected_ring.clone();
        let chart = chart.clone();
        let status = status.clone();
        button.connect_clicked(move |_| render_disk_usage_focus(
            tree.clone(), node, &crumbs, &metrics, &entries, &focus_data, &selected, &chart, &status
        ));
        breadcrumbs_box.append(&button);
    }
    let unreadable_suffix = if focus.error_count > 0 {
        format!(" · {} unreadable items", focus.error_count)
    } else {
        String::new()
    };
    metrics.set_text(&format!(
        "{} · {} allocated · {} logical · {} files · {} folders{}",
        focus.path.display(),
        format_size(focus.allocated),
        format_size(focus.logical),
        focus.files,
        focus.directories,
        unreadable_suffix
    ));
    while let Some(child) = entries_box.first_child() { entries_box.remove(&child); }
    for entry in &focus.entries {
        let item = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let name = if entry.is_dir && !entry.omitted {
            let button = gtk::Button::with_label(&entry.name);
            button.add_css_class("flat");
            button.set_halign(gtk::Align::Start);
            if let Some(child_id) = entry.node_id {
                let tree = tree.clone();
                let crumbs = breadcrumbs_box.clone();
                let metrics = metrics.clone();
                let entries_box = entries_box.clone();
                let focus_data = focus_data.clone();
                let selected = selected_ring.clone();
                let chart = chart.clone();
                let status = status.clone();
                button.connect_clicked(move |_| render_disk_usage_focus(
                    tree.clone(), child_id, &crumbs, &metrics, &entries_box, &focus_data, &selected, &chart, &status
                ));
            }
            button
        } else {
            let label = gtk::Button::with_label(&entry.name);
            label.add_css_class("flat");
            label.set_halign(gtk::Align::Start);
            label.set_sensitive(false);
            label
        };
        name.set_hexpand(true);
        name.set_tooltip_text(Some(if entry.omitted {
            "Additional files grouped into this summary row"
        } else if entry.has_error {
            "Some contents could not be read"
        } else if entry.is_dir {
            "Open this directory in the cached allocation tree"
        } else {
            "File allocation details"
        }));
        line.append(&name);
        let mut detail = format!(
            "{} allocated · {} logical · {:.1}%",
            format_size(entry.allocated), format_size(entry.logical), entry.percent
        );
        if entry.is_dir {
            detail.push_str(&format!(" · {} files · {} folders", entry.files, entry.directories));
        }
        if entry.has_error {
            detail.push_str(" · partial");
        }
        let size = gtk::Label::new(Some(&detail));
        size.add_css_class("dim-label");
        size.set_xalign(1.0);
        line.append(&size);
        let bar = gtk::ProgressBar::new();
        bar.set_fraction((entry.percent / 100.0).clamp(0.0, 1.0));
        bar.set_show_text(true);
        bar.set_text(Some(&format!("{:.1}%", entry.percent)));
        item.append(&line);
        item.append(&bar);
        entries_box.append(&item);
    }
    let status_message = if focus.error_count > 0 {
        format!("Analysis complete with {} unreadable item(s) skipped.", focus.error_count)
    } else {
        "Cached allocation tree · select a directory ring, breadcrumb, or folder row to drill down.".to_string()
    };
    status.set_text(&status_message);
    chart.queue_draw();
}

fn calculate_directory_size(root: &Path) -> (u64, u64, u64, u64) {
    let mut stack = vec![root.to_path_buf()];
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut directories = 0u64;
    let mut errors = 0u64;
    while let Some(directory) = stack.pop() {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            let metadata = match std::fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                directories += 1;
                stack.push(entry.path());
            } else if metadata.is_file() {
                files += 1;
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }
    (bytes, files, directories, errors)
}


/// Return the top-level donut segment under a pointer, using the same
/// clockwise-from-top angular convention as the chart renderer.
fn sunburst_segment_at(
    values: &[(String, u64)],
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Option<usize> {
    if values.is_empty() || !x.is_finite() || !y.is_finite() {
        return None;
    }
    let cx = width / 2.0;
    let cy = height / 2.0;
    let outer = (width.min(height) * 0.43).max(30.0);
    let inner = outer * 0.48;
    let dx = x - cx;
    let dy = y - cy;
    let radius = (dx * dx + dy * dy).sqrt();
    if radius < inner || radius > outer {
        return None;
    }
    let total = values.iter().map(|value| value.1).sum::<u64>();
    if total == 0 {
        return None;
    }
    let mut angle = dy.atan2(dx) + std::f64::consts::FRAC_PI_2;
    if angle < 0.0 {
        angle += std::f64::consts::TAU;
    }
    let target = angle / std::f64::consts::TAU * total as f64;
    let mut cursor = 0.0;
    for (index, (_, bytes)) in values.iter().enumerate() {
        if *bytes == 0 {
            continue;
        }
        cursor += *bytes as f64;
        if target < cursor || (index == values.len() - 1 && target <= cursor) {
            return Some(index);
        }
    }
    None
}

#[cfg(unix)]
fn calculate_directory_breakdown(root: &Path) -> Vec<(String, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let root_device = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata.dev(),
        Err(_) => return Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else { return result };
    for entry in entries.flatten() {
        let child = entry.path();
        let Ok(child_metadata) = std::fs::symlink_metadata(&child) else { continue };
        if child_metadata.file_type().is_symlink() || child_metadata.dev() != root_device { continue; }
        let name = entry.file_name().to_string_lossy().into_owned();
        let mut stack = vec![child];
        let mut logical = 0u64;
        let mut allocated = 0u64;
        while let Some(path) = stack.pop() {
            let Ok(metadata) = std::fs::symlink_metadata(&path) else { continue };
            if metadata.file_type().is_symlink() || metadata.dev() != root_device { continue; }
            if metadata.is_dir() {
                if let Ok(children) = std::fs::read_dir(&path) {
                    stack.extend(children.flatten().map(|entry| entry.path()));
                }
            } else if metadata.is_file()
                && (metadata.nlink() <= 1 || seen.insert((metadata.dev(), metadata.ino())))
            {
                logical = logical.saturating_add(metadata.len());
                allocated = allocated.saturating_add(metadata.blocks().saturating_mul(512));
            }
        }
        result.push((name, logical, allocated));
    }
    result.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    result
}

#[cfg(not(unix))]
fn calculate_directory_breakdown(root: &Path) -> Vec<(String, u64, u64)> {
    let mut result = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else { return result };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let logical = if path.is_dir() { calculate_directory_size(&path).0 } else {
            std::fs::metadata(&path).map(|metadata| metadata.len()).unwrap_or(0)
        };
        result.push((name, logical, logical));
    }
    result.sort_by(|a, b| b.2.cmp(&a.2));
    result
}

#[cfg(unix)]
fn calculate_directory_allocated_size(root: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let root_device = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata.dev(),
        Err(_) => return 0,
    };
    let mut stack = vec![root.to_path_buf()];
    let mut seen = std::collections::HashSet::new();
    let mut allocated = 0u64;
    while let Some(directory) = stack.pop() {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if metadata.file_type().is_symlink() || metadata.dev() != root_device {
                continue;
            }
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file()
                && (metadata.nlink() <= 1 || seen.insert((metadata.dev(), metadata.ino())))
            {
                allocated = allocated.saturating_add(metadata.blocks().saturating_mul(512));
            }
        }
    }
    allocated
}

#[cfg(not(unix))]
fn calculate_directory_allocated_size(root: &Path) -> u64 {
    calculate_directory_size(root).0
}



fn file_type_icon_map_path() -> PathBuf {
    loaf_core::util::config_home().join("loaf-gtk/file-type-icons.json")
}

fn load_file_type_icon_map() -> std::collections::HashMap<String, String> {
    std::fs::read(file_type_icon_map_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn file_type_icon_key(path: &Path, is_dir: bool) -> Option<String> {
    if is_dir { return Some("folder".into()); }
    if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
        match name.to_ascii_lowercase().as_str() {
            "readme" | "license" | "copying" | "authors" | "changelog" | "news" => return Some("text".into()),
            "makefile" | "dockerfile" | "containerfile" | "justfile" | "rakefile" | "gemfile" | "procfile" | ".gitignore" | ".gitattributes" | ".gitmodules" | ".editorconfig" => return Some("code".into()),
            _ => {}
        }
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let group = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "svg" | "avif" | "heic" => "image",
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "m4v" | "mpeg" | "mpg" => "video",
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" => "audio",
        "pdf" => "pdf",
        "odt" | "doc" | "docx" | "rtf" => "document",
        "ods" | "xls" | "xlsx" | "csv" => "spreadsheet",
        "odp" | "ppt" | "pptx" => "presentation",
        "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" => "archive",
        "rs" | "c" | "h" | "cpp" | "hpp" | "py" | "js" | "ts" | "jsx" | "tsx" | "qml" | "html" | "css" | "sh" | "toml" | "json" | "yaml" | "yml" | "xml" | "go" | "java" | "kt" | "swift" | "rb" | "php" | "sql" | "vue" | "svelte" => "code",
        "txt" | "md" | "markdown" | "log" | "rst" | "nfo" => "text",
        "ttf" | "otf" | "woff" | "woff2" | "pfb" | "pcf" | "bdf" => "font",
        "epub" | "mobi" | "azw" | "azw3" | "fb2" | "djvu" => "ebook",
        "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" => "database",
        "iso" | "img" | "dmg" | "vhd" | "vhdx" | "qcow2" => "disk-image",
        "deb" | "rpm" | "pkg" | "apk" | "appimage" | "flatpak" => "package",
        "srt" | "vtt" | "ass" | "ssa" | "sub" => "subtitle",
        "psd" | "ai" | "xcf" | "sketch" | "fig" | "afdesign" => "design",
        "blend" | "obj" | "stl" | "fbx" | "gltf" | "glb" | "3ds" => "3d",
        "step" | "stp" | "dwg" | "dxf" | "iges" | "igs" => "cad",
        _ => return Some(format!("extension:{ext}")),
    };
    Some(group.into())
}

fn set_file_type_icon(key: &str, icon_name: &str) -> Result<(), String> {
    if key.is_empty() || icon_name.is_empty() || icon_name.contains('/') || icon_name.contains('\\') {
        return Err("Invalid file type icon selection.".into());
    }
    let display = gtk::gdk::Display::default().ok_or("No display is available")?;
    if !gtk::IconTheme::for_display(&display).has_icon(icon_name) {
        return Err("That icon is no longer available in the current icon theme.".into());
    }
    let mut icons = load_file_type_icon_map();
    icons.insert(key.to_string(), icon_name.to_string());
    let path = file_type_icon_map_path();
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let bytes = serde_json::to_vec_pretty(&icons).map_err(|e| e.to_string())?;
    loaf_core::util::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

fn set_file_type_phosphor_icon(key: &str, name: &str, weight: &str, color: &str) -> Result<(), String> {
    if key.is_empty() || phosphor::codepoint(name).is_none() || phosphor::font_family(weight).is_none() {
        return Err("Choose a valid file type, Phosphor glyph, and weight.".into());
    }
    if !color.is_empty() && !(color.len() == 7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("Use a six-digit hexadecimal color such as #5e5ce6.".into());
    }
    let spec = serde_json::json!({"kind":"glyph","name":name,"color":color,"weight":weight}).to_string();
    let mut icons = load_file_type_icon_map();
    icons.insert(key.to_string(), spec);
    let path = file_type_icon_map_path();
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|error| error.to_string())?; }
    let bytes = serde_json::to_vec_pretty(&icons).map_err(|error| error.to_string())?;
    loaf_core::util::write_atomic(&path, &bytes).map_err(|error| error.to_string())
}

fn clear_file_type_icon(key: &str) -> Result<(), String> {
    let mut icons = load_file_type_icon_map();
    icons.remove(key);
    let path = file_type_icon_map_path();
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let bytes = serde_json::to_vec_pretty(&icons).map_err(|e| e.to_string())?;
    loaf_core::util::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

fn computer_icon_path() -> PathBuf {
    loaf_core::util::config_home().join("loaf-gtk/computer-icon.json")
}

fn load_computer_icon() -> Option<String> {
    let bytes = std::fs::read(computer_icon_path()).ok()?;
    if let Ok(name) = serde_json::from_slice::<String>(&bytes) {
        return (!name.is_empty()).then_some(name);
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    (value["kind"].as_str() == Some("glyph")).then(|| value.to_string())
}

fn set_computer_icon(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return Err("Choose a valid theme icon.".into());
    }
    let display = gtk::gdk::Display::default().ok_or("No display is available")?;
    if !gtk::IconTheme::for_display(&display).has_icon(name) {
        return Err("That icon is no longer available in the current icon theme.".into());
    }
    let path = computer_icon_path();
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let bytes = serde_json::to_vec(name).map_err(|e| e.to_string())?;
    loaf_core::util::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

fn set_computer_phosphor_icon(name: &str, weight: &str, color: &str) -> Result<(), String> {
    if phosphor::codepoint(name).is_none() || phosphor::font_family(weight).is_none() {
        return Err("Choose a valid Phosphor glyph and weight.".into());
    }
    if !color.is_empty() && !(color.len() == 7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("Use a six-digit hexadecimal color such as #5e5ce6.".into());
    }
    let spec = serde_json::json!({"kind":"glyph","name":name,"color":color,"weight":weight});
    let path = computer_icon_path();
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    let bytes = serde_json::to_vec(&spec).map_err(|e| e.to_string())?;
    loaf_core::util::write_atomic(&path, &bytes).map_err(|e| e.to_string())
}

fn clear_computer_icon() -> Result<(), String> {
    let path = computer_icon_path();
    if path.exists() { std::fs::remove_file(path).map_err(|e| e.to_string())?; }
    Ok(())
}

fn custom_icon_map_path() -> PathBuf {
    loaf_core::util::config_home().join("loaf-gtk/custom-icons.json")
}

fn load_custom_icon_map() -> std::collections::HashMap<String, String> {
    std::fs::read(custom_icon_map_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn custom_icon_extension_allowed(path: &Path, size: u64) -> bool {
    size > 0
        && size <= 16 * 1024 * 1024
        && path.extension().and_then(|value| value.to_str())
            .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg" | "ico"))
}

fn set_custom_icon_for_path(item: &Path, source: &Path) -> Result<(), String> {
    if !item.exists() { return Err("The selected item no longer exists.".into()); }
    let metadata = std::fs::metadata(source).map_err(|error| error.to_string())?;
    if !metadata.is_file() || !custom_icon_extension_allowed(source, metadata.len()) {
        return Err("Choose a PNG, JPEG, WebP, SVG, or ICO image no larger than 16 MiB.".into());
    }
    let directory = loaf_core::util::data_home().join("loaf-gtk/custom-icons");
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos()).unwrap_or(0);
    let extension = source.extension().and_then(|value| value.to_str()).unwrap_or("png").to_ascii_lowercase();
    let destination = directory.join(format!("{:016x}-{stamp}.{extension}", std::process::id()));
    std::fs::copy(source, &destination).map_err(|error| error.to_string())?;
    let mut icons = load_custom_icon_map();
    let previous = icons.insert(item.to_string_lossy().into_owned(), destination.to_string_lossy().into_owned());
    let bytes = serde_json::to_vec_pretty(&icons).map_err(|error| error.to_string())?;
    let map_path = custom_icon_map_path();
    if let Some(parent) = map_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    if let Err(error) = loaf_core::util::write_atomic(&map_path, &bytes) {
        let _ = std::fs::remove_file(&destination);
        return Err(error.to_string());
    }
    if let Some(previous) = previous.filter(|value| !value.starts_with("theme:")) {
        let _ = std::fs::remove_file(previous);
    }
    Ok(())
}


fn set_theme_icon_for_path(item: &Path, icon_name: &str) -> Result<(), String> {
    if !item.exists() { return Err("The selected item no longer exists.".into()); }
    let icon_name = icon_name.trim();
    if icon_name.is_empty() || icon_name.contains('/') || icon_name.contains('\\') {
        return Err("Choose a valid theme icon.".into());
    }
    let display = gtk::gdk::Display::default().ok_or("No display is available")?;
    let theme = gtk::IconTheme::for_display(&display);
    if !theme.has_icon(icon_name) {
        return Err("That icon is no longer available in the current icon theme.".into());
    }
    let mut icons = load_custom_icon_map();
    let previous = icons.insert(item.to_string_lossy().into_owned(), format!("theme:{icon_name}"));
    let map_path = custom_icon_map_path();
    if let Some(parent) = map_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(&icons).map_err(|error| error.to_string())?;
    loaf_core::util::write_atomic(&map_path, &bytes).map_err(|error| error.to_string())?;
    if let Some(previous) = previous.filter(|value| !value.starts_with("theme:")) {
        let _ = std::fs::remove_file(previous);
    }
    Ok(())
}

fn parse_phosphor_icon_spec(spec: &str) -> Option<(char, String, String)> {
    let value: serde_json::Value = serde_json::from_str(spec).ok()?;
    if value["kind"].as_str()? != "glyph" { return None; }
    let name = value["name"].as_str()?;
    let weight = value["weight"].as_str().unwrap_or("regular");
    let color = value["color"].as_str().unwrap_or("");
    let font = phosphor::font_family(weight)?;
    if !color.is_empty() && !(color.len() == 7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit())) {
        return None;
    }
    Some((phosphor::codepoint(name)?, font.to_string(), color.to_string()))
}

fn phosphor_icon_markup(spec: &str, pixels: i32) -> Option<String> {
    let (glyph, family, color) = parse_phosphor_icon_spec(spec)?;
    let value: serde_json::Value = serde_json::from_str(spec).ok()?;
    let weight = value["weight"].as_str().unwrap_or("regular");
    let size = pixels.max(8) * gtk::pango::SCALE;
    let color_attr = if color.is_empty() { String::new() } else { format!(" foreground=\"{color}\"") };
    Some(if weight == "duotone" && !matches!(value["name"].as_str()?, "plus" | "minus" | "x") {
        let overlay = char::from_u32(glyph as u32 + 1)?;
        format!(
            "<span font_family=\"{family}\"{color_attr} foreground_alpha=\"32768\" size=\"{size}\">{glyph}</span><span font_family=\"{family}\"{color_attr} size=\"{size}\">{overlay}</span>"
        )
    } else {
        format!("<span font_family=\"{family}\"{color_attr} size=\"{size}\">{glyph}</span>")
    })
}

fn phosphor_icon_label(spec: &str, pixels: i32) -> Option<gtk::Label> {
    let label = gtk::Label::new(None);
    label.set_markup(&phosphor_icon_markup(spec, pixels)?);
    label.set_halign(gtk::Align::Center);
    label.set_valign(gtk::Align::Center);
    label.set_tooltip_text(Some("Custom Phosphor glyph"));
    Some(label)
}

fn set_phosphor_icon_for_path(item: &Path, name: &str, weight: &str, color: &str) -> Result<(), String> {
    if !item.exists() { return Err("The selected item no longer exists.".into()); }
    if phosphor::codepoint(name).is_none() || phosphor::font_family(weight).is_none() {
        return Err("Choose a valid Phosphor glyph and weight.".into());
    }
    if !color.is_empty() && !(color.len() == 7 && color.starts_with('#') && color[1..].bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("Use a six-digit hexadecimal color such as #5e5ce6.".into());
    }
    let spec = serde_json::json!({"kind":"glyph","name":name,"color":color,"weight":weight}).to_string();
    let mut icons = load_custom_icon_map();
    let key = item.to_string_lossy().into_owned();
    let previous = icons.insert(key, spec);
    let map_path = custom_icon_map_path();
    if let Some(parent) = map_path.parent() { std::fs::create_dir_all(parent).map_err(|error| error.to_string())?; }
    let bytes = serde_json::to_vec_pretty(&icons).map_err(|error| error.to_string())?;
    loaf_core::util::write_atomic(&map_path, &bytes).map_err(|error| error.to_string())?;
    if let Some(previous) = previous.filter(|value| !value.starts_with("theme:") && !value.starts_with('{')) {
        let _ = std::fs::remove_file(previous);
    }
    Ok(())
}

fn move_custom_icon_mapping(from: &Path, to: &Path) -> Result<(), String> {
    let mut icons = load_custom_icon_map();
    let from = from.to_string_lossy().into_owned();
    let to = to.to_string_lossy().into_owned();
    let prefix = format!("{}/", from.trim_end_matches('/'));
    let moved: Vec<(String, String, String)> = icons.iter()
        .filter(|(key, _)| key.as_str() == from || key.starts_with(&prefix))
        .map(|(key, icon)| {
            let suffix = key.strip_prefix(&from).unwrap_or("");
            (key.clone(), format!("{to}{suffix}"), icon.clone())
        })
        .collect();
    if moved.is_empty() { return Ok(()); }
    for (old, new, icon) in moved {
        icons.remove(&old);
        icons.insert(new, icon);
    }
    let map_path = custom_icon_map_path();
    if let Some(parent) = map_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(&icons).map_err(|error| error.to_string())?;
    loaf_core::util::write_atomic(&map_path, &bytes).map_err(|error| error.to_string())
}

fn clear_custom_icon_for_path(item: &Path) -> Result<(), String> {
    let mut icons = load_custom_icon_map();
    if let Some(previous) = icons.remove(&item.to_string_lossy().into_owned()) {
        let bytes = serde_json::to_vec_pretty(&icons).map_err(|error| error.to_string())?;
        let map_path = custom_icon_map_path();
        if let Some(parent) = map_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        loaf_core::util::write_atomic(&map_path, &bytes).map_err(|error| error.to_string())?;
        if !previous.starts_with("theme:") { let _ = std::fs::remove_file(previous); }
    }
    Ok(())
}

fn metadata_category(key: &str) -> Option<(&'static str, &'static str)> {
    let key = key.rsplit(':').next().unwrap_or(key).to_ascii_lowercase();
    let row = match key.as_str() {
        "imagewidth" | "imageheight" | "exifimagewidth" | "exifimageheight" => ("Camera & Photo", "Dimensions"),
        "datetimeoriginal" | "createdate" | "mediacreatedate" => ("Camera & Photo", "Date Taken"),
        "make" => ("Camera & Photo", "Camera Make"),
        "model" | "uniquecameramodel" => ("Camera & Photo", "Camera Model"),
        "serialnumber" | "internalserialnumber" | "cameraid" | "bodyserialnumber" => ("Camera & Photo", "Camera ID"),
        "iso" | "isospeedratings" => ("Camera & Photo", "ISO Speed"),
        "fnumber" | "aperture" | "aperturevalue" => ("Camera & Photo", "F-Stop"),
        "exposuretime" | "shutterspeed" | "shutterspeedvalue" => ("Camera & Photo", "Exposure Time"),
        "focallength" => ("Camera & Photo", "Focal Length"),
        "lensmodel" | "lensid" | "lens" => ("Camera & Photo", "Lens Model"),
        "flash" => ("Camera & Photo", "Flash Mode"),
        "gpsposition" | "gpslatitude" | "gpslongitude" => ("Camera & Photo", "GPS Coordinates"),
        "colorspace" => ("Camera & Photo", "Color Space"),
        "orientation" => ("Camera & Photo", "Orientation"),
        "duration" | "mediaduration" => ("Audio & Video", "Duration"),
        "bitrate" | "avgbitrate" | "audiobitrate" | "videobitrate" => ("Audio & Video", "Bitrate"),
        "r_frame_rate" | "avg_frame_rate" | "videoframerate" => ("Audio & Video", "Frame Rate"),
        "codec_name" | "videocodec" | "compressorid" | "compressorname" => ("Audio & Video", "Video Codec"),
        "audio_codec" => ("Audio & Video", "Audio Codec"),
        "title" => ("Audio & Video", "Title"),
        "artist" | "albumartist" | "composer" => ("Audio & Video", "Artist"),
        "album" => ("Audio & Video", "Album"),
        "genre" => ("Audio & Video", "Genre"),
        "track" | "tracknumber" => ("Audio & Video", "Track"),
        "date" | "year" | "contentcreatedate" => ("Audio & Video", "Year"),
        "author" | "creator" => ("Document", "Author"),
        "pagecount" | "pages" => ("Document", "Pages"),
        "creatortool" | "software" | "producer" | "application" => ("Document", "Program Name"),
        _ => return None,
    };
    Some(row)
}

fn metadata_value(value: &serde_json::Value) -> Option<String> {
    let value = match value {
        serde_json::Value::String(value) => value.trim().to_string(),
        serde_json::Value::Number(value) => value.to_string(),
        serde_json::Value::Bool(value) => value.to_string(),
        _ => String::new(),
    };
    (!value.is_empty() && value != "0" && value != "0/0" && value.to_ascii_lowercase() != "unknown").then_some(value)
}

fn collect_media_metadata_from_json(
    exif_json: &str,
    ffprobe_json: &str,
) -> Vec<(String, Vec<(String, String)>)> {
    let mut grouped: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |key: &str, value: &serde_json::Value| {
        let Some((category, label)) = metadata_category(key) else { return };
        let Some(value) = metadata_value(value) else { return };
        let identity = (category.to_string(), label.to_string());
        if !seen.insert(identity) { return; }
        if let Some((_, rows)) = grouped.iter_mut().find(|(name, _)| name == category) {
            rows.push((label.to_string(), value));
        } else {
            grouped.push((category.to_string(), vec![(label.to_string(), value)]));
        }
    };
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(exif_json) {
        if let Some(object) = value.as_array().and_then(|items| items.first()).and_then(|item| item.as_object()) {
            let width = object.iter().find(|(key, _)| key.ends_with("ImageWidth")).map(|(_, value)| value);
            let height = object.iter().find(|(key, _)| key.ends_with("ImageHeight")).map(|(_, value)| value);
            if let (Some(width), Some(height)) = (width.and_then(metadata_value), height.and_then(metadata_value)) {
                add("ImageWidth", &serde_json::Value::String(format!("{width} × {height}")));
            }
            for (key, value) in object {
                if !matches!(key.as_str(), "ImageWidth" | "ImageHeight" | "ExifImageWidth" | "ExifImageHeight") {
                    add(key, value);
                }
            }
        }
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(ffprobe_json) {
        if let Some(format) = value.get("format").and_then(|v| v.as_object()) {
            if let Some(tags) = format.get("tags").and_then(|v| v.as_object()) {
                for (key, value) in tags { add(key, value); }
            }
            if let Some(duration) = format.get("duration").and_then(metadata_value) {
                add("duration", &serde_json::Value::String(format!("{duration} s")));
            }
            if let Some(bitrate) = format.get("bit_rate").and_then(metadata_value) {
                add("bitrate", &serde_json::Value::String(format!("{bitrate} bit/s")));
            }
        }
        if let Some(streams) = value.get("streams").and_then(|v| v.as_array()) {
            for stream in streams {
                let Some(object) = stream.as_object() else { continue };
                let kind = object.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
                if kind == "video" {
                    if let (Some(w), Some(h)) = (object.get("width").and_then(metadata_value), object.get("height").and_then(metadata_value)) {
                        add("ImageWidth", &serde_json::Value::String(format!("{w} × {h}")));
                    }
                    if let Some(codec) = object.get("codec_name") { add("codec_name", codec); }
                    if let Some(rate) = object.get("avg_frame_rate").or_else(|| object.get("r_frame_rate")) {
                        if let Some(rate) = metadata_value(rate) {
                            add("avg_frame_rate", &serde_json::Value::String(rate));
                        }
                    }
                } else if kind == "audio" {
                    if let Some(codec) = object.get("codec_name") { add("audio_codec", codec); }
                }
            }
        }
    }
    drop(add);
    grouped
}

fn collect_media_metadata(path: &Path) -> Vec<(String, Vec<(String, String)>)> {
    let exif = std::process::Command::new("exiftool")
        .args(["-json", "-G1", "-s"])
        .arg(path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    let probe = std::process::Command::new("ffprobe")
        .args(["-v", "quiet", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    collect_media_metadata_from_json(&exif, &probe)
}

fn checksum_matches(expected: &str, md5: &str, sha256: &str) -> bool {
    let expected = expected.trim();
    !expected.is_empty()
        && (expected.eq_ignore_ascii_case(md5) || expected.eq_ignore_ascii_case(sha256))
}

fn calculate_file_checksums(path: &Path) -> std::io::Result<(String, String)> {
    use md5::Digest;
    let mut file = std::fs::File::open(path)?;
    let mut md5 = md5::Md5::new();
    let mut sha256 = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let count = std::io::Read::read(&mut file, &mut buffer)?;
        if count == 0 {
            break;
        }
        md5.update(&buffer[..count]);
        sha256.update(&buffer[..count]);
    }
    Ok((format!("{:x}", md5.finalize()), format!("{:x}", sha256.finalize())))
}

#[cfg(unix)]
fn effective_uid_from_proc_status(status: &str) -> Option<u32> {
    status.lines().find_map(|line| {
        let values = line.strip_prefix("Uid:")?.split_whitespace().collect::<Vec<_>>();
        values.get(1)?.parse().ok()
    })
}

fn effective_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    effective_uid_from_proc_status(&status)
}

fn apply_permissions(path: &Path, mode: u32, recursive: bool) -> Result<(usize, usize), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let root_meta = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if root_meta.file_type().is_symlink() {
        return Err("Changing permissions on a symbolic link is not supported".into());
    }
    if effective_uid() != Some(root_meta.uid()) {
        return Err("Only the file owner can change these permissions".into());
    }
    let mut paths = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    let mut errors = Vec::new();
    while let Some(current) = stack.pop() {
        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) => {
                errors.push(format!("{}: {error}", current.display()));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if recursive && metadata.is_dir() {
            match std::fs::read_dir(&current) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => stack.push(entry.path()),
                            Err(error) => errors.push(error.to_string()),
                        }
                    }
                }
                Err(error) => errors.push(format!("{}: {error}", current.display())),
            }
        }
        paths.push((current, metadata.mode()));
    }
    let mut changed = 0usize;
    for (current, old_mode) in paths.iter().rev() {
        let new_mode = (old_mode & !0o777) | (mode & 0o777);
        if let Err(error) = std::fs::set_permissions(current, std::fs::Permissions::from_mode(new_mode)) {
            errors.push(format!("{}: {error}", current.display()));
        } else {
            changed += 1;
        }
    }
    if errors.is_empty() {
        Ok((changed, 0))
    } else {
        Err(format!(
            "Changed permissions on {changed} item(s); {} item(s) failed: {}",
            errors.len(),
            errors.into_iter().take(3).collect::<Vec<_>>().join("; ")
        ))
    }
}

fn show_create_archive_dialog(
    parent: &gtk::Window,
    items: &[PathBuf],
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let Some(first) = items.first() else { return };
    let directory = first.parent().unwrap_or(Path::new("/")).to_path_buf();
    if items.iter().any(|item| item.parent() != Some(directory.as_path())) {
        status.set_text("Archive creation currently requires items from the same folder");
        return;
    }
    let default_name = if items.len() == 1 {
        if first.is_dir() {
            first.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_else(|| "Archive".into())
        } else {
            first.file_stem().map(|name| name.to_string_lossy().to_string()).unwrap_or_else(|| "Archive".into())
        }
    } else {
        "Archive".into()
    };
    let dialog = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(true)
        .title("Create Archive")
        .default_width(460)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Create", gtk::ResponseType::Accept);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(14);
    content.set_margin_bottom(14);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.append(&gtk::Label::new(Some("Archive name")));
    let name = gtk::Entry::builder().text(&default_name).build();
    content.append(&name);
    content.append(&gtk::Label::new(Some("Format")));
    let format = gtk::DropDown::from_strings(&[
        "ZIP", "Encrypted ZIP", "7-Zip", "Tar", "Tar.GZ", "Tar.XZ", "Tar.BZ2",
    ]);
    content.append(&format);
    let password = gtk::PasswordEntry::new();
    password.set_show_peek_icon(true);
    password.set_placeholder_text(Some("Optional password"));
    content.append(&password);
    let note = gtk::Label::new(Some("Encrypted ZIP and 7-Zip use the password field. Other formats ignore it."));
    note.add_css_class("dim-label");
    note.set_wrap(true);
    content.append(&note);
    let error = gtk::Label::new(None);
    error.add_css_class("error");
    error.set_xalign(0.0);
    error.set_wrap(true);
    content.append(&error);
    dialog.content_area().append(&content);

    let items = items.to_vec();
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    let parent = parent.clone();
    dialog.connect_response(move |dialog, response| {
        if response != gtk::ResponseType::Accept {
            dialog.close();
            return;
        }
        let base = name.text().trim().to_string();
        if base.is_empty() || base == "." || base == ".." || base.contains('/') || base.contains('\0') {
            error.set_text("Enter a valid archive name");
            return;
        }
        let (format_name, extension) = match format.selected() {
            1 => ("zip_encrypted", ".zip"),
            2 => ("7z", ".7z"),
            3 => ("tar", ".tar"),
            4 => ("tar.gz", ".tar.gz"),
            5 => ("tar.xz", ".tar.xz"),
            6 => ("tar.bz2", ".tar.bz2"),
            _ => ("zip", ".zip"),
        };
        let archive_name = if base.to_lowercase().ends_with(extension) {
            base
        } else {
            format!("{base}{extension}")
        };
        let archive_path = directory.join(archive_name);
        if std::fs::symlink_metadata(&archive_path).is_ok() {
            error.set_text("An item with that name already exists");
            return;
        }
        let password = password.text().to_string();
        let format_name = format_name.to_string();
        let items = items.clone();
        dialog.close();
        run_archive_compress(
            &parent,
            &archive_path,
            &items,
            &format_name,
            &password,
            &nav,
            &list,
            &location,
            &status,
        );
    });
    dialog.present();
}

fn run_archive_compress(
    parent: &gtk::Window,
    archive_path: &Path,
    items: &[PathBuf],
    format: &str,
    password: &str,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let archive_path = archive_path.to_path_buf();
    let items = items.to_vec();
    let format = format.to_string();
    let password = password.to_string();
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let progress = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(false)
        .title("Creating Archive…")
        .default_width(360)
        .build();
    let message = gtk::Label::new(Some("Compressing selected items…"));
    message.set_margin_top(16);
    message.set_margin_bottom(16);
    message.set_margin_start(16);
    message.set_margin_end(16);
    progress.content_area().append(&message);
    progress.add_button("Cancel", gtk::ResponseType::Cancel);
    let cancel = cancelled.clone();
    let message_for_cancel = message.clone();
    progress.connect_response(move |_, response| {
        if response == gtk::ResponseType::Cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            message_for_cancel.set_text("Cancelling archive creation…");
        }
    });
    progress.present();
    let (sender, receiver) = std::sync::mpsc::channel();
    let cancelled_worker = cancelled.clone();
    let worker_archive = archive_path.clone();
    let worker_items = items.clone();
    std::thread::spawn(move || {
        let _ = sender.send(loaf_core::archive::compress(
            &worker_archive,
            &worker_items,
            &format,
            &password,
            &|| cancelled_worker.load(std::sync::atomic::Ordering::Relaxed),
        ));
    });
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    let directory = archive_path.parent().unwrap_or(Path::new("/")).to_path_buf();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
        match receiver.try_recv() {
            Ok(Ok(())) => {
                progress.close();
                let current = nav.borrow().current.clone();
                let refresh_path = if current == Path::new("recent://") || current == Path::new("starred://") { current } else { directory.clone() };
                populate_files(&list, &refresh_path, &nav, &location, &status);
                status.set_text(&format!("Created {}", archive_path.file_name().unwrap_or_default().to_string_lossy()));
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                progress.close();
                status.set_text(&format!("Archive creation failed: {error}"));
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                progress.close();
                status.set_text("Archive creation stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn show_archive_password_dialog(
    parent: &gtk::Window,
    archive_path: PathBuf,
    into_subfolder: bool,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let dialog = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(true)
        .title("Archive Password")
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Extract", gtk::ResponseType::Accept);
    let password = gtk::PasswordEntry::new();
    password.set_show_peek_icon(true);
    password.set_placeholder_text(Some("Password"));
    dialog.content_area().append(&password);
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    let parent = parent.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let value = password.text().to_string();
            if value.is_empty() {
                status.set_text("Enter the archive password");
                return;
            }
            nav.borrow_mut().archive_passwords.insert(archive_path.clone(), value.clone());
            dialog.close();
            extract_archive_with_password(
                &parent,
                &archive_path,
                into_subfolder,
                &value,
                &nav,
                &list,
                &location,
                &status,
            );
        } else {
            dialog.close();
            status.set_text("Archive extraction cancelled");
        }
    });
    dialog.present();
}

fn extract_archive(
    parent: &gtk::Window,
    archive_path: &Path,
    into_subfolder: bool,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let password = nav.borrow().archive_passwords.get(archive_path).cloned().unwrap_or_default();
    extract_archive_with_password(parent, archive_path, into_subfolder, &password, nav, list, location, status);
}

fn extract_archive_with_password(
    parent: &gtk::Window,
    archive_path: &Path,
    into_subfolder: bool,
    password: &str,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let archive_path = archive_path.to_path_buf();
    let parent = parent.clone();
    let password = password.to_string();
    let destination = archive_path.parent().unwrap_or(Path::new("/")).to_path_buf();
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let progress = gtk::Dialog::builder()
        .transient_for(&parent)
        .modal(false)
        .title("Extracting Archive…")
        .default_width(360)
        .build();
    let message = gtk::Label::new(Some("Extracting files safely…"));
    message.set_margin_top(16);
    message.set_margin_bottom(16);
    message.set_margin_start(16);
    message.set_margin_end(16);
    progress.content_area().append(&message);
    progress.add_button("Cancel", gtk::ResponseType::Cancel);
    let cancelled_for_response = cancelled.clone();
    let message_for_response = message.clone();
    progress.connect_response(move |_, response| {
        if response == gtk::ResponseType::Cancel {
            cancelled_for_response.store(true, std::sync::atomic::Ordering::Relaxed);
            message_for_response.set_text("Cancelling extraction…");
        }
    });
    progress.present();

    let (sender, receiver) = std::sync::mpsc::channel();
    let cancelled_worker = cancelled.clone();
    let archive_for_worker = archive_path.clone();
    let destination_for_worker = destination.clone();
    std::thread::spawn(move || {
        let _ = sender.send(loaf_core::archive_ops::extract_safely(
            &archive_for_worker,
            &destination_for_worker,
            into_subfolder,
            &password,
            &|| cancelled_worker.load(std::sync::atomic::Ordering::Relaxed),
        ));
    });
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
        match receiver.try_recv() {
            Ok(Ok((created, failed))) => {
                progress.close();
                let current = nav.borrow().current.clone();
                let refresh_path = if current == Path::new("recent://") || current == Path::new("starred://") { current } else { destination.clone() };
                populate_files(&list, &refresh_path, &nav, &location, &status);
                if let Some(error) = failed {
                    status.set_text(&format!("Extracted {} item(s), with errors: {error}", created.len()));
                } else {
                    status.set_text(&format!("Extracted {} item(s)", created.len()));
                }
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(loaf_core::archive::ArchiveError::NeedPassword)) => {
                progress.close();
                show_archive_password_dialog(
                    &parent,
                    archive_path.clone(),
                    into_subfolder,
                    &nav,
                    &list,
                    &location,
                    &status,
                );
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(loaf_core::archive::ArchiveError::Cancelled)) => {
                progress.close();
                status.set_text("Archive extraction cancelled");
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                progress.close();
                status.set_text(&format!("Archive extraction failed: {error}"));
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                progress.close();
                status.set_text("Archive extraction stopped unexpectedly");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn show_open_with_dialog(
    parent: &gtk::Window,
    paths: &[PathBuf],
    status: &gtk::Label,
) {
    let Some(first) = paths.first() else { return };
    let (content_type, _) = gtk::gio::content_type_guess(Some(first), None);
    let apps = gtk::gio::AppInfo::all_for_type(&content_type);
    let dialog = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(true)
        .title("Open With")
        .default_width(420)
        .default_height(420)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.append(&gtk::Label::new(Some(&format!(
        "Choose an application for {}",
        first.file_name().unwrap_or_default().to_string_lossy()
    ))));
    let always_default = gtk::CheckButton::with_label("Always use this application for this file type");
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    for app in apps {
        let row = gtk::ListBoxRow::new();
        let button = gtk::Button::with_label(&app.display_name());
        button.set_halign(gtk::Align::Fill);
        button.set_hexpand(true);
        button.add_css_class("flat");
        row.set_child(Some(&button));
        list.append(&row);
        let app = app.clone();
        let paths = paths.to_vec();
        let content_type = content_type.clone();
        let default = always_default.clone();
        let status = status.clone();
        let dialog = dialog.clone();
        button.connect_clicked(move |_| {
            if default.is_active() {
                if let Err(error) = app.set_as_default_for_type(&content_type) {
                    status.set_text(&format!("Could not set default application: {error}"));
                }
            }
            let files: Vec<gtk::gio::File> = paths.iter().map(|path| gtk::gio::File::for_path(path)).collect();
            match app.launch(&files, None::<&gtk::gio::AppLaunchContext>) {
                Ok(()) => status.set_text(&format!("Opened with {}", app.display_name())),
                Err(error) => status.set_text(&format!("Could not launch application: {error}")),
            }
            dialog.close();
        });
    }
    if list.first_child().is_none() {
        let empty = gtk::Label::new(Some("No compatible applications were found."));
        empty.add_css_class("dim-label");
        content.append(&empty);
    } else {
        let scroll = gtk::ScrolledWindow::builder()
            .min_content_height(240)
            .vexpand(true)
            .child(&list)
            .build();
        content.append(&scroll);
        content.append(&always_default);
    }
    dialog.content_area().append(&content);
    dialog.connect_response(|dialog, _| dialog.close());
    dialog.present();
}

fn show_properties_dialog(
    parent: &gtk::Window,
    path: &Path,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let dialog = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(true)
        .title("Properties")
        .default_width(620)
        .build();
    dialog.add_button("Close", gtk::ResponseType::Close);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    content.set_margin_top(16);
    let metadata = std::fs::symlink_metadata(path).ok();
    let target_metadata = std::fs::metadata(path).ok();
    let is_file = target_metadata.as_ref().is_some_and(|value| value.is_file());
    let is_dir = target_metadata.as_ref().is_some_and(|value| value.is_dir());
    let is_real_dir = metadata.as_ref().is_some_and(|value| value.is_dir());
    content.set_margin_bottom(16);
    content.set_margin_start(18);
    content.set_margin_end(18);
    let heading = gtk::Label::new(Some(
        &path.file_name().map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string())
    ));
    heading.set_xalign(0.0);
    heading.add_css_class("title-2");
    heading.set_wrap(true);
    let notebook = gtk::Notebook::new();
    notebook.set_scrollable(true);
    notebook.set_vexpand(true);
    notebook.set_size_request(-1, 440);
    let page = |title: &str, visible: bool| {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        page.set_margin_top(14);
        page.set_margin_bottom(14);
        page.set_margin_start(14);
        page.set_margin_end(14);
        if visible {
            let tab = gtk::Label::new(Some(title));
            let scroll = gtk::ScrolledWindow::builder()
                .hexpand(true)
                .vexpand(true)
                .child(&page)
                .build();
            notebook.append_page(&scroll, Some(&tab));
        }
        page
    };
    let overview_page = page("Overview", true);
    let storage_page = page("Storage", true);
    let details_page = page("Details", is_file);
    let permissions_page = page("Permissions", true);
    let open_with_page = page("Open With", is_file || is_dir);
    let checksums_page = page("Checksums", is_file);
    let icon_key = path.to_string_lossy().into_owned();
    let custom_icon_value = load_custom_icon_map().get(&icon_key).cloned()
        .filter(|icon| icon.starts_with("theme:") || icon.starts_with("{") || Path::new(icon).is_file());
    let hero = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let icon_preview = if let Some(icon) = custom_icon_value.as_ref() {
        if parse_phosphor_icon_spec(icon).is_some() {
            gtk::Image::from_icon_name("applications-graphics-symbolic")
        } else if let Some(name) = icon.strip_prefix("theme:") {
            gtk::Image::from_icon_name(name)
        } else {
            gtk::Image::from_file(icon)
        }
    } else {
        gtk::Image::from_icon_name(if is_dir { "folder-symbolic" } else { "text-x-generic-symbolic" })
    };
    icon_preview.set_pixel_size(48);
    icon_preview.set_valign(gtk::Align::Center);
    let hero_heading = gtk::Box::new(gtk::Orientation::Vertical, 4);
    hero_heading.set_valign(gtk::Align::Center);
    hero_heading.append(&heading);
    let icon_note_text = match custom_icon_value.as_deref() {
        Some(value) if parse_phosphor_icon_spec(value).is_some() => "Phosphor glyph icon",
        Some(value) if value.starts_with("theme:") => "Theme icon",
        Some(_) => "Custom image icon",
        None => "System icon",
    };
    let icon_note = gtk::Label::new(Some(icon_note_text));
    icon_note.add_css_class("dim-label");
    icon_note.set_xalign(0.0);
    hero_heading.append(&icon_note);
    hero.append(&icon_preview);
    hero.append(&hero_heading);
    overview_page.append(&hero);
    let is_symlink = metadata.as_ref().is_some_and(|value| value.file_type().is_symlink());
    let kind = if is_symlink { "Symbolic link" } else if is_dir { "Folder" } else if is_file { "File" } else { "Special item" };
    let logical_size = target_metadata.as_ref().filter(|meta| meta.is_file())
        .map(|meta| format_size(meta.len()))
        .unwrap_or_else(|| if is_real_dir { "Calculating…".into() } else { "–".into() });
    let allocated_size = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            target_metadata.as_ref().filter(|meta| meta.is_file())
                .map(|meta| format_size(meta.blocks().saturating_mul(512)))
                .unwrap_or_else(|| if is_real_dir { "Calculating…".into() } else { "–".into() })
        }
        #[cfg(not(unix))]
        {
            logical_size.clone()
        }
    };
    let summary_grid = gtk::Grid::new();
    summary_grid.set_column_spacing(8);
    summary_grid.set_row_spacing(8);
    let make_stat_tile = |label: &str, value: &str| {
        let tile = gtk::Box::new(gtk::Orientation::Vertical, 4);
        tile.add_css_class("card");
        tile.set_hexpand(true);
        tile.set_margin_top(8);
        tile.set_margin_bottom(8);
        tile.set_margin_start(10);
        tile.set_margin_end(10);
        let caption = gtk::Label::new(Some(label));
        caption.set_xalign(0.0);
        caption.add_css_class("dim-label");
        caption.add_css_class("caption");
        let value_label = gtk::Label::new(Some(value));
        value_label.set_xalign(0.0);
        value_label.add_css_class("title-3");
        value_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        value_label.set_max_width_chars(16);
        tile.append(&caption);
        tile.append(&value_label);
        tile
    };
    summary_grid.attach(&make_stat_tile(if is_dir { "Total size" } else { "Size" }, &logical_size), 0, 0, 1, 1);
    summary_grid.attach(&make_stat_tile(if is_dir { "Items inside" } else { "On disk" }, if is_dir { "Calculating…" } else { &allocated_size }), 1, 0, 1, 1);
    summary_grid.attach(&make_stat_tile("Type", kind), 2, 0, 1, 1);
    overview_page.append(&summary_grid);
    let timestamp_grid = gtk::Grid::new();
    timestamp_grid.set_column_spacing(8);
    let format_time = |timestamp: Option<std::time::SystemTime>| {
        timestamp
            .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|age| gtk::glib::DateTime::from_unix_local(age.as_secs() as i64).ok())
            .and_then(|date| date.format("%x %H:%M").ok())
            .map(|value| value.to_string())
            .unwrap_or_else(|| "Unknown".into())
    };
    if let Some(meta) = target_metadata.as_ref() {
        let now = std::time::SystemTime::now();
        for (column, label, timestamp) in [
            (0, "Created", meta.created().ok()),
            (1, "Modified", meta.modified().ok()),
            (2, "Opened", meta.accessed().ok()),
        ] {
            let absolute = timestamp.map(|value| format_time(Some(value)))
                .unwrap_or_else(|| "Unknown".into());
            let relative = timestamp.map(|value| format_relative_time(value, now))
                .unwrap_or_else(|| "time unavailable".into());
            timestamp_grid.attach(
                &make_stat_tile(&format!("{label} · {relative}"), &absolute),
                column, 0, 1, 1
            );
        }
    }
    overview_page.append(&timestamp_grid);
    let location_card = gtk::Box::new(gtk::Orientation::Vertical, 5);
    location_card.add_css_class("card");
    location_card.set_margin_top(6);
    location_card.set_margin_bottom(6);
    location_card.set_margin_start(10);
    location_card.set_margin_end(10);
    let location_title = gtk::Label::new(Some("Location"));
    location_title.set_xalign(0.0);
    location_title.add_css_class("dim-label");
    location_card.append(&location_title);
    let location_value = gtk::Label::new(Some(&path.parent().unwrap_or(Path::new("/")).display().to_string()));
    location_value.set_xalign(0.0);
    location_value.set_selectable(true);
    location_value.set_wrap(true);
    location_card.append(&location_value);
    if is_symlink {
        if let Ok(target) = std::fs::read_link(path) {
            let target_value = gtk::Label::new(Some(&format!("→ {}", target.display())));
            target_value.set_xalign(0.0);
            target_value.set_wrap(true);
            target_value.add_css_class("dim-label");
            location_card.append(&target_value);
        }
    }
    overview_page.append(&location_card);
    let overview_size_result = gtk::Label::new(Some(if is_real_dir { "Calculating folder size…" } else { "" }));
    overview_size_result.set_xalign(0.0);
    overview_size_result.set_wrap(true);
    overview_page.append(&overview_size_result);
    let overview_note = gtk::Label::new(Some("Use the tabs to inspect detailed metadata, permissions, application handling, checksums, and storage."));
    overview_note.set_xalign(0.0);
    overview_note.set_wrap(true);
    overview_note.add_css_class("dim-label");
    overview_page.append(&overview_note);
    let icon_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let change_icon_button = gtk::Button::with_label("Change Icon…");
    let reset_icon_button = gtk::Button::with_label("Reset Icon");
    let can_change_icon = !path.to_string_lossy().starts_with("archive://") && (is_file || is_dir);
    change_icon_button.set_visible(can_change_icon);
    reset_icon_button.set_visible(can_change_icon && custom_icon_value.is_some());
    icon_actions.append(&change_icon_button);
    icon_actions.append(&reset_icon_button);
    overview_page.append(&icon_actions);
    if path == Path::new("/") {
        let computer_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let choose_computer_icon = gtk::Button::with_label("Choose Computer Icon…");
        let choose_computer_glyph = gtk::Button::with_label("Choose Phosphor Glyph…");
        let reset_computer_icon = gtk::Button::with_label("Reset Computer Icon");
        reset_computer_icon.set_visible(load_computer_icon().is_some());
        computer_actions.append(&choose_computer_icon);
        computer_actions.append(&choose_computer_glyph);
        computer_actions.append(&reset_computer_icon);
        {
            let parent = parent.clone(); let nav = nav.clone(); let list = list.clone();
            let location = location.clone(); let status = status.clone(); let reset = reset_computer_icon.clone();
            choose_computer_glyph.connect_clicked(move |_| {
                let chooser = gtk::Dialog::builder().title("Choose Phosphor Computer Icon")
                    .transient_for(&parent).modal(true).default_width(460).default_height(600).build();
                chooser.add_button("Close", gtk::ResponseType::Close);
                let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
                panel.set_margin_top(12); panel.set_margin_bottom(12); panel.set_margin_start(12); panel.set_margin_end(12);
                let search = gtk::SearchEntry::new(); search.set_placeholder_text(Some("Search Phosphor glyphs"));
                let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let weight = gtk::DropDown::from_strings(&["Regular", "Bold", "Fill", "Duotone", "Light", "Thin"]);
                weight.set_hexpand(true);
                let color = gtk::Entry::builder().text("#5e5ce6").placeholder_text("#RRGGBB").width_chars(9).build();
                controls.append(&weight); controls.append(&color);
                let rows = gtk::ListBox::new(); rows.set_selection_mode(gtk::SelectionMode::None);
                let mut names: Vec<String> = phosphor::glyphs().keys().cloned().collect(); names.sort();
                for name in names {
                    let Some(glyph) = phosphor::codepoint(&name) else { continue };
                    let row = gtk::ListBoxRow::new(); row.set_widget_name(&name);
                    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                    line.set_margin_top(4); line.set_margin_bottom(4); line.set_margin_start(8); line.set_margin_end(8);
                    let sample = gtk::Label::new(None);
                    sample.set_markup(&format!("<span font_family=\\\"Phosphor\\\" size=\\\"{}\\\">{glyph}</span>", 20 * gtk::pango::SCALE));
                    sample.set_width_request(36);
                    let label = gtk::Label::new(Some(&name)); label.set_xalign(0.0); label.set_hexpand(true);
                    line.append(&sample); line.append(&label); row.set_child(Some(&line)); rows.append(&row);
                }
                let filtered = rows.clone();
                search.connect_search_changed(move |entry| {
                    let query = entry.text().to_ascii_lowercase();
                    let mut child = filtered.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
                            row.set_visible(query.is_empty() || row.widget_name().to_ascii_lowercase().contains(&query));
                        }
                    }
                });
                panel.append(&search); panel.append(&controls);
                panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                panel.append(&gtk::ScrolledWindow::builder().vexpand(true).child(&rows).build());
                chooser.content_area().append(&panel);
                let nav = nav.clone(); let list = list.clone(); let location = location.clone(); let status = status.clone(); let reset = reset.clone();
                let done = chooser.clone();
                rows.connect_row_activated(move |_, row| {
                    let selected_weight = match weight.selected() { 1 => "bold", 2 => "fill", 3 => "duotone", 4 => "light", 5 => "thin", _ => "regular" };
                    let selected_color = color.text().to_string();
                    match set_computer_phosphor_icon(&row.widget_name(), selected_weight, &selected_color) {
                        Ok(()) => {
                            reset.set_visible(true);
                            let current = nav.borrow().current.clone();
                            populate_files(&list, &current, &nav, &location, &status);
                            status.set_text("Computer Phosphor icon updated");
                            done.close();
                        }
                        Err(error) => status.set_text(&format!("Could not set computer glyph: {error}")),
                    }
                });
                chooser.connect_response(|dialog, _| dialog.close());
                chooser.present();
            });
        }
        overview_page.append(&computer_actions);
        {
            let parent = parent.clone();
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status.clone();
            let reset = reset_computer_icon.clone();
            choose_computer_icon.connect_clicked(move |_| {
                let Some(display) = gtk::gdk::Display::default() else {
                    status.set_text("No display is available for icon selection");
                    return;
                };
                let theme = gtk::IconTheme::for_display(&display);
                let mut names: Vec<String> = theme.icon_names().into_iter().map(|name| name.to_string()).collect();
                names.sort(); names.dedup();
                let chooser = gtk::Dialog::builder().title("Choose Computer Icon")
                    .transient_for(&parent).modal(true).default_width(440).default_height(560).build();
                chooser.add_button("Close", gtk::ResponseType::Close);
                let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
                panel.set_margin_top(12); panel.set_margin_bottom(12);
                panel.set_margin_start(12); panel.set_margin_end(12);
                let search = gtk::SearchEntry::new();
                search.set_placeholder_text(Some("Search icons"));
                let rows = gtk::ListBox::new();
                rows.set_selection_mode(gtk::SelectionMode::None);
                for name in names {
                    let row = gtk::ListBoxRow::new(); row.set_widget_name(&name);
                    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                    line.set_margin_top(5); line.set_margin_bottom(5);
                    line.set_margin_start(8); line.set_margin_end(8);
                    let image = gtk::Image::from_icon_name(&name); image.set_pixel_size(24);
                    let label = gtk::Label::new(Some(&name)); label.set_xalign(0.0); label.set_hexpand(true);
                    line.append(&image); line.append(&label); row.set_child(Some(&line)); rows.append(&row);
                }
                let filtered = rows.clone();
                search.connect_search_changed(move |entry| {
                    let query = entry.text().to_ascii_lowercase();
                    let mut child = filtered.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
                            row.set_visible(query.is_empty() || row.widget_name().to_ascii_lowercase().contains(&query));
                        }
                    }
                });
                let scroll = gtk::ScrolledWindow::builder().vexpand(true).child(&rows).build();
                panel.append(&search); panel.append(&scroll); chooser.content_area().append(&panel);
                let nav = nav.clone(); let list = list.clone(); let location = location.clone();
                let status = status.clone(); let reset = reset.clone(); let done = chooser.clone();
                rows.connect_row_activated(move |_, row| {
                    let name = row.widget_name().to_string();
                    match set_computer_icon(&name) {
                        Ok(()) => {
                            reset.set_visible(true);
                            let current = nav.borrow().current.clone();
                            populate_files(&list, &current, &nav, &location, &status);
                            status.set_text("Computer icon updated");
                            done.close();
                        }
                        Err(error) => status.set_text(&format!("Could not set computer icon: {error}")),
                    }
                });
                chooser.connect_response(|dialog, _| dialog.close());
                chooser.present();
            });
        }
        {
            let nav = nav.clone(); let list = list.clone(); let location = location.clone();
            let status = status.clone(); let reset = reset_computer_icon.clone();
            reset_computer_icon.connect_clicked(move |_| {
                match clear_computer_icon() {
                    Ok(()) => {
                        reset.set_visible(false);
                        let current = nav.borrow().current.clone();
                        populate_files(&list, &current, &nav, &location, &status);
                        status.set_text("Computer icon reset");
                    }
                    Err(error) => status.set_text(&format!("Could not reset computer icon: {error}")),
                }
            });
        }
    }
    {
        let parent = parent.clone();
        let path = path.to_path_buf();
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        let preview = icon_preview.clone();
        let note = icon_note.clone();
        let reset_for_chooser = reset_icon_button.clone();
        change_icon_button.connect_clicked(move |_| {
            let chooser = gtk::FileChooserNative::builder()
                .title("Choose Custom Icon")
                .transient_for(&parent)
                .modal(true)
                .action(gtk::FileChooserAction::Open)
                .accept_label("Choose")
                .cancel_label("Cancel")
                .build();
            let filter = gtk::FileFilter::new();
            filter.set_name(Some("Supported icon images"));
            for mime in ["image/png", "image/jpeg", "image/webp", "image/svg+xml", "image/x-icon"] {
                filter.add_mime_type(mime);
            }
            chooser.add_filter(&filter);
            let path = path.clone();
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status.clone();
            let preview = preview.clone();
            let note = note.clone();
            let reset = reset_for_chooser.clone();
            chooser.connect_response(move |chooser, response| {
                if response == gtk::ResponseType::Accept {
                    if let Some(source) = chooser.file().and_then(|file| file.path()) {
                        match set_custom_icon_for_path(&path, &source) {
                            Ok(()) => {
                                if let Some(icon) = load_custom_icon_map().get(&path.to_string_lossy().into_owned()) {
                                    if let Some(name) = icon.strip_prefix("theme:") {
                                        preview.set_icon_name(Some(name));
                                        note.set_text("Theme icon");
                                    } else {
                                        preview.set_from_file(Some(icon));
                                        note.set_text("Custom image icon");
                                    }
                                    reset.set_visible(true);
                                }
                                let current = nav.borrow().current.clone();
                                populate_files(&list, &current, &nav, &location, &status);
                                status.set_text("Custom icon updated");
                            }
                            Err(error) => status.set_text(&format!("Could not set custom icon: {error}")),
                        }
                    }
                }
                chooser.hide();
            });
            chooser.show();
        });
    }
    let theme_icon_button = gtk::Button::with_label("Choose Theme Icon…");
    theme_icon_button.set_visible(can_change_icon);
    icon_actions.append(&theme_icon_button);
    {
        let parent = parent.clone();
        let path = path.to_path_buf();
        let preview = icon_preview.clone();
        let note = icon_note.clone();
        let reset = reset_icon_button.clone();
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        theme_icon_button.connect_clicked(move |_| {
            let Some(display) = gtk::gdk::Display::default() else {
                status.set_text("No display is available for icon selection");
                return;
            };
            let theme = gtk::IconTheme::for_display(&display);
            let mut names: Vec<String> = theme.icon_names().into_iter().map(|name| name.to_string()).collect();
            names.sort();
            names.dedup();
            let chooser = gtk::Dialog::builder()
                .title("Choose Theme Icon")
                .transient_for(&parent)
                .modal(true)
                .default_width(440)
                .default_height(560)
                .build();
            chooser.add_button("Close", gtk::ResponseType::Close);
            let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
            panel.set_margin_top(12);
            panel.set_margin_bottom(12);
            panel.set_margin_start(12);
            panel.set_margin_end(12);
            let search = gtk::SearchEntry::new();
            search.set_placeholder_text(Some("Search icons"));
            let rows = gtk::ListBox::new();
            rows.set_selection_mode(gtk::SelectionMode::None);
            for name in names {
                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&name);
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                line.set_margin_top(5);
                line.set_margin_bottom(5);
                line.set_margin_start(8);
                line.set_margin_end(8);
                let image = gtk::Image::from_icon_name(&name);
                image.set_pixel_size(24);
                let label = gtk::Label::new(Some(&name));
                label.set_xalign(0.0);
                label.set_hexpand(true);
                line.append(&image);
                line.append(&label);
                row.set_child(Some(&line));
                rows.append(&row);
            }
            let filter_rows = rows.clone();
            search.connect_search_changed(move |search| {
                let query = search.text().to_ascii_lowercase();
                let mut child = filter_rows.first_child();
                while let Some(widget) = child {
                    child = widget.next_sibling();
                    if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
                        row.set_visible(query.is_empty() || row.widget_name().to_ascii_lowercase().contains(&query));
                    }
                }
            });
            let scroll = gtk::ScrolledWindow::builder()
                .vexpand(true)
                .child(&rows)
                .build();
            panel.append(&search);
            panel.append(&scroll);
            chooser.content_area().append(&panel);
            let path = path.clone();
            let preview = preview.clone();
            let note = note.clone();
            let reset = reset.clone();
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status.clone();
            let chooser_for_rows = chooser.clone();
            rows.connect_row_activated(move |_, row| {
                let name = row.widget_name().to_string();
                match set_theme_icon_for_path(&path, &name) {
                    Ok(()) => {
                        preview.set_icon_name(Some(&name));
                        note.set_text("Theme icon");
                        reset.set_visible(true);
                        let current = nav.borrow().current.clone();
                        populate_files(&list, &current, &nav, &location, &status);
                        status.set_text("Theme icon updated");
                        chooser_for_rows.close();
                    }
                    Err(error) => status.set_text(&format!("Could not set theme icon: {error}")),
                }
            });
            chooser.connect_response(|dialog, _| dialog.close());
            chooser.present();
        });
    }
    let phosphor_button = gtk::Button::with_label("Choose Phosphor Glyph…");
    phosphor_button.set_visible(can_change_icon);
    icon_actions.append(&phosphor_button);
    {
        let parent = parent.clone();
        let path = path.to_path_buf();
        let note = icon_note.clone();
        let reset = reset_icon_button.clone();
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        phosphor_button.connect_clicked(move |_| {
            let chooser = gtk::Dialog::builder()
                .title("Choose Phosphor Glyph")
                .transient_for(&parent)
                .modal(true)
                .default_width(480)
                .default_height(620)
                .build();
            chooser.add_button("Close", gtk::ResponseType::Close);
            let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
            panel.set_margin_top(12); panel.set_margin_bottom(12);
            panel.set_margin_start(12); panel.set_margin_end(12);
            let search = gtk::SearchEntry::new();
            search.set_placeholder_text(Some("Search 1,500+ Phosphor icons"));
            let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let weight = gtk::DropDown::from_strings(&["Regular", "Bold", "Fill", "Duotone", "Light", "Thin"]);
            weight.set_hexpand(true);
            let color = gtk::Entry::builder().text("#5e5ce6").placeholder_text("#RRGGBB").width_chars(9).build();
            controls.append(&weight); controls.append(&color);
            let rows = gtk::ListBox::new();
            rows.set_selection_mode(gtk::SelectionMode::None);
            let mut names: Vec<String> = phosphor::glyphs().keys().cloned().collect();
            names.sort();
            for name in names {
                let Some(glyph) = phosphor::codepoint(&name) else { continue };
                let row = gtk::ListBoxRow::new();
                row.set_widget_name(&name);
                let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                line.set_margin_top(4); line.set_margin_bottom(4);
                line.set_margin_start(8); line.set_margin_end(8);
                let sample = gtk::Label::new(None);
                sample.set_markup(&format!("<span font_family=\\\"Phosphor\\\" size=\\\"{}\\\">{glyph}</span>", 20 * gtk::pango::SCALE));
                sample.set_width_request(36);
                sample.set_tooltip_text(Some("Phosphor glyph preview"));
                let label = gtk::Label::new(Some(&name));
                label.set_xalign(0.0); label.set_hexpand(true);
                line.append(&sample); line.append(&label);
                row.set_child(Some(&line)); rows.append(&row);
            }
            let filter_rows = rows.clone();
            search.connect_search_changed(move |entry| {
                let query = entry.text().to_ascii_lowercase();
                let mut child = filter_rows.first_child();
                while let Some(widget) = child {
                    child = widget.next_sibling();
                    if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
                        row.set_visible(query.is_empty() || row.widget_name().to_ascii_lowercase().contains(&query));
                    }
                }
            });
            panel.append(&search); panel.append(&controls);
            panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let scroll = gtk::ScrolledWindow::builder().vexpand(true).child(&rows).build();
            panel.append(&scroll);
            chooser.content_area().append(&panel);
            let path = path.clone(); let note = note.clone(); let reset = reset.clone();
            let nav = nav.clone(); let list = list.clone(); let location = location.clone(); let status = status.clone();
            let chooser_done = chooser.clone();
            rows.connect_row_activated(move |_, row| {
                let name = row.widget_name().to_string();
                let selected_weight = match weight.selected() {
                    1 => "bold", 2 => "fill", 3 => "duotone", 4 => "light", 5 => "thin", _ => "regular",
                };
                let selected_color = color.text().to_string();
                match set_phosphor_icon_for_path(&path, &name, selected_weight, &selected_color) {
                    Ok(()) => {
                        note.set_text(&format!("Phosphor · {selected_weight} · {selected_color} · {name}"));
                        reset.set_visible(true);
                        let current = nav.borrow().current.clone();
                        populate_files(&list, &current, &nav, &location, &status);
                        status.set_text("Phosphor glyph icon updated");
                        chooser_done.close();
                    }
                    Err(error) => status.set_text(&format!("Could not set Phosphor glyph: {error}")),
                }
            });
            chooser.connect_response(|dialog, _| dialog.close());
            chooser.present();
        });
    }
    {
        let path = path.to_path_buf();
        let preview = icon_preview.clone();
        let note = icon_note.clone();
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        let reset_button = reset_icon_button.clone();
        reset_icon_button.connect_clicked(move |_| {
            match clear_custom_icon_for_path(&path) {
                Ok(()) => {
                    preview.set_icon_name(Some(if is_dir { "folder-symbolic" } else { "text-x-generic-symbolic" }));
                    note.set_text("System icon");
                    reset_button.set_visible(false);
                    let current = nav.borrow().current.clone();
                    populate_files(&list, &current, &nav, &location, &status);
                    status.set_text("Custom icon reset");
                }
                Err(error) => status.set_text(&format!("Could not reset custom icon: {error}")),
            }
        });
    }
    if let Some(type_key) = file_type_icon_key(&path, is_dir) {
        let type_icon_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let choose_type_icon = gtk::Button::with_label("Set Default Icon for This Type…");
        let choose_type_glyph = gtk::Button::with_label("Set Phosphor Glyph…");
        let reset_type_icon = gtk::Button::with_label("Reset Type Icon");
        let existing_type_icon = load_file_type_icon_map().get(&type_key).cloned();
        reset_type_icon.set_visible(existing_type_icon.is_some());
        type_icon_actions.append(&choose_type_icon);
        type_icon_actions.append(&choose_type_glyph);
        type_icon_actions.append(&reset_type_icon);
        {
            let parent = parent.clone();
            let key = type_key.clone();
            let nav = nav.clone(); let list = list.clone(); let location = location.clone(); let status = status.clone();
            choose_type_glyph.connect_clicked(move |_| {
                let chooser = gtk::Dialog::builder().title(format!("Phosphor Default · {key}"))
                    .transient_for(&parent).modal(true).default_width(460).default_height(600).build();
                chooser.add_button("Close", gtk::ResponseType::Close);
                let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
                panel.set_margin_top(12); panel.set_margin_bottom(12); panel.set_margin_start(12); panel.set_margin_end(12);
                let search = gtk::SearchEntry::new();
                search.set_placeholder_text(Some("Search Phosphor glyphs"));
                let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let weight = gtk::DropDown::from_strings(&["Regular", "Bold", "Fill", "Duotone", "Light", "Thin"]);
                weight.set_hexpand(true);
                let color = gtk::Entry::builder().text("#5e5ce6").placeholder_text("#RRGGBB").width_chars(9).build();
                controls.append(&weight); controls.append(&color);
                let rows = gtk::ListBox::new();
                rows.set_selection_mode(gtk::SelectionMode::None);
                let mut names: Vec<String> = phosphor::glyphs().keys().cloned().collect();
                names.sort();
                for name in names {
                    let Some(glyph) = phosphor::codepoint(&name) else { continue };
                    let row = gtk::ListBoxRow::new(); row.set_widget_name(&name);
                    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                    line.set_margin_top(4); line.set_margin_bottom(4); line.set_margin_start(8); line.set_margin_end(8);
                    let sample = gtk::Label::new(None);
                    sample.set_markup(&format!("<span font_family=\\\"Phosphor\\\" size=\\\"{}\\\">{glyph}</span>", 20 * gtk::pango::SCALE));
                    sample.set_width_request(36);
                    let label = gtk::Label::new(Some(&name)); label.set_xalign(0.0); label.set_hexpand(true);
                    line.append(&sample); line.append(&label); row.set_child(Some(&line)); rows.append(&row);
                }
                let filtered = rows.clone();
                search.connect_search_changed(move |entry| {
                    let query = entry.text().to_ascii_lowercase();
                    let mut child = filtered.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
                            row.set_visible(query.is_empty() || row.widget_name().to_ascii_lowercase().contains(&query));
                        }
                    }
                });
                panel.append(&search); panel.append(&controls);
                panel.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                panel.append(&gtk::ScrolledWindow::builder().vexpand(true).child(&rows).build());
                chooser.content_area().append(&panel);
                let key = key.clone(); let nav = nav.clone(); let list = list.clone(); let location = location.clone(); let status = status.clone();
                let done = chooser.clone();
                rows.connect_row_activated(move |_, row| {
                    let selected_weight = match weight.selected() { 1 => "bold", 2 => "fill", 3 => "duotone", 4 => "light", 5 => "thin", _ => "regular" };
                    let selected_color = color.text().to_string();
                    match set_file_type_phosphor_icon(&key, &row.widget_name(), selected_weight, &selected_color) {
                        Ok(()) => {
                            let current = nav.borrow().current.clone();
                            populate_files(&list, &current, &nav, &location, &status);
                            status.set_text(&format!("Default {key} Phosphor glyph updated"));
                            done.close();
                        }
                        Err(error) => status.set_text(&format!("Could not set Phosphor type icon: {error}")),
                    }
                });
                chooser.connect_response(|dialog, _| dialog.close());
                chooser.present();
            });
        }
        overview_page.append(&type_icon_actions);
        {
            let parent = parent.clone();
            let key = type_key.clone();
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status.clone();
            choose_type_icon.connect_clicked(move |_| {
                let Some(display) = gtk::gdk::Display::default() else {
                    status.set_text("No display is available for icon selection");
                    return;
                };
                let theme = gtk::IconTheme::for_display(&display);
                let mut names: Vec<String> = theme.icon_names().into_iter().map(|name| name.to_string()).collect();
                names.sort();
                names.dedup();
                let chooser = gtk::Dialog::builder().title(format!("Default Icon · {key}"))
                    .transient_for(&parent).modal(true).default_width(440).default_height(560).build();
                chooser.add_button("Close", gtk::ResponseType::Close);
                let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
                panel.set_margin_top(12); panel.set_margin_bottom(12);
                panel.set_margin_start(12); panel.set_margin_end(12);
                let search = gtk::SearchEntry::new();
                search.set_placeholder_text(Some("Search icons"));
                let rows = gtk::ListBox::new();
                rows.set_selection_mode(gtk::SelectionMode::None);
                for name in names {
                    let row = gtk::ListBoxRow::new();
                    row.set_widget_name(&name);
                    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                    line.set_margin_top(5); line.set_margin_bottom(5);
                    line.set_margin_start(8); line.set_margin_end(8);
                    let image = gtk::Image::from_icon_name(&name);
                    image.set_pixel_size(24);
                    let label = gtk::Label::new(Some(&name));
                    label.set_xalign(0.0); label.set_hexpand(true);
                    line.append(&image); line.append(&label);
                    row.set_child(Some(&line)); rows.append(&row);
                }
                let filtered = rows.clone();
                search.connect_search_changed(move |entry| {
                    let query = entry.text().to_ascii_lowercase();
                    let mut child = filtered.first_child();
                    while let Some(widget) = child {
                        child = widget.next_sibling();
                        if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>() {
                            row.set_visible(query.is_empty() || row.widget_name().to_ascii_lowercase().contains(&query));
                        }
                    }
                });
                let scroll = gtk::ScrolledWindow::builder().vexpand(true).child(&rows).build();
                panel.append(&search); panel.append(&scroll); chooser.content_area().append(&panel);
                let nav = nav.clone(); let list = list.clone(); let location = location.clone();
                let status = status.clone(); let key_for_rows = key.clone();
                let chooser_done = chooser.clone();
                rows.connect_row_activated(move |_, row| {
                    let name = row.widget_name().to_string();
                    match set_file_type_icon(&key_for_rows, &name) {
                        Ok(()) => {
                            let current = nav.borrow().current.clone();
                            populate_files(&list, &current, &nav, &location, &status);
                            status.set_text(&format!("Default {key_for_rows} icon updated"));
                            chooser_done.close();
                        }
                        Err(error) => status.set_text(&format!("Could not set type icon: {error}")),
                    }
                });
                chooser.connect_response(|dialog, _| dialog.close());
                chooser.present();
            });
        }
        {
            let key = type_key.clone();
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status.clone();
            reset_type_icon.connect_clicked(move |_| {
                match clear_file_type_icon(&key) {
                    Ok(()) => {
                        let current = nav.borrow().current.clone();
                        populate_files(&list, &current, &nav, &location, &status);
                        status.set_text(&format!("Default {key} icon reset"));
                    }
                    Err(error) => status.set_text(&format!("Could not reset type icon: {error}")),
                }
            });
        }
    }
    let show_in_folder_button = gtk::Button::with_label("Show in Folder");
    show_in_folder_button.set_visible(!path.to_string_lossy().starts_with("archive://") && path.parent().is_some());
    location_card.append(&show_in_folder_button);
    {
        let path = path.to_path_buf();
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        let properties_dialog = dialog.clone();
        show_in_folder_button.connect_clicked(move |_| {
            properties_dialog.close();
            if let Some(parent) = path.parent() {
                let parent = parent.to_path_buf();
                navigate(&nav, &parent, true);
                nav.borrow_mut().view.select(&path);
                location.set_text(&parent.to_string_lossy());
                populate_files(&list, &parent, &nav, &location, &status);
            }
        });
    }
    let rename_button = gtk::Button::with_label("Rename…");
    rename_button.set_visible(!path.to_string_lossy().starts_with("archive://") && (is_file || is_dir));
    overview_page.append(&rename_button);
    {
        let path = path.to_path_buf();
        let parent = parent.clone();
        let nav = nav.clone();
        let list = list.clone();
        let location = location.clone();
        let status = status.clone();
        let properties_dialog = dialog.clone();
        rename_button.connect_clicked(move |_| {
            properties_dialog.close();
            show_rename_dialog(&parent, &path, &nav, &list, &location, &status);
        });
    }
    let details_content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let details = gtk::Label::new(Some("Reading file information…"));
    details.set_xalign(0.0);
    details.set_selectable(true);
    details.set_wrap(true);
    details.set_valign(gtk::Align::Start);
    let details_groups = gtk::Box::new(gtk::Orientation::Vertical, 12);
    details_content.append(&details);
    details_content.append(&details_groups);
    details_page.append(&details_content);
    let open_with_button = gtk::Button::with_label("Open With…");
    let open_with_status = gtk::Label::new(None);
    open_with_status.set_xalign(0.0);
    open_with_status.set_wrap(true);
    open_with_status.add_css_class("dim-label");
    let is_openable = is_file || is_dir;
    open_with_button.set_visible(is_openable);
    let open_with_heading = gtk::Label::new(Some("Default application for this file type"));
    open_with_heading.set_xalign(0.0);
    open_with_heading.add_css_class("heading");
    open_with_page.append(&open_with_heading);
    let (content_type, _) = gtk::gio::content_type_guess(Some(path), None);
    let default_app_id = gtk::gio::AppInfo::default_for_type(&content_type, false)
        .and_then(|app| app.id().map(|id| id.to_string()));
    let app_list = gtk::ListBox::new();
    app_list.add_css_class("boxed-list");
    app_list.set_selection_mode(gtk::SelectionMode::None);
    let mut first_app_check: Option<gtk::CheckButton> = None;
    for app in gtk::gio::AppInfo::all_for_type(&content_type) {
        let check = gtk::CheckButton::with_label(&app.display_name());
        if let Some(group) = first_app_check.as_ref() {
            check.set_group(Some(group));
        } else {
            first_app_check = Some(check.clone());
        }
        check.set_active(app.id().as_deref() == default_app_id.as_deref());
        let row = gtk::ListBoxRow::new();
        row.set_child(Some(&check));
        app_list.append(&row);
        let app = app.clone();
        let content_type = content_type.clone();
        let status = open_with_status.clone();
        check.connect_toggled(move |check| {
            if check.is_active() {
                match app.set_as_default_for_type(&content_type) {
                    Ok(()) => status.set_text(&format!("{} is now the default application.", app.display_name())),
                    Err(error) => status.set_text(&format!("Could not set default application: {error}")),
                }
            }
        });
    }
    if app_list.first_child().is_none() {
        let empty = gtk::Label::new(Some("No installed application declares support for this file type."));
        empty.set_xalign(0.0);
        empty.set_wrap(true);
        empty.add_css_class("dim-label");
        open_with_page.append(&empty);
    } else {
        let app_scroll = gtk::ScrolledWindow::builder()
            .min_content_height(180)
            .vexpand(true)
            .child(&app_list)
            .build();
        open_with_page.append(&app_scroll);
    }
    open_with_page.append(&open_with_button);
    open_with_page.append(&open_with_status);
    {
        let parent = parent.clone();
        let path = path.to_path_buf();
        let status = open_with_status.clone();
        open_with_button.connect_clicked(move |_| {
            show_open_with_dialog(&parent, &[path.clone()], &status);
        });
    }
    let folder_size_button = gtk::Button::with_label("Calculate Folder Size");
    let checksum_button = gtk::Button::with_label("Calculate MD5 and SHA-256");
    folder_size_button.set_visible(is_real_dir);
    checksum_button.set_visible(is_file);
    storage_page.append(&folder_size_button);
    let folder_size_result = gtk::Label::new(None);
    folder_size_result.set_xalign(0.0);
    folder_size_result.set_wrap(true);
    storage_page.append(&folder_size_result);

    let breakdown_button = gtk::Button::with_label("Analyze Disk Usage");
    breakdown_button.set_visible(is_real_dir);
    storage_page.append(&breakdown_button);
    let breakdown_cancel = gtk::Button::with_label("Cancel Analysis");
    breakdown_cancel.set_visible(false);
    storage_page.append(&breakdown_cancel);
    let breakdown_status = gtk::Label::new(Some("Analyze this folder to explore allocated disk usage."));
    breakdown_status.set_xalign(0.0);
    breakdown_status.set_wrap(true);
    storage_page.append(&breakdown_status);

    let breakdown_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    storage_page.append(&breakdown_box);
    let metrics = gtk::Label::new(None);
    metrics.set_xalign(0.0);
    metrics.set_wrap(true);
    metrics.set_selectable(true);
    metrics.set_visible(false);
    breakdown_box.append(&metrics);
    let breadcrumbs_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    breadcrumbs_box.set_homogeneous(false);
    breakdown_box.append(&breadcrumbs_box);
    let sunburst = gtk::DrawingArea::new();
    sunburst.set_content_width(320);
    sunburst.set_content_height(320);
    sunburst.set_halign(gtk::Align::Center);
    sunburst.set_hexpand(true);
    sunburst.set_visible(false);
    breakdown_box.append(&sunburst);
    let entries_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    breakdown_box.append(&entries_box);

    let disk_tree: Rc<RefCell<Option<Rc<disk_usage::DiskUsageTree>>>> = Rc::new(RefCell::new(None));
    let focus_data: Rc<RefCell<Option<disk_usage::Focus>>> = Rc::new(RefCell::new(None));
    let selected_ring: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
    let scan_cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let data = focus_data.clone();
        let selected = selected_ring.clone();
        sunburst.set_draw_func(move |_, cr, width, height| {
            let Some(focus) = data.borrow().as_ref().cloned() else { return; };
            let total = focus.allocated;
            if total == 0 { return; }
            let cx = width as f64 / 2.0;
            let cy = height as f64 / 2.0;
            let outer = (width.min(height) as f64 / 2.0 - 4.0).max(24.0);
            let inner = outer * 0.41;
            let ring_span = (outer - inner) / 3.0;
            let palette = [
                (0.25,0.52,0.88),(0.28,0.68,0.56),(0.91,0.57,0.25),
                (0.65,0.48,0.83),(0.83,0.39,0.48),(0.42,0.67,0.79),
                (0.75,0.68,0.30),(0.35,0.70,0.72)
            ];
            cr.arc(cx,cy,outer,0.0,std::f64::consts::TAU);
            cr.set_source_rgb(0.18,0.19,0.21);
            let _ = cr.fill();
            for (index, ring) in focus.rings.iter().enumerate() {
                let r0 = inner + ring.depth as f64 * ring_span + 1.5;
                let r1 = inner + (ring.depth + 1) as f64 * ring_span - 1.5;
                if r1 <= r0 || ring.end <= ring.start { continue; }
                let a0 = -std::f64::consts::FRAC_PI_2 + ring.start * std::f64::consts::TAU;
                let a1 = -std::f64::consts::FRAC_PI_2 + ring.end * std::f64::consts::TAU;
                let (mut r,mut g,mut b) = if ring.color_slot == usize::MAX {
                    (0.42,0.43,0.45)
                } else { palette[ring.color_slot % palette.len()] };
                if ring.depth == 1 { r*=0.88; g*=0.88; b*=0.88; }
                if ring.depth == 2 { r*=0.75; g*=0.75; b*=0.75; }
                if selected.get() == Some(index) { r=(r+1.0)*0.5; g=(g+1.0)*0.5; b=(b+1.0)*0.5; }
                cr.new_path();
                cr.arc(cx,cy,r1,a0,a1);
                cr.line_to(cx+r0*a1.cos(),cy+r0*a1.sin());
                cr.arc_negative(cx,cy,r0,a1,a0);
                cr.close_path();
                cr.set_source_rgb(r,g,b);
                let _ = cr.fill_preserve();
                cr.set_source_rgb(0.12,0.13,0.15);
                let _ = cr.stroke();
            }
            cr.arc(cx,cy,inner*0.88,0.0,std::f64::consts::TAU);
            cr.set_source_rgb(0.14,0.15,0.17);
            let _ = cr.fill();
            let label = format_size(total);
            cr.set_source_rgb(0.95,0.95,0.95);
            cr.select_font_face("Sans",gtk::cairo::FontSlant::Normal,gtk::cairo::FontWeight::Bold);
            cr.set_font_size(14.0);
            if let Ok(ext) = cr.text_extents(&label) {
                cr.move_to(cx-ext.width()/2.0,cy+ext.height()/2.0);
                let _ = cr.show_text(&label);
            }
        });
    }
    {
        let data = focus_data.clone();
        let selected = selected_ring.clone();
        let chart = sunburst.clone();
        let tree = disk_tree.clone();
        let crumbs = breadcrumbs_box.clone();
        let metrics = metrics.clone();
        let entries = entries_box.clone();
        let status = breakdown_status.clone();
        let click = gtk::GestureClick::new();
        click.connect_pressed(move |_,_,x,y| {
            let Some(focus) = data.borrow().as_ref().cloned() else { return; };
            let Some(index) = disk_usage_ring_at(&focus.rings,x,y,chart.width() as f64,chart.height() as f64) else { return; };
            selected.set(Some(index));
            if let Some(ring) = focus.rings.get(index) {
                if ring.is_dir {
                    if let Some(node_id) = ring.node_id {
                        if let Some(tree) = tree.borrow().as_ref().cloned() {
                            render_disk_usage_focus(tree,node_id,&crumbs,&metrics,&entries,&data,&selected,&chart,&status);
                        }
                    }
                } else {
                    status.set_text(&format!("{} · {} allocated",ring.name,format_size(ring.allocated)));
                    chart.queue_draw();
                }
            }
        });
        sunburst.add_controller(click);
    }
    {
        let path = path.to_path_buf();
        let status = breakdown_status.clone();
        let button = breakdown_button.clone();
        let cancel_button = breakdown_cancel.clone();
        let tree_state = disk_tree.clone();
        let data = focus_data.clone();
        let selected = selected_ring.clone();
        let chart = sunburst.clone();
        let crumbs = breadcrumbs_box.clone();
        let metrics = metrics.clone();
        let entries = entries_box.clone();
        let cancel_flag = scan_cancelled.clone();
        breakdown_button.connect_clicked(move |_| {
            button.set_sensitive(false);
            cancel_button.set_visible(true);
            status.set_text("Scanning folder hierarchy and allocated blocks…");
            metrics.set_visible(false);
            chart.set_visible(false);
            while let Some(child) = entries.first_child() { entries.remove(&child); }
            while let Some(child) = crumbs.first_child() { crumbs.remove(&child); }
            *tree_state.borrow_mut() = None;
            *data.borrow_mut() = None;
            cancel_flag.store(false,std::sync::atomic::Ordering::Relaxed);
            let (sender,receiver) = std::sync::mpsc::channel();
            let path = path.clone();
            let worker_cancel = cancel_flag.clone();
            let visited = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let directories_scanned = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let worker_visited = visited.clone();
            let worker_directories = directories_scanned.clone();
            std::thread::spawn(move || {
                let result = disk_usage::DiskUsageTree::scan_with_progress(
                    &path,
                    &|| worker_cancel.load(std::sync::atomic::Ordering::Relaxed),
                    &mut |entries, directories| {
                        worker_visited.store(entries,std::sync::atomic::Ordering::Relaxed);
                        worker_directories.store(directories,std::sync::atomic::Ordering::Relaxed);
                    },
                );
                let _ = sender.send(result);
            });
            let tree_state = tree_state.clone();
            let data = data.clone();
            let selected = selected.clone();
            let chart = chart.clone();
            let crumbs = crumbs.clone();
            let metrics = metrics.clone();
            let entries = entries.clone();
            let status = status.clone();
            let button = button.clone();
            let cancel_button = cancel_button.clone();
            let cancel_flag = cancel_flag.clone();
            let visited = visited.clone();
            let directories_scanned = directories_scanned.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(60),move || {
                match receiver.try_recv() {
                    Ok(Ok(Some(tree))) => {
                        let tree = Rc::new(tree);
                        *tree_state.borrow_mut() = Some(tree.clone());
                        render_disk_usage_focus(tree,0,&crumbs,&metrics,&entries,&data,&selected,&chart,&status);
                        metrics.set_visible(true);
                        chart.set_visible(true);
                        button.set_sensitive(true);
                        cancel_button.set_visible(false);
                        gtk::glib::ControlFlow::Break
                    }
                    Ok(Ok(None)) => {
                        status.set_text("Disk usage analysis cancelled.");
                        button.set_sensitive(true);
                        cancel_button.set_visible(false);
                        gtk::glib::ControlFlow::Break
                    }
                    Ok(Err(error)) => {
                        status.set_text(&format!("Could not analyze this folder: {error}"));
                        button.set_sensitive(true);
                        cancel_button.set_visible(false);
                        gtk::glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        if cancel_flag.load(std::sync::atomic::Ordering::Relaxed) {
                            status.set_text("Cancelling disk usage analysis…");
                        } else {
                            status.set_text(&format!(
                                "Scanning… {} entries in {} directories",
                                visited.load(std::sync::atomic::Ordering::Relaxed),
                                directories_scanned.load(std::sync::atomic::Ordering::Relaxed)
                            ));
                        }
                        gtk::glib::ControlFlow::Continue
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        status.set_text("Disk usage analysis stopped unexpectedly.");
                        button.set_sensitive(true);
                        cancel_button.set_visible(false);
                        gtk::glib::ControlFlow::Break
                    }
                }
            });
        });
        let cancel_flag = scan_cancelled.clone();
        breakdown_cancel.connect_clicked(move |_| {
            cancel_flag.store(true,std::sync::atomic::Ordering::Relaxed);
        });
    }
    let storage_note = gtk::Label::new(Some("Three-level sunburst shows allocated filesystem blocks. Select directory segments or use breadcrumbs and folder rows to explore the cached scan; symlinks are excluded and hard links are counted once."));
    storage_note.set_xalign(0.0);
    storage_note.set_wrap(true);
    storage_note.add_css_class("dim-label");
    storage_page.append(&storage_note);
    #[cfg(unix)]
    if let Some(meta) = target_metadata.as_ref().filter(|meta| meta.is_file()) {
        use std::os::unix::fs::MetadataExt;
        let file_usage = gtk::Label::new(Some(&format!(
            "File storage: {} logical · {} allocated on disk",
            format_size(meta.len()),
            format_size(meta.blocks().saturating_mul(512))
        )));
        file_usage.set_xalign(0.0);
        file_usage.set_wrap(true);
        storage_page.append(&file_usage);
    }
    let filesystem_button = gtk::Button::with_label("Check Filesystem Capacity");
    let filesystem_result = gtk::Label::new(None);
    filesystem_result.set_xalign(0.0);
    filesystem_result.set_selectable(true);
    filesystem_result.set_wrap(true);
    let filesystem_usage = gtk::ProgressBar::new();
    filesystem_usage.set_show_text(true);
    filesystem_usage.set_text(Some("Filesystem usage"));
    storage_page.append(&filesystem_button);
    storage_page.append(&filesystem_usage);
    storage_page.append(&filesystem_result);
    {
        let path = path.to_path_buf();
        let output = filesystem_result.clone();
        let usage = filesystem_usage.clone();
        filesystem_button.connect_clicked(move |button| {
            button.set_sensitive(false);
            output.set_text("Checking filesystem capacity…");
            let (sender, receiver) = std::sync::mpsc::channel();
            let path = path.clone();
            std::thread::spawn(move || {
                use gtk::gio::prelude::FileExt;
                let file = gtk::gio::File::for_path(&path);
                let result = file.query_filesystem_info(
                    "filesystem::size,filesystem::free,filesystem::type",
                    None::<&gtk::gio::Cancellable>,
                ).map(|info| {
                    let total = info.attribute_uint64("filesystem::size");
                    let free = info.attribute_uint64("filesystem::free");
                    let fs_type = info.attribute_string("filesystem::type")
                        .map(|value| value.to_string()).unwrap_or_else(|| "Unknown".into());
                    (total, free, fs_type)
                }).map_err(|error| error.to_string());
                let _ = sender.send(result);
            });
            let output = output.clone();
            let usage = usage.clone();
            let button = button.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                match receiver.try_recv() {
                    Ok(Ok((total, free, fs_type))) if total > 0 => {
                        let used = total.saturating_sub(free);
                        let fraction = (used as f64 / total as f64).clamp(0.0, 1.0);
                        usage.set_fraction(fraction);
                        usage.set_text(Some(&format!("{:.1}% used", fraction * 100.0)));
                        output.set_text(&format!(
                            "Filesystem: {fs_type}\nUsed: {} · Free: {} · Total: {}",
                            format_size(used), format_size(free), format_size(total)
                        ));
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                    Ok(Ok(_)) => {
                        output.set_text("Filesystem capacity information is unavailable.");
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                    Ok(Err(error)) => {
                        output.set_text(&format!("Could not read filesystem capacity: {error}"));
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        output.set_text("Filesystem capacity check failed.");
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                }
            });
        });
    }
    filesystem_button.emit_clicked();
    checksums_page.append(&checksum_button);
    let checksum_result = gtk::Label::new(None);
    checksum_result.set_xalign(0.0);
    checksum_result.set_selectable(true);
    checksum_result.set_wrap(true);
    checksums_page.append(&checksum_result);
    let checksum_values: Rc<RefCell<Option<(String, String)>>> = Rc::new(RefCell::new(None));
    let verification_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let verification_entry = gtk::Entry::new();
    verification_entry.set_hexpand(true);
    verification_entry.set_placeholder_text(Some("Paste an expected MD5 or SHA-256"));
    let verification_result = gtk::Label::new(None);
    verification_result.add_css_class("dim-label");
    verification_row.append(&verification_entry);
    verification_row.append(&verification_result);
    verification_row.set_visible(false);
    checksums_page.append(&verification_row);
    let checksum_copy_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let copy_md5_button = gtk::Button::with_label("Copy MD5");
    let copy_sha256_button = gtk::Button::with_label("Copy SHA-256");
    checksum_copy_row.append(&copy_md5_button);
    checksum_copy_row.append(&copy_sha256_button);
    checksum_copy_row.set_visible(false);
    checksums_page.append(&checksum_copy_row);
    {
        let values = checksum_values.clone();
        copy_md5_button.connect_clicked(move |_| {
            if let Some((md5, _)) = values.borrow().as_ref() {
                if let Some(display) = gtk::gdk::Display::default() {
                    display.clipboard().set_text(md5);
                }
            }
        });
    }
    {
        let values = checksum_values.clone();
        copy_sha256_button.connect_clicked(move |_| {
            if let Some((_, sha256)) = values.borrow().as_ref() {
                if let Some(display) = gtk::gdk::Display::default() {
                    display.clipboard().set_text(sha256);
                }
            }
        });
    }
    {
        let values = checksum_values.clone();
        let result = verification_result.clone();
        verification_entry.connect_changed(move |entry| {
            let expected = entry.text().trim().to_ascii_lowercase();
            if expected.is_empty() {
                result.set_text("");
                result.remove_css_class("success");
                result.remove_css_class("error");
                return;
            }
            let current = values.borrow();
            let Some((md5, sha256)) = current.as_ref() else {
                result.set_text("Calculate checksums first");
                return;
            };
            if checksum_matches(&expected, md5, sha256) {
                result.set_text("✓ Match");
                result.add_css_class("success");
                result.remove_css_class("error");
            } else {
                result.set_text("✕ Mismatch");
                result.add_css_class("error");
                result.remove_css_class("success");
            }
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        use gtk::gio::prelude::FileExt;
        let permission_info = gtk::gio::File::for_path(path)
            .query_info(
                "owner::user,owner::group",
                gtk::gio::FileQueryInfoFlags::NONE,
                None::<&gtk::gio::Cancellable>,
            ).ok();
        let current_mode = metadata.as_ref().map(|value| value.mode() & 0o777).unwrap_or(0o644);
        if let Some(value) = metadata.as_ref() {
            let owner = permission_info.as_ref()
                .and_then(|info| info.attribute_string("owner::user"))
                .map(|name| name.to_string()).unwrap_or_else(|| value.uid().to_string());
            let group = permission_info.as_ref()
                .and_then(|info| info.attribute_string("owner::group"))
                .map(|name| name.to_string()).unwrap_or_else(|| value.gid().to_string());
            let ownership = gtk::Label::new(Some(&format!(
                "Owner: {owner} (UID {}) · Group: {group} (GID {})",
                value.uid(), value.gid()
            )));
            ownership.set_xalign(0.0);
            ownership.set_wrap(true);
            ownership.add_css_class("dim-label");
            permissions_page.append(&ownership);

        }
        let permission_grid = gtk::Grid::new();
        permission_grid.set_column_spacing(14);
        permission_grid.set_row_spacing(6);
        permission_grid.attach(&gtk::Label::new(Some("Permissions")), 0, 0, 1, 1);
        for (column, title) in ["Read", "Write", "Execute"].iter().enumerate() {
            let label = gtk::Label::new(Some(title));
            label.add_css_class("dim-label");
            permission_grid.attach(&label, column as i32 + 1, 0, 1, 1);
        }
        let permission_rows = [
            ("Owner", [0o400, 0o200, 0o100]),
            ("Group", [0o040, 0o020, 0o010]),
            ("Others", [0o004, 0o002, 0o001]),
        ];
        let mut permission_checks = Vec::new();
        for (row, (title, bits)) in permission_rows.iter().enumerate() {
            permission_grid.attach(&gtk::Label::new(Some(title)), 0, row as i32 + 1, 1, 1);
            for (column, bit) in bits.iter().enumerate() {
                let check = gtk::CheckButton::new();
                check.set_active(current_mode & bit != 0);
                permission_grid.attach(&check, column as i32 + 1, row as i32 + 1, 1, 1);
                permission_checks.push(check);
            }
        }
        let recursive_permissions = gtk::CheckButton::with_label("Apply to everything inside");
        let can_change_permissions = metadata.as_ref().is_some_and(|value| !value.file_type().is_symlink());
        let is_owner = metadata.as_ref().is_some_and(|value| effective_uid() == Some(value.uid()));
        permission_grid.set_visible(can_change_permissions);
        permission_grid.set_sensitive(is_owner);
        recursive_permissions.set_visible(can_change_permissions && is_dir);
        recursive_permissions.set_sensitive(is_owner);
        let mode_preview = gtk::Label::new(Some(&format!("{:03o}", current_mode & 0o777)));
        mode_preview.add_css_class("numeric");
        mode_preview.set_selectable(true);
        let preview_checks = permission_checks.clone();
        let preview = mode_preview.clone();
        let permission_bits = [0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001];
        for check in &permission_checks {
            let checks = preview_checks.clone();
            let output = preview.clone();
            check.connect_toggled(move |_| {
                let mode = checks.iter().zip(permission_bits).fold(0u32, |mode, (check, bit)| {
                    if check.is_active() { mode | bit } else { mode }
                });
                output.set_text(&format!("{:03o}", mode));
            });
        }
        let apply_permissions_button = gtk::Button::with_label("Apply Permissions");
        apply_permissions_button.set_visible(can_change_permissions);
        apply_permissions_button.set_sensitive(is_owner);
        let permission_status = gtk::Label::new(None);
        permission_status.set_xalign(0.0);
        permission_status.set_wrap(true);
        if can_change_permissions && !is_owner {
            let owner_note = gtk::Label::new(Some("Only the file owner can change these permissions."));
            owner_note.add_css_class("warning");
            owner_note.set_xalign(0.0);
            owner_note.set_wrap(true);
            permissions_page.append(&owner_note);
        }
        permissions_page.append(&permission_grid);
        let mode_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        mode_row.append(&gtk::Label::new(Some("Octal mode")));
        mode_row.append(&mode_preview);
        permissions_page.append(&mode_row);
        permissions_page.append(&recursive_permissions);
        permissions_page.append(&apply_permissions_button);
        permission_status.set_visible(can_change_permissions);
        permissions_page.append(&permission_status);
        {
            let path = path.to_path_buf();
            let checks = permission_checks.clone();
            let recursive = recursive_permissions.clone();
            let output = permission_status.clone();
            apply_permissions_button.connect_clicked(move |button| {
                let bits = [0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001];
                let mut mode = 0u32;
                for (check, bit) in checks.iter().zip(bits) {
                    if check.is_active() {
                        mode |= bit;
                    }
                }
                button.set_sensitive(false);
                output.set_text("Applying permissions…");
                let (sender, receiver) = std::sync::mpsc::channel();
                let path = path.clone();
                let recursive = recursive.is_active();
                std::thread::spawn(move || {
                    let _ = sender.send(apply_permissions(&path, mode, recursive));
                });
                let output = output.clone();
                let button = button.clone();
                gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                    match receiver.try_recv() {
                        Ok(Ok((changed, _))) => {
                            output.set_text(&format!("Permissions updated on {changed} item(s)"));
                            button.set_sensitive(true);
                            gtk::glib::ControlFlow::Break
                        }
                        Ok(Err(error)) => {
                            output.set_text(&error);
                            button.set_sensitive(true);
                            gtk::glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            output.set_text("Permission update failed");
                            button.set_sensitive(true);
                            gtk::glib::ControlFlow::Break
                        }
                    }
                });
            });
        }
    }
    {
        let path = path.to_path_buf();
        let output = folder_size_result.clone();
        let overview_output = overview_size_result.clone();
        folder_size_button.connect_clicked(move |button| {
            button.set_sensitive(false);
            output.set_text("Calculating folder size…");
            overview_output.set_text("Calculating folder size…");
            let (sender, receiver) = std::sync::mpsc::channel();
            let path = path.clone();
            std::thread::spawn(move || {
                let logical = calculate_directory_size(&path);
                let allocated = calculate_directory_allocated_size(&path);
                let _ = sender.send((logical, allocated));
            });
            let output = output.clone();
            let overview_output = overview_output.clone();
            let button = button.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                match receiver.try_recv() {
                    Ok(((bytes, files, directories, errors), allocated)) => {
                        let mut text = format!(
                            "Logical size: {} · Allocated on disk: {} · {} file(s) · {} subfolder(s)",
                            format_size(bytes), format_size(allocated), files, directories
                        );
                        if errors > 0 {
                            text.push_str(&format!("\nCould not inspect {errors} item(s)"));
                        }
                        output.set_text(&text);
                        overview_output.set_text(&format!(
                            "Total size: {} logical · {} allocated · {} file(s) · {} subfolder(s)",
                            format_size(bytes), format_size(allocated), files, directories
                        ));
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        output.set_text("Folder size calculation failed");
                        overview_output.set_text("Folder size calculation failed");
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                }
            });
        });
        if is_real_dir {
            folder_size_button.emit_clicked();
        }
    }
    {
        let path = path.to_path_buf();
        let output = checksum_result.clone();
        let values = checksum_values.clone();
        let verification_row = verification_row.clone();
        let checksum_copy_row = checksum_copy_row.clone();
        checksum_button.connect_clicked(move |button| {
            button.set_sensitive(false);
            output.set_text("Calculating checksums…");
            let (sender, receiver) = std::sync::mpsc::channel();
            let path = path.clone();
            std::thread::spawn(move || {
                let _ = sender.send(calculate_file_checksums(&path).map_err(|error| error.to_string()));
            });
            let output = output.clone();
            let button = button.clone();
            let values = values.clone();
            let verification_row = verification_row.clone();
            let checksum_copy_row = checksum_copy_row.clone();
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
                match receiver.try_recv() {
                    Ok(Ok((md5, sha256))) => {
                        output.set_text(&format!("MD5: {md5}\nSHA-256: {sha256}"));
                        *values.borrow_mut() = Some((md5, sha256));
                        verification_row.set_visible(true);
                        checksum_copy_row.set_visible(true);
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                    Ok(Err(error)) => {
                        output.set_text(&format!("Checksum failed: {error}"));
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        output.set_text("Checksum calculation failed");
                        button.set_sensitive(true);
                        gtk::glib::ControlFlow::Break
                    }
                }
            });
        });
    }
    content.append(&notebook);
    dialog.content_area().append(&content);
    dialog.connect_response(|dialog, _| dialog.close());
    dialog.present();

    let path = path.to_path_buf();
    let (content_type, _) = gtk::gio::content_type_guess(Some(&path), None);
    let (sender, receiver) = std::sync::mpsc::channel::<(String, Vec<(String, Vec<(String, String)>)>)>();
    std::thread::spawn(move || {
        let media_metadata = collect_media_metadata(&path);
        let text = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => {
                let kind = if metadata.file_type().is_symlink() {
                    "Symbolic link"
                } else if metadata.is_dir() {
                    "Folder"
                } else if metadata.is_file() {
                    "File"
                } else {
                    "Special file"
                };
                let mut lines = vec![
                    format!("Type: {kind}"),
                    format!("Location: {}", path.parent().unwrap_or(Path::new("/")).display()),
                    format!("Full path: {}", path.display()),
                    format!("Content type: {content_type}"),
                ];
                if metadata.is_file() {
                    lines.push(format!("Size: {} bytes ({})", metadata.len(), format_size(metadata.len())));
                }
                let file_name = path.file_name().unwrap_or_default().to_string_lossy();
                lines.push(format!("Hidden: {}", if file_name.starts_with('.') { "Yes" } else { "No" }));
                if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
                    lines.push(format!("Extension: .{extension}"));
                }
                if let Ok(modified) = metadata.modified() {
                    if let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH) {
                        if let Ok(date) = gtk::glib::DateTime::from_unix_local(duration.as_secs() as i64) {
                            if let Ok(formatted) = date.format("%x %H:%M:%S") {
                                lines.push(format!("Modified: {formatted}"));
                            }
                        }
                    }
                }
                if let Ok(created) = metadata.created() {
                    if let Ok(duration) = created.duration_since(std::time::UNIX_EPOCH) {
                        if let Ok(date) = gtk::glib::DateTime::from_unix_local(duration.as_secs() as i64) {
                            if let Ok(formatted) = date.format("%x %H:%M:%S") {
                                lines.push(format!("Created: {formatted}"));
                            }
                        }
                    }
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    lines.push(format!("Permissions: {:04o}", metadata.mode() & 0o7777));
                    lines.push(format!("Executable: {}", if metadata.mode() & 0o111 != 0 { "Yes" } else { "No" }));
                    lines.push(format!("Owner ID: {}", metadata.uid()));
                    lines.push(format!("Group ID: {}", metadata.gid()));
                    lines.push(format!("Inode: {}", metadata.ino()));
                    lines.push(format!("Device: {}", metadata.dev()));
                    lines.push(format!("Hard links: {}", metadata.nlink()));
                }
                if metadata.file_type().is_symlink() {
                    match std::fs::read_link(&path) {
                        Ok(target) => lines.push(format!("Link target: {}", target.display())),
                        Err(error) => lines.push(format!("Link target: unavailable ({error})")),
                    }
                }
                lines.join("\n")
            }
            Err(error) => format!("Could not read file information: {error}"),
        };
        let _ = sender.send((text, media_metadata));
    });
    let details = details.clone();
    let details_groups = details_groups.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(40), move || {
        match receiver.try_recv() {
            Ok((text, metadata_groups)) => {
                details.set_text(&text);
                while let Some(child) = details_groups.first_child() {
                    details_groups.remove(&child);
                }
                if metadata_groups.is_empty() {
                    let empty = gtk::Label::new(Some("No additional media or document metadata was found."));
                    empty.set_xalign(0.0);
                    empty.set_wrap(true);
                    empty.add_css_class("dim-label");
                    details_groups.append(&empty);
                } else {
                    for (category, rows) in metadata_groups {
                        let section = gtk::Box::new(gtk::Orientation::Vertical, 6);
                        let title = gtk::Label::new(Some(&category));
                        title.set_xalign(0.0);
                        title.add_css_class("heading");
                        section.append(&title);
                        let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
                        card.add_css_class("card");
                        for (label_text, value_text) in rows {
                            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                            row.set_margin_top(7);
                            row.set_margin_bottom(7);
                            row.set_margin_start(10);
                            row.set_margin_end(10);
                            let label = gtk::Label::new(Some(&label_text));
                            label.set_width_chars(18);
                            label.set_xalign(0.0);
                            label.add_css_class("dim-label");
                            let value = gtk::Label::new(Some(&value_text));
                            value.set_hexpand(true);
                            value.set_xalign(0.0);
                            value.set_wrap(true);
                            value.set_selectable(true);
                            row.append(&label);
                            row.append(&value);
                            card.append(&row);
                        }
                        section.append(&card);
                        details_groups.append(&section);
                    }
                }
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                details.set_text("File information could not be loaded.");
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn show_rename_dialog(
    parent: &impl IsA<gtk::Window>,
    source: &Path,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    if source.to_string_lossy().starts_with("archive://") {
        status.set_text("Archive members cannot be renamed in place");
        return;
    }
    let dialog = gtk::Dialog::with_buttons(
        Some("Rename"),
        Some(parent.upcast_ref()),
        gtk::DialogFlags::MODAL,
        &[("Cancel", gtk::ResponseType::Cancel), ("Rename", gtk::ResponseType::Accept)],
    );
    let entry = gtk::Entry::new();
    let current_name = source.file_name().unwrap_or_default().to_string_lossy();
    entry.set_text(&current_name);
    entry.set_activates_default(true);
    dialog.set_default_response(gtk::ResponseType::Accept);
    dialog.content_area().append(&entry);
    let source = source.to_path_buf();
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let new_name = entry.text();
            let new_name = new_name.trim();
            if new_name.is_empty()
                || new_name == "."
                || new_name == ".."
                || new_name.contains('/')
                || new_name.contains('\0')
            {
                status.set_text("Enter a valid file name");
            } else if source.file_name().and_then(|name| name.to_str()) == Some(new_name) {
                status.set_text("Name is unchanged");
            } else if let Some(parent) = source.parent() {
                let directory = parent.to_path_buf();
                let destination = directory.join(new_name);
                let source_for_icon = source.clone();
                let destination_for_icon = destination.clone();
                let source = source.clone();
                let new_name = new_name.to_string();
                let (sender, receiver) = std::sync::mpsc::channel();
                status.set_text("Renaming…");
                std::thread::spawn(move || {
                    let _ = sender.send(loaf_core::fsops::rename_noreplace(&source, &destination));
                });
                let nav = nav.clone();
                let list = list.clone();
                let location = location.clone();
                let status = status.clone();
                gtk::glib::timeout_add_local(std::time::Duration::from_millis(35), move || {
                    match receiver.try_recv() {
                        Ok(Ok(())) => {
                            if let Err(error) = move_custom_icon_mapping(&source_for_icon, &destination_for_icon) {
                                status.set_text(&format!("Renamed, but custom icon mapping could not be updated: {error}"));
                            }
                            // A rename may complete after navigation changes.
                            // Refresh only the directory that actually changed.
                            if nav.borrow().current == directory {
                                populate_files(&list, &directory, &nav, &location, &status);
                                status.set_text(&format!("Renamed to “{new_name}”"));
                            }
                            gtk::glib::ControlFlow::Break
                        }
                        Ok(Err(error)) => {
                            if nav.borrow().current == directory {
                                status.set_text(&format!("Could not rename: {error}"));
                            }
                            gtk::glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            if nav.borrow().current == directory {
                                status.set_text("Rename stopped unexpectedly");
                            }
                            gtk::glib::ControlFlow::Break
                        }
                    }
                });
            }
        }
        dialog.close();
    });
    dialog.present();
}

fn duplicate_item(
    source: &Path,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let current = nav.borrow().current.clone();
    if nav.borrow().trash_mode || current.to_string_lossy().starts_with("archive://")
        || current == Path::new("recent://") || current == Path::new("starred://")
    {
        status.set_text("Duplicating items is not available in this view");
        return;
    }
    let Some(parent) = source.parent() else {
        status.set_text("Could not determine the item's parent folder");
        return;
    };
    let Some(name) = source.file_name() else {
        status.set_text("Could not determine the item's name");
        return;
    };
    let destination = loaf_core::fsops::unique_name(
        parent,
        &name.to_string_lossy(),
    );
    let source = source.to_path_buf();
    let shown_name = destination.file_name().unwrap_or_default().to_string_lossy().to_string();
    let (sender, receiver) = std::sync::mpsc::channel();
    status.set_text("Duplicating item…");
    std::thread::spawn(move || {
        let result = loaf_core::fsops::copy_tree(&source, &destination, &loaf_core::fsops::Silent);
        let _ = sender.send(result);
    });
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(45), move || {
        match receiver.try_recv() {
            Ok(Ok(())) => {
                if nav.borrow().current == current {
                    populate_files(&list, &current, &nav, &location, &status);
                    status.set_text(&format!("Duplicated as “{shown_name}”"));
                }
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                if nav.borrow().current == current {
                    status.set_text(&format!("Could not duplicate item: {error}"));
                }
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if nav.borrow().current == current {
                    status.set_text("Duplication stopped unexpectedly");
                }
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn create_symbolic_link(
    source: &Path,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let directory = nav.borrow().current.clone();
    if nav.borrow().trash_mode || directory.to_string_lossy().starts_with("archive://")
        || directory == Path::new("recent://") || directory == Path::new("starred://")
    {
        status.set_text("Creating links is not available in this view");
        return;
    }
    let Some(file_name) = source.file_name() else {
        status.set_text("Could not determine the selected item's name");
        return;
    };
    let link_name = format!("{} (link)", file_name.to_string_lossy());
    let destination = loaf_core::fsops::unique_name(&directory, &link_name);
    let source = source.to_path_buf();
    let shown_name = destination.file_name().unwrap_or_default().to_string_lossy().to_string();
    let (sender, receiver) = std::sync::mpsc::channel();
    status.set_text("Creating symbolic link…");
    std::thread::spawn(move || {
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(&source, &destination);
        #[cfg(not(unix))]
        let result: std::io::Result<()> = Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symbolic links are not supported on this platform",
        ));
        let _ = sender.send(result);
    });
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(40), move || {
        match receiver.try_recv() {
            Ok(Ok(())) => {
                if nav.borrow().current == directory {
                    populate_files(&list, &directory, &nav, &location, &status);
                    status.set_text(&format!("Created symbolic link “{shown_name}”"));
                }
                gtk::glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                if nav.borrow().current == directory {
                    status.set_text(&format!("Could not create symbolic link: {error}"));
                }
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if nav.borrow().current == directory {
                    status.set_text("Symbolic link creation stopped unexpectedly");
                }
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn valid_new_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

fn show_create_file_dialog(
    parent: &impl IsA<gtk::Window>,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let current = nav.borrow().current.clone();
    if current.to_string_lossy().starts_with("archive://")
        || current == Path::new("recent://")
        || current == Path::new("starred://")
        || current == Path::new("trash://")
    {
        status.set_text("Creating files is not available in this virtual view");
        return;
    }
    let dialog = gtk::Dialog::with_buttons(
        Some("Create File"),
        Some(parent.upcast_ref()),
        gtk::DialogFlags::MODAL,
        &[("Cancel", gtk::ResponseType::Cancel), ("Create", gtk::ResponseType::Accept)],
    );
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("File name"));
    entry.set_activates_default(true);
    dialog.set_default_response(gtk::ResponseType::Accept);
    dialog.content_area().append(&entry);
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let name = entry.text();
            let name = name.trim();
            if !valid_new_file_name(name) {
                status.set_text("Enter a valid file name");
            } else {
                let directory = nav.borrow().current.clone();
                let destination = directory.join(name);
                let file_name = name.to_string();
                let (sender, receiver) = std::sync::mpsc::channel();
                status.set_text("Creating file…");
                std::thread::spawn(move || {
                    let result = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&destination)
                        .map(|_| ());
                    let _ = sender.send(result);
                });
                let nav = nav.clone();
                let list = list.clone();
                let location = location.clone();
                let status = status.clone();
                gtk::glib::timeout_add_local(std::time::Duration::from_millis(35), move || {
                    match receiver.try_recv() {
                        Ok(Ok(())) => {
                            if nav.borrow().current == directory {
                                populate_files(&list, &directory, &nav, &location, &status);
                                status.set_text(&format!("Created file “{file_name}”"));
                            }
                            gtk::glib::ControlFlow::Break
                        }
                        Ok(Err(error)) => {
                            if nav.borrow().current == directory {
                                status.set_text(&format!("Could not create file: {error}"));
                            }
                            gtk::glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            if nav.borrow().current == directory {
                                status.set_text("File creation stopped unexpectedly");
                            }
                            gtk::glib::ControlFlow::Break
                        }
                    }
                });
            }
        }
        dialog.close();
    });
    dialog.present();
}

fn show_create_folder_dialog(
    parent: &impl IsA<gtk::Window>,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    if nav.borrow().current.to_string_lossy().starts_with("archive://") || nav.borrow().current == Path::new("recent://") || nav.borrow().current == Path::new("starred://") {
        status.set_text("Creating folders is not available in virtual views");
        return;
    }
    let dialog = gtk::Dialog::with_buttons(
        Some("Create Folder"),
        Some(parent.upcast_ref()),
        gtk::DialogFlags::MODAL,
        &[("Cancel", gtk::ResponseType::Cancel), ("Create", gtk::ResponseType::Accept)],
    );
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Folder name"));
    entry.set_activates_default(true);
    dialog.set_default_response(gtk::ResponseType::Accept);
    dialog.content_area().append(&entry);
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let name = entry.text();
            let name = name.trim();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
                status.set_text("Enter a valid folder name");
            } else {
                let directory = nav.borrow().current.clone();
                let destination = directory.join(name);
                let folder_name = name.to_string();
                let (sender, receiver) = std::sync::mpsc::channel();
                status.set_text("Creating folder…");
                std::thread::spawn(move || {
                    let _ = sender.send(std::fs::create_dir(&destination));
                });
                let nav = nav.clone();
                let list = list.clone();
                let location = location.clone();
                let status = status.clone();
                gtk::glib::timeout_add_local(std::time::Duration::from_millis(35), move || {
                    match receiver.try_recv() {
                        Ok(Ok(())) => {
                            // Do not clear or reload a different folder if the
                            // user navigated while the filesystem operation ran.
                            if nav.borrow().current == directory {
                                populate_files(&list, &directory, &nav, &location, &status);
                                status.set_text(&format!("Created folder “{folder_name}”"));
                            }
                            gtk::glib::ControlFlow::Break
                        }
                        Ok(Err(error)) => {
                            if nav.borrow().current == directory {
                                status.set_text(&format!("Could not create folder: {error}"));
                            }
                            gtk::glib::ControlFlow::Break
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            if nav.borrow().current == directory {
                                status.set_text("Folder creation stopped unexpectedly");
                            }
                            gtk::glib::ControlFlow::Break
                        }
                    }
                });
            }
        }
        dialog.close();
    });
    dialog.present();
}

fn choose_transfer_destination(
    parent: &gtk::Window,
    source: &Path,
    is_move: bool,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let chooser = gtk::FileChooserNative::new(
        Some(if is_move { "Move to Folder" } else { "Copy to Folder" }),
        Some(parent),
        gtk::FileChooserAction::SelectFolder,
        Some(if is_move { "Move" } else { "Copy" }),
        Some("Cancel"),
    );
    let sources: Vec<PathBuf> = {
        let state = nav.borrow();
        if state.view.selected_paths().contains(source) {
            state.view.selected_paths().iter().cloned().collect()
        } else {
            vec![source.to_path_buf()]
        }
    };
    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    let parent_window = (*parent).clone();
    chooser.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let Some(destination_dir) = dialog.file().and_then(|file| file.path()) else {
                status.set_text("Could not access the selected destination folder");
                return;
            };

            let mut transfers = Vec::new();
            let mut reserved_destinations = std::collections::HashSet::<PathBuf>::new();
            let mut skipped = 0usize;
            for source in &sources {
                if is_move && source.parent() == Some(destination_dir.as_path()) {
                    skipped += 1;
                    continue;
                }
                let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
                    skipped += 1;
                    continue;
                };
                // Reserve names while planning: two selected files from
                // different folders can have the same basename, and neither
                // destination exists yet to make unique_name() notice the
                // first planned transfer.
                let destination = loaf_core::fsops::unique_name_avoiding(
                    &destination_dir,
                    name,
                    &|candidate| reserved_destinations.contains(candidate),
                );
                reserved_destinations.insert(destination.clone());
                transfers.push((source.clone(), destination));
            }

            if transfers.is_empty() {
                status.set_text(if skipped > 0 {
                    "Nothing to move: selected items are already in that folder"
                } else {
                    "No selected items could be transferred"
                });
                dialog.destroy();
                return;
            }

            let destination_is_current = nav.borrow().current == destination_dir;
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status.clone();
            let selected_count = sources.len();
            start_transfer_with_progress(
                &parent_window,
                transfers,
                is_move,
                skipped,
                move |completed, failed, skipped, was_cancelled, first_error| {
                    if completed > 0 && (is_move || destination_is_current) {
                        let current = nav.borrow().current.clone();
                        populate_files(&list, &current, &nav, &location, &status);
                    }
                    let verb = if is_move { "Moved" } else { "Copied" };
                    let summary = if was_cancelled {
                        format!("{verb} {completed} item(s) before cancellation; {failed} failed, {skipped} skipped")
                    } else if failed == 0 && skipped == 0 {
                        format!("{verb} {completed} item(s) successfully")
                    } else {
                        format!(
                            "{verb} {completed} of {selected_count} selected item(s); {failed} failed, {skipped} skipped"
                        )
                    };
                    if let Some(error) = first_error {
                        status.set_text(&format!("{summary}. First error: {error}"));
                    } else {
                        status.set_text(&summary);
                    }
                },
            );
        }
    });
    chooser.show();
}

#[derive(Clone)]
struct GtkTransferMonitor {
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    paused: std::sync::Arc<std::sync::atomic::AtomicBool>,
    bytes_done: std::sync::Arc<std::sync::atomic::AtomicU64>,
    current: std::sync::Arc<std::sync::Mutex<String>>,
}
impl GtkTransferMonitor {
    fn new() -> Self {
        Self {
            cancelled: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            paused: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            bytes_done: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            current: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
        }
    }
}
impl loaf_core::fsops::Monitor for GtkTransferMonitor {
    fn cancelled(&self) -> bool {
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn wait_if_paused(&self) {
        while self.paused.load(std::sync::atomic::Ordering::Relaxed) && !self.cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    fn advance(&self, bytes: u64, current: &Path) {
        self.bytes_done.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut value) = self.current.lock() {
            *value = current.file_name()
                .unwrap_or(current.as_os_str())
                .to_string_lossy()
                .into_owned();
        }
    }
}


fn is_loaf_file_clipboard(clipboard: &gtk::gdk::Clipboard) -> bool {
    let formats = clipboard.formats();
    clipboard.is_local()
        && formats.contain_mime_type("text/uri-list")
        && formats.contain_mime_type("x-special/gnome-copied-files")
}

fn set_navigation_zoom(nav: &Rc<RefCell<Navigation>>, zoom: f64) {
    let mut state = nav.borrow_mut();
    state.view.set_zoom(zoom);
    for view in &mut state.tab_views {
        view.set_zoom(zoom);
    }
}

fn flatten_menu_files(
    items: &[loaf_core::xdg::MenuFile],
    prefix: &str,
    out: &mut Vec<(String, PathBuf)>,
) {
    for item in items {
        let label = if prefix.is_empty() {
            item.name.clone()
        } else {
            format!("{prefix} / {}", item.name)
        };
        if item.children.is_empty() {
            out.push((label, PathBuf::from(&item.path)));
        } else {
            flatten_menu_files(&item.children, &label, out);
        }
    }
}

fn configure_template_menu(
    button: &gtk::MenuButton,
    parent: &adw::ApplicationWindow,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    let popover = gtk::Popover::new();
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 3);
    menu.set_margin_top(6);
    menu.set_margin_bottom(6);
    menu.set_margin_start(6);
    menu.set_margin_end(6);
    let mut templates = Vec::new();
    flatten_menu_files(&loaf_core::xdg::templates(), "", &mut templates);
    if templates.is_empty() {
        let empty = gtk::Label::new(Some("No templates found in your Templates folder"));
        empty.add_css_class("dim-label");
        empty.set_margin_top(8);
        empty.set_margin_bottom(8);
        menu.append(&empty);
        button.set_sensitive(false);
    } else {
        button.set_sensitive(true);
        for (label, source) in templates {
            let item = gtk::Button::with_label(&label);
            item.add_css_class("flat");
            item.set_halign(gtk::Align::Fill);
            let parent = parent.downgrade();
            let nav = nav.clone();
            let list = list.clone();
            let location = location.clone();
            let status = status.clone();
            let popover_weak = popover.downgrade();
            item.connect_clicked(move |_| {
                if let Some(parent) = parent.upgrade() {
                    create_from_template(
                        parent.upcast_ref(),
                        &source,
                        &nav,
                        &list,
                        &location,
                        &status,
                    );
                }
                if let Some(popover) = popover_weak.upgrade() {
                    popover.popdown();
                }
            });
            menu.append(&item);
        }
    }
    popover.set_child(Some(&menu));
    button.set_popover(Some(&popover));
}

fn configure_scripts_menu(
    button: &gtk::MenuButton,
    nav: &Rc<RefCell<Navigation>>,
    status: &gtk::Label,
) {
    let popover = gtk::Popover::new();
    let menu = gtk::Box::new(gtk::Orientation::Vertical, 3);
    menu.set_margin_top(6);
    menu.set_margin_bottom(6);
    menu.set_margin_start(6);
    menu.set_margin_end(6);
    let mut scripts = Vec::new();
    flatten_menu_files(&loaf_core::xdg::scripts(), "", &mut scripts);
    if scripts.is_empty() {
        let empty = gtk::Label::new(Some("No executable scripts found"));
        empty.add_css_class("dim-label");
        empty.set_margin_top(8);
        empty.set_margin_bottom(8);
        menu.append(&empty);
        button.set_sensitive(false);
    } else {
        button.set_sensitive(true);
        for (label, script) in scripts {
            let item = gtk::Button::with_label(&label);
            item.add_css_class("flat");
            item.set_halign(gtk::Align::Fill);
            let nav = nav.clone();
            let status = status.clone();
            let popover_weak = popover.downgrade();
            item.connect_clicked(move |_| {
                let (current_dir, selected, virtual_view) = {
                    let state = nav.borrow();
                    let mut selected: Vec<PathBuf> = state.view.selected_paths().iter().cloned().collect();
                    selected.sort();
                    (
                        state.current.clone(),
                        selected,
                        state.trash_mode || state.current.to_string_lossy().starts_with("archive://"),
                    )
                };
                if virtual_view || !current_dir.is_dir() {
                    status.set_text("Scripts can only run in a real folder");
                } else {
                    match loaf_core::xdg::run_script(&script, &current_dir, &selected) {
                        Ok(()) => status.set_text(&format!("Started script: {label}")),
                        Err(error) => status.set_text(&format!("Could not start script: {error}")),
                    }
                }
                if let Some(popover) = popover_weak.upgrade() {
                    popover.popdown();
                }
            });
            menu.append(&item);
        }
    }
    popover.set_child(Some(&menu));
    button.set_popover(Some(&popover));
}

fn create_from_template(
    parent: &gtk::Window,
    source: &Path,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    if std::fs::symlink_metadata(source).is_err() {
        status.set_text("This template is no longer available");
        return;
    }
    let (destination_dir, virtual_view) = {
        let state = nav.borrow();
        (state.current.clone(), state.trash_mode
            || state.current.to_string_lossy().starts_with("archive://"))
    };
    if virtual_view || !destination_dir.is_dir() {
        status.set_text("Templates can only be created in a writable folder");
        return;
    }
    let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
        status.set_text("Template has an unsupported filename");
        return;
    };
    let destination = loaf_core::fsops::unique_name(&destination_dir, name);
    let refresh_nav = nav.clone();
    let refresh_list = list.clone();
    let refresh_location = location.clone();
    let refresh_status = status.clone();
    let refresh_dir = destination_dir.clone();
    start_transfer_with_progress(
        parent,
        vec![(source.to_path_buf(), destination)],
        false,
        0,
        move |completed, failed, _, cancelled, error| {
            if refresh_nav.borrow().current == refresh_dir {
                populate_files(
                    &refresh_list,
                    &refresh_dir,
                    &refresh_nav,
                    &refresh_location,
                    &refresh_status,
                );
            }
            let message = if cancelled {
                "Template creation cancelled".to_string()
            } else if failed > 0 {
                error.unwrap_or_else(|| "Could not create file from template".to_string())
            } else {
                format!("Created {completed} file(s) from template")
            };
            refresh_status.set_text(&message);
        },
    );
}

fn copy_paths_to_clipboard(paths: &[PathBuf], status: &gtk::Label) {
    if paths.is_empty() {
        status.set_text("No path to copy");
        return;
    }
    let text = paths.iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(display) = gtk::gdk::Display::default() {
        display.clipboard().set_text(&text);
        status.set_text(if paths.len() == 1 { "Path copied" } else { "Paths copied" });
    } else {
        status.set_text("The desktop clipboard is unavailable");
    }
}

fn copy_selection_to_clipboard(
    nav: &Rc<RefCell<Navigation>>,
    other_nav: &Rc<RefCell<Navigation>>,
    clipboard: &Rc<RefCell<Option<FileClipboard>>>,
    cut: bool,
    status: &gtk::Label,
) {
    let state = nav.borrow();
    if state.trash_mode || state.current.to_string_lossy().starts_with("archive://") {
        status.set_text("Copy and Cut are unavailable in this view");
        return;
    }
    let mut paths: Vec<PathBuf> = state.view.selected_paths().iter().cloned().collect();
    drop(state);
    paths.sort();
    if paths.is_empty() {
        status.set_text("Select one or more items first");
        return;
    }
    let count = paths.len();
    // Publish the standard freedesktop URI-list plus GNOME's operation-aware
    // clipboard target. This makes Copy/Cut interoperable with other file apps.
    let uris = paths.iter()
        .map(|path| gtk::gio::File::for_path(path).uri())
        .collect::<Vec<_>>()
        .join("\r\n");
    let gnome_payload = format!(
        "{}\n{}\n",
        if cut { "cut" } else { "copy" },
        uris.replace("\r\n", "\n")
    );
    let uri_provider = gtk::gdk::ContentProvider::for_bytes(
        "text/uri-list",
        &gtk::glib::Bytes::from(uris.as_bytes()),
    );
    let gnome_provider = gtk::gdk::ContentProvider::for_bytes(
        "x-special/gnome-copied-files",
        &gtk::glib::Bytes::from(gnome_payload.as_bytes()),
    );
    let providers = [uri_provider, gnome_provider];
    let provider = gtk::gdk::ContentProvider::new_union(&providers);
    if let Some(display) = gtk::gdk::Display::default() {
        if let Err(error) = display.clipboard().set_content(Some(&provider)) {
            status.set_text(&format!("Could not publish desktop clipboard: {error}"));
            return;
        }
    }
    let cut_paths: std::collections::HashSet<PathBuf> = if cut {
        paths.iter().cloned().collect()
    } else {
        std::collections::HashSet::new()
    };
    nav.borrow_mut().cut_paths = cut_paths.clone();
    other_nav.borrow_mut().cut_paths = cut_paths;
    *clipboard.borrow_mut() = Some(FileClipboard { paths, cut });
    status.set_text(&format!(
        "{} {count} item(s) — paste into a destination folder",
        if cut { "Cut" } else { "Copied" }
    ));
}

fn parse_file_clipboard_payload(mime: &str, data: &str) -> Option<FileClipboard> {
    let mut lines = data.lines();
    let cut = if mime == "x-special/gnome-copied-files" {
        match lines.next()?.trim() {
            "cut" => true,
            "copy" => false,
            _ => return None,
        }
    } else {
        false
    };
    let mut paths = Vec::new();
    for line in lines.map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        if let Some(path) = gtk::gio::File::for_uri(line).path() {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    (!paths.is_empty()).then_some(FileClipboard { paths, cut })
}

fn paste_clipboard_into(
    parent: &gtk::Window,
    clipboard: &Rc<RefCell<Option<FileClipboard>>>,
    target_nav: &Rc<RefCell<Navigation>>,
    target_list: &gtk::ListBox,
    target_entry: &gtk::Entry,
    target_status: &gtk::Label,
    other_nav: &Rc<RefCell<Navigation>>,
    other_list: &gtk::ListBox,
    other_entry: &gtk::Entry,
    other_status: &gtk::Label,
) {
    let Some(payload) = clipboard.borrow().clone() else {
        let Some(display) = gtk::gdk::Display::default() else {
            target_status.set_text("The desktop clipboard is unavailable");
            return;
        };
        let system_clipboard = display.clipboard();
        let parent_weak = parent.downgrade();
        let clipboard_store = clipboard.clone();
        let target_nav = target_nav.clone();
        let target_list = target_list.clone();
        let target_entry = target_entry.clone();
        let target_status = target_status.clone();
        let other_nav = other_nav.clone();
        let other_list = other_list.clone();
        let other_entry = other_entry.clone();
        let other_status = other_status.clone();
        target_status.set_text("Reading desktop clipboard…");
        system_clipboard.read_async(
            &["x-special/gnome-copied-files", "text/uri-list"],
            gtk::glib::Priority::DEFAULT,
            None::<&gtk::gio::Cancellable>,
            move |result| {
                let (stream, mime) = match result {
                    Ok(value) => value,
                    Err(error) => {
                        target_status.set_text(&format!("Could not read clipboard: {error}"));
                        return;
                    }
                };
                stream.read_bytes_async(
                    16 * 1024 * 1024,
                    gtk::glib::Priority::DEFAULT,
                    None::<&gtk::gio::Cancellable>,
                    move |result| {
                        let bytes = match result {
                            Ok(bytes) => bytes,
                            Err(error) => {
                                target_status.set_text(&format!("Could not read clipboard data: {error}"));
                                return;
                            }
                        };
                        let data = String::from_utf8_lossy(bytes.as_ref());
                        let Some(payload) = parse_file_clipboard_payload(mime.as_str(), &data) else {
                            target_status.set_text("Clipboard does not contain file paths");
                            return;
                        };
                        *clipboard_store.borrow_mut() = Some(payload);
                        if let Some(parent) = parent_weak.upgrade() {
                            paste_clipboard_into(
                                &parent, &clipboard_store,
                                &target_nav, &target_list, &target_entry, &target_status,
                                &other_nav, &other_list, &other_entry, &other_status,
                            );
                        }
                    },
                );
            },
        );
        return;
    };
    let (destination_dir, destination_is_virtual) = {
        let state = target_nav.borrow();
        (state.current.clone(), state.trash_mode || state.current.to_string_lossy().starts_with("archive://"))
    };
    if destination_is_virtual || !destination_dir.is_dir() {
        target_status.set_text("The destination folder is no longer available");
        return;
    }

    let mut reserved = std::collections::HashSet::<PathBuf>::new();
    let mut transfers = Vec::new();
    let mut skipped = 0usize;
    for source in &payload.paths {
        if std::fs::symlink_metadata(source).is_err() {
            skipped += 1;
            continue;
        }
        if payload.cut && source.parent() == Some(destination_dir.as_path()) {
            skipped += 1;
            continue;
        }
        if source == &destination_dir || destination_dir.starts_with(source) {
            skipped += 1;
            continue;
        }
        let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
            skipped += 1;
            continue;
        };
        let destination = loaf_core::fsops::unique_name_avoiding(
            &destination_dir,
            name,
            &|candidate| reserved.contains(candidate),
        );
        reserved.insert(destination.clone());
        transfers.push((source.clone(), destination));
    }
    if transfers.is_empty() {
        target_status.set_text(if skipped > 0 {
            "Nothing to paste; all clipboard items were skipped"
        } else {
            "Nothing to paste"
        });
        return;
    }

    let source_paths = payload.paths.clone();
    let cut = payload.cut;
    let target_nav_refresh = target_nav.clone();
    let target_list_refresh = target_list.clone();
    let target_entry_refresh = target_entry.clone();
    let target_status_refresh = target_status.clone();
    let other_nav_refresh = other_nav.clone();
    let other_list_refresh = other_list.clone();
    let other_entry_refresh = other_entry.clone();
    let other_status_refresh = other_status.clone();
    let clipboard_after = clipboard.clone();
    let destination_refresh = destination_dir.clone();
    start_transfer_with_progress(
        parent,
        transfers,
        cut,
        skipped,
        move |completed, failed, skipped, cancelled, error| {
            if cut && !cancelled && failed == 0 {
                clipboard_after.borrow_mut().take();
                target_nav_refresh.borrow_mut().cut_paths.clear();
                other_nav_refresh.borrow_mut().cut_paths.clear();
                // Only clear a clipboard still owned by this process. Never
                // erase a newer copy operation from another application.
                if let Some(display) = gtk::gdk::Display::default() {
                    let system_clipboard = display.clipboard();
                    if system_clipboard.is_local() {
                        let _ = system_clipboard.set_content(None::<&gtk::gdk::ContentProvider>);
                    }
                }
            }
            let refresh_pane = |nav: &Rc<RefCell<Navigation>>, list: &gtk::ListBox,
                                entry: &gtk::Entry, status: &gtk::Label| {
                let current = nav.borrow().current.clone();
                if current == destination_refresh
                    || (cut && source_paths.iter().any(|path| path.parent() == Some(current.as_path())))
                {
                    populate_files(list, &current, nav, entry, status);
                }
            };
            refresh_pane(&target_nav_refresh, &target_list_refresh, &target_entry_refresh, &target_status_refresh);
            refresh_pane(&other_nav_refresh, &other_list_refresh, &other_entry_refresh, &other_status_refresh);
            let action = if cut { "Moved" } else { "Copied" };
            let summary = if cancelled {
                format!("{action} {completed} item(s); operation cancelled")
            } else if failed > 0 {
                format!("{action} {completed} item(s), {failed} failed, {skipped} skipped")
            } else {
                format!("{action} {completed} item(s), {skipped} skipped")
            };
            target_status_refresh.set_text(&summary);
            if failed > 0 {
                other_status_refresh.set_text(&error.unwrap_or_else(|| summary.clone()));
            }
        },
    );
}

fn start_transfer_with_progress(
    parent: &gtk::Window,
    transfers: Vec<(PathBuf, PathBuf)>,
    is_move: bool,
    skipped: usize,
    on_complete: impl Fn(usize, usize, usize, bool, Option<String>) + 'static,
) {
    if transfers.iter().any(|(source, destination)| {
        source.to_string_lossy().starts_with("archive://")
            || destination.to_string_lossy().starts_with("archive://")
    }) {
        on_complete(0, 0, skipped, false, Some("Archive members must be extracted before transfer".into()));
        return;
    }
    let total = transfers.len();
    let monitor = GtkTransferMonitor::new();
    let worker_monitor = monitor.clone();
    let icon_transfers = transfers.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let sources: Vec<PathBuf> = transfers.iter().map(|(source, _)| source.clone()).collect();
        let measured = loaf_core::fsops::measure_detailed(&sources, &worker_monitor);
        let total_bytes = measured.bytes;
        let warning = measured.had_errors.then(|| "Some items could not be measured; progress may be approximate".to_string());
        let _ = sender.send(("measured", total_bytes, 0usize, 0usize, warning));
        if loaf_core::fsops::Monitor::cancelled(&worker_monitor) {
            let _ = sender.send(("cancelled", total_bytes, 0, 0, None));
            return;
        }
        let mut completed = 0usize;
        let mut failed = 0usize;
        let mut first_error = None;
        for (source, destination) in transfers {
            loaf_core::fsops::Monitor::wait_if_paused(&worker_monitor);
            if loaf_core::fsops::Monitor::cancelled(&worker_monitor) {
                break;
            }
            let result = if is_move {
                loaf_core::fsops::move_path(&source, &destination, &worker_monitor)
            } else {
                loaf_core::fsops::copy_tree(&source, &destination, &worker_monitor)
            };
            match result {
                Ok(()) => completed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted
                    && loaf_core::fsops::Monitor::cancelled(&worker_monitor) => break,
                Err(error) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(format!("{}: {error}", source.display()));
                    }
                }
            }
        }
        let outcome = if loaf_core::fsops::Monitor::cancelled(&worker_monitor) {
            "cancelled"
        } else {
            "finished"
        };
        let _ = sender.send((outcome, total_bytes, completed, failed, first_error));
    });

    let progress_window = gtk::Window::builder()
        .title(if is_move { "Moving files" } else { "Copying files" })
        .transient_for(parent)
        .default_width(420)
        .modal(true)
        .deletable(false)
        .build();
    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    progress_box.set_margin_top(18);
    progress_box.set_margin_bottom(18);
    progress_box.set_margin_start(18);
    progress_box.set_margin_end(18);
    let progress_title = gtk::Label::new(Some(&format!(
        "{} {total} item(s)",
        if is_move { "Moving" } else { "Copying" }
    )));
    progress_title.set_xalign(0.0);
    let progress_detail = gtk::Label::new(Some("Preparing transfer…"));
    progress_detail.set_xalign(0.0);
    progress_detail.add_css_class("dim-label");
    let progress_bar = gtk::ProgressBar::new();
    progress_bar.set_show_text(true);
    progress_bar.set_text(Some("Preparing…"));
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.set_halign(gtk::Align::End);
    let pause_button = gtk::Button::with_label("Pause");
    let cancel_button = gtk::Button::with_label("Cancel");
    controls.append(&pause_button);
    controls.append(&cancel_button);
    progress_box.append(&progress_title);
    progress_box.append(&progress_detail);
    progress_box.append(&progress_bar);
    progress_box.append(&controls);
    progress_window.set_child(Some(&progress_box));
    {
        let paused = monitor.paused.clone();
        pause_button.connect_clicked(move |button| {
            let now_paused = !paused.load(std::sync::atomic::Ordering::Relaxed);
            paused.store(now_paused, std::sync::atomic::Ordering::Relaxed);
            button.set_label(if now_paused { "Resume" } else { "Pause" });
        });
    }
    {
        let cancelled = monitor.cancelled.clone();
        let paused = monitor.paused.clone();
        let pause_button = pause_button.clone();
        cancel_button.connect_clicked(move |button| {
            paused.store(false, std::sync::atomic::Ordering::Relaxed);
            pause_button.set_sensitive(false);
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            button.set_sensitive(false);
            button.set_label("Cancelling…");
        });
    }
    progress_window.present();

    let bytes_done = monitor.bytes_done.clone();
    let current = monitor.current.clone();
    let cancelled = monitor.cancelled.clone();
    let monitor_paused = monitor.paused.clone();
    let mut total_bytes = None::<u64>;
    let mut measurement_warning = None::<String>;
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        let done = bytes_done.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(total) = total_bytes {
            if total > 0 {
                progress_bar.set_fraction((done as f64 / total as f64).clamp(0.0, 0.99));
                progress_bar.set_text(Some(&format!(
                    "{} / {}",
                    format_size(done.min(total)),
                    format_size(total)
                )));
            } else {
                progress_bar.pulse();
                progress_bar.set_text(Some("Processing files…"));
            }
            let name = current.lock().ok().map(|value| value.clone()).unwrap_or_default();
            if name.is_empty() {
                progress_detail.set_text("Processing files…");
            } else {
                progress_detail.set_text(&format!("Current item: {name}"));
            }
        }
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            progress_detail.set_text("Cancelling safely and cleaning up incomplete copies…");
        } else if monitor_paused.load(std::sync::atomic::Ordering::Relaxed) {
            progress_detail.set_text("Paused");
        }
        match receiver.try_recv() {
            Ok(("measured", bytes, _, _, warning)) => {
                total_bytes = Some(bytes);
                measurement_warning = warning;
                progress_detail.set_text(measurement_warning.as_deref().unwrap_or("Transfer in progress…"));
                if bytes == 0 {
                    progress_bar.pulse();
                    progress_bar.set_text(Some("Processing files…"));
                }
                gtk::glib::ControlFlow::Continue
            }
            Ok((outcome, _bytes, completed, failed, first_error)) => {
                let was_cancelled = outcome == "cancelled";
                if is_move {
                    for (source, destination) in &icon_transfers {
                        if !source.exists() && destination.exists() {
                            let _ = move_custom_icon_mapping(source, destination);
                        }
                    }
                }
                on_complete(completed, failed, skipped, was_cancelled, first_error.or(measurement_warning.clone()));
                progress_window.close();
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => gtk::glib::ControlFlow::Continue,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                on_complete(0, total, skipped, false, Some("The file operation stopped unexpectedly".to_string()));
                progress_window.close();
                gtk::glib::ControlFlow::Break
            }
        }
    });
}

fn transfer_between_panes(
    source_nav: &Rc<RefCell<Navigation>>,
    target_nav: &Rc<RefCell<Navigation>>,
    source_list: &gtk::ListBox,
    target_list: &gtk::ListBox,
    source_location: &gtk::Entry,
    target_location: &gtk::Entry,
    source_status: &gtk::Label,
    target_status: &gtk::Label,
    is_move: bool,
) {
    let (sources, destination_dir) = {
        let source = source_nav.borrow();
        let target = target_nav.borrow();
        let selected: Vec<PathBuf> = source.view.selected_paths().iter().cloned().collect();
        (selected, target.current.clone())
    };
    if sources.is_empty() {
        source_status.set_text("Select one or more items to transfer");
        return;
    }
    if !destination_dir.is_dir() {
        target_status.set_text("The other pane's folder is no longer available");
        return;
    }

    let selected_count = sources.len();
    let mut transfers = Vec::new();
    let mut reserved_destinations = std::collections::HashSet::<PathBuf>::new();
    let mut skipped = 0usize;
    for path in sources {
        if path == destination_dir || destination_dir.starts_with(&path) {
            skipped += 1;
            continue;
        }
        if is_move && path.parent() == Some(destination_dir.as_path()) {
            skipped += 1;
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            skipped += 1;
            continue;
        };
        let destination = loaf_core::fsops::unique_name_avoiding(
            &destination_dir,
            name,
            &|candidate| reserved_destinations.contains(candidate),
        );
        reserved_destinations.insert(destination.clone());
        transfers.push((path, destination));
    }
    if transfers.is_empty() {
        source_status.set_text("Nothing to transfer; all selected items were skipped");
        return;
    }

    let total = transfers.len();
    let icon_transfers = transfers.clone();
    let monitor = GtkTransferMonitor::new();
    let worker_monitor = monitor.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let sources: Vec<PathBuf> = transfers.iter().map(|(source, _)| source.clone()).collect();
        let measured = loaf_core::fsops::measure_detailed(&sources, &worker_monitor);
        let total_bytes = measured.bytes;
        let warning = measured.had_errors.then(|| "Some items could not be measured; progress may be approximate".to_string());
        let _ = sender.send(("measured", total_bytes, measured.count, 0usize, 0usize, skipped, warning));
        if loaf_core::fsops::Monitor::cancelled(&worker_monitor) {
            let _ = sender.send(("cancelled", total_bytes, measured.count, 0, 0, skipped, None));
            return;
        }

        let mut completed = 0usize;
        let mut failed = 0usize;
        let mut first_error = None;
        for (source, destination) in transfers {
            loaf_core::fsops::Monitor::wait_if_paused(&worker_monitor);
            if loaf_core::fsops::Monitor::cancelled(&worker_monitor) {
                break;
            }
            let result = if is_move {
                loaf_core::fsops::move_path(&source, &destination, &worker_monitor)
            } else {
                loaf_core::fsops::copy_tree(&source, &destination, &worker_monitor)
            };
            match result {
                Ok(()) => completed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted && loaf_core::fsops::Monitor::cancelled(&worker_monitor) => break,
                Err(error) => {
                    failed += 1;
                    if first_error.is_none() {
                        first_error = Some(format!("{}: {error}", source.display()));
                    }
                }
            }
        }
        let outcome = if loaf_core::fsops::Monitor::cancelled(&worker_monitor) { "cancelled" } else { "finished" };
        let _ = sender.send((outcome, total_bytes, measured.count, completed, failed, skipped, first_error));
    });

    let progress_window = gtk::Window::builder()
        .title(if is_move { "Moving files" } else { "Copying files" })
        .default_width(420)
        .modal(true)
        .deletable(false)
        .build();
    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    progress_box.set_margin_top(18);
    progress_box.set_margin_bottom(18);
    progress_box.set_margin_start(18);
    progress_box.set_margin_end(18);
    let progress_title = gtk::Label::new(Some(&format!(
        "{} {total} item(s) to {}",
        if is_move { "Moving" } else { "Copying" },
        destination_dir.display()
    )));
    progress_title.set_xalign(0.0);
    progress_title.set_wrap(true);
    let progress_detail = gtk::Label::new(Some("Preparing transfer…"));
    progress_detail.set_xalign(0.0);
    progress_detail.add_css_class("dim-label");
    let progress_bar = gtk::ProgressBar::new();
    progress_bar.set_show_text(true);
    progress_bar.set_text(Some("Preparing…"));
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.set_halign(gtk::Align::End);
    let pause_button = gtk::Button::with_label("Pause");
    let cancel_button = gtk::Button::with_label("Cancel");
    controls.append(&pause_button);
    controls.append(&cancel_button);
    progress_box.append(&progress_title);
    progress_box.append(&progress_detail);
    progress_box.append(&progress_bar);
    progress_box.append(&controls);
    progress_window.set_child(Some(&progress_box));
    {
        let paused = monitor.paused.clone();
        pause_button.connect_clicked(move |button| {
            let now_paused = !paused.load(std::sync::atomic::Ordering::Relaxed);
            paused.store(now_paused, std::sync::atomic::Ordering::Relaxed);
            button.set_label(if now_paused { "Resume" } else { "Pause" });
        });
    }
    {
        let cancelled = monitor.cancelled.clone();
        let paused = monitor.paused.clone();
        let pause_button = pause_button.clone();
        cancel_button.connect_clicked(move |button| {
            paused.store(false, std::sync::atomic::Ordering::Relaxed);
            pause_button.set_sensitive(false);
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            button.set_sensitive(false);
            button.set_label("Cancelling…");
        });
    }
    progress_window.present();

    let source_nav = source_nav.clone();
    let target_nav = target_nav.clone();
    let source_list = source_list.clone();
    let target_list = target_list.clone();
    let source_location = source_location.clone();
    let target_location = target_location.clone();
    let source_status = source_status.clone();
    let target_status = target_status.clone();
    let bytes_done = monitor.bytes_done.clone();
    let current = monitor.current.clone();
    let cancelled = monitor.cancelled.clone();
    let monitor_paused = monitor.paused.clone();
    let mut total_bytes = None::<u64>;
    let mut measurement_warning = None::<String>;
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        let done = bytes_done.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(total) = total_bytes {
            if total > 0 {
                progress_bar.set_fraction((done as f64 / total as f64).clamp(0.0, 0.99));
                progress_bar.set_text(Some(&format!(
                    "{} / {}",
                    format_size(done.min(total)),
                    format_size(total)
                )));
            } else {
                progress_bar.set_fraction(0.0);
                progress_bar.set_text(Some("Processing files…"));
            }
            let name = current.lock().ok().map(|v| v.clone()).unwrap_or_default();
            if name.is_empty() {
                progress_detail.set_text("Processing files…");
            } else {
                progress_detail.set_text(&format!("Current item: {name}"));
            }
        }
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            progress_detail.set_text("Cancelling safely and cleaning up incomplete copies…");
        } else if monitor_paused.load(std::sync::atomic::Ordering::Relaxed) {
            progress_detail.set_text("Paused");
        }
        match receiver.try_recv() {
            Ok(("measured", bytes, _count, _, _, _, warning)) => {
                total_bytes = Some(bytes);
                measurement_warning = warning;
                progress_detail.set_text(measurement_warning.as_deref().unwrap_or("Transfer in progress…"));
                if bytes == 0 {
                    progress_bar.set_pulse_step(0.08);
                    progress_bar.pulse();
                    progress_bar.set_text(Some("Processing files…"));
                }
                gtk::glib::ControlFlow::Continue
            }
            Ok((outcome, _bytes, _count, completed, failed, skipped, first_error)) => {
                if is_move {
                    for (source, destination) in &icon_transfers {
                        if !source.exists() && destination.exists() {
                            let _ = move_custom_icon_mapping(source, destination);
                        }
                    }
                }
                // A failed or cancelled operation can still leave recoverable
                // filesystem changes (for example, cleanup itself may fail).
                // Refresh both affected panes after every completed attempt,
                // not only after an item was counted as successful.
                let target_path = target_nav.borrow().current.clone();
                populate_files(&target_list, &target_path, &target_nav, &target_location, &target_status);
                if is_move {
                    let source_path = source_nav.borrow().current.clone();
                    populate_files(&source_list, &source_path, &source_nav, &source_location, &source_status);
                }
                let first_error = first_error.or(measurement_warning.clone());
                let verb = if is_move { "Moved" } else { "Copied" };
                let summary = if outcome == "cancelled" {
                    format!("{verb} {completed} item(s) before cancellation; {failed} failed, {skipped} skipped")
                } else if failed == 0 && skipped == 0 {
                    format!("{verb} {completed} item(s) to the other pane")
                } else {
                    format!("{verb} {completed} of {selected_count} selected item(s); {failed} failed, {skipped} skipped")
                };
                if let Some(error) = first_error {
                    source_status.set_text(&format!("{summary}. First error: {error}"));
                } else {
                    source_status.set_text(&summary);
                }
                progress_window.close();
                gtk::glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                if total_bytes == Some(0) {
                    progress_bar.pulse();
                }
                gtk::glib::ControlFlow::Continue
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                source_status.set_text("The file operation stopped unexpectedly");
                progress_window.close();
                gtk::glib::ControlFlow::Break
            }
        }
    });
}
fn entry_path(current: &Path, stored: &str) -> PathBuf {
    let path = Path::new(stored);
    if stored.starts_with("archive://") {
        path.to_path_buf()
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        current.join(path)
    }
}

fn build_saved_search_menu(on_apply: Rc<dyn Fn(SavedSearch)>) -> gtk::Button {
    let button = gtk::Button::with_label("Saved Searches");
    button.set_tooltip_text(Some("Open or delete a saved search"));
    let popover = gtk::Popover::new();
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 6);
    panel.set_margin_top(8);
    panel.set_margin_bottom(8);
    panel.set_margin_start(8);
    panel.set_margin_end(8);
    popover.set_child(Some(&panel));
    popover.set_parent(&button);
    let popover_ref = popover.clone();
    button.connect_clicked(move |_| {
        while let Some(child) = panel.first_child() {
            panel.remove(&child);
        }
        let saved = load_saved_searches();
        if saved.is_empty() {
            let empty = gtk::Label::new(Some("No saved searches yet"));
            empty.add_css_class("dim-label");
            panel.append(&empty);
        } else {
            for search in saved {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let apply = gtk::Button::with_label(&search.name);
                apply.set_hexpand(true);
                apply.set_halign(gtk::Align::Fill);
                apply.add_css_class("flat");
                let delete = gtk::Button::with_label("×");
                delete.set_tooltip_text(Some("Delete saved search"));
                delete.add_css_class("flat");
                let callback = on_apply.clone();
                let search_for_apply = search.clone();
                let popover_for_apply = popover_ref.clone();
                apply.connect_clicked(move |_| {
                    callback(search_for_apply.clone());
                    popover_for_apply.popdown();
                });
                let name = search.name.clone();
                let popover_for_delete = popover_ref.clone();
                delete.connect_clicked(move |_| {
                    if let Err(error) = delete_saved_search(&name) {
                        eprintln!("Could not delete saved search: {error}");
                    }
                    popover_for_delete.popdown();
                });
                row.append(&apply);
                row.append(&delete);
                panel.append(&row);
            }
        }
        popover_ref.popup();
    });
    button
}

fn show_save_search_dialog(
    parent: &gtk::Window,
    search: SavedSearch,
    status: &gtk::Label,
) {
    let dialog = gtk::Dialog::builder()
        .transient_for(parent)
        .modal(true)
        .title("Save Search")
        .default_width(400)
        .build();
    dialog.add_button("Cancel", gtk::ResponseType::Cancel);
    dialog.add_button("Save", gtk::ResponseType::Accept);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
    content.set_margin_top(14);
    content.set_margin_bottom(14);
    content.set_margin_start(16);
    content.set_margin_end(16);
    content.append(&gtk::Label::new(Some("Name this search so you can reuse its query and filters.")));
    let name = gtk::Entry::builder()
        .placeholder_text("Search name")
        .text(&search.name)
        .build();
    content.append(&name);
    dialog.content_area().append(&content);
    let status = status.clone();
    dialog.connect_response(move |dialog, response| {
        if response == gtk::ResponseType::Accept {
            let name_text = name.text().trim().to_string();
            if name_text.is_empty() {
                status.set_text("Enter a name for the saved search");
                return;
            }
            let mut search = search.clone();
            search.name = name_text;
            match save_search(search) {
                Ok(()) => status.set_text("Search saved"),
                Err(error) => status.set_text(&format!("Could not save search: {error}")),
            }
        }
        dialog.close();
    });
    dialog.present();
}

fn build_search_options() -> (
    gtk::Button,
    gtk::DropDown,
    gtk::Entry,
    gtk::Entry,
    gtk::Entry,
    gtk::Entry,
    gtk::CheckButton,
    gtk::CheckButton,
) {
    let button = gtk::Button::with_label("Options");
    button.set_tooltip_text(Some("Filter by item type, size, case sensitivity or regular expression"));
    let popover = gtk::Popover::new();
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
    panel.set_margin_top(12);
    panel.set_margin_bottom(12);
    panel.set_margin_start(12);
    panel.set_margin_end(12);
    let kind = gtk::DropDown::from_strings(&["Any type", "Files only", "Folders only"]);
    let min_size = gtk::Entry::builder().placeholder_text("Minimum size (bytes)").build();
    let max_size = gtk::Entry::builder().placeholder_text("Maximum size (bytes)").build();
    let after_date = gtk::Entry::builder().placeholder_text("Modified after (YYYY-MM-DD)").build();
    let before_date = gtk::Entry::builder().placeholder_text("Modified before (YYYY-MM-DD)").build();
    let case_sensitive = gtk::CheckButton::with_label("Case sensitive");
    let regex = gtk::CheckButton::with_label("Regular expression");
    panel.append(&gtk::Label::new(Some("Item type")));
    panel.append(&kind);
    panel.append(&min_size);
    panel.append(&max_size);
    panel.append(&after_date);
    panel.append(&before_date);
    panel.append(&case_sensitive);
    panel.append(&regex);
    popover.set_child(Some(&panel));
    popover.set_parent(&button);
    let popover_weak = popover.downgrade();
    button.connect_clicked(move |_| {
        if let Some(popover) = popover_weak.upgrade() {
            popover.popup();
        }
    });
    (button, kind, min_size, max_size, after_date, before_date, case_sensitive, regex)
}

fn parse_search_size(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let split = value.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(value.len());
    let (number, suffix) = value.split_at(split);
    let amount = number.parse::<f64>().ok()?;
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    let multiplier = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1f64,
        "k" | "kb" | "kib" => 1024f64,
        "m" | "mb" | "mib" => 1024f64.powi(2),
        "g" | "gb" | "gib" => 1024f64.powi(3),
        "t" | "tb" | "tib" => 1024f64.powi(4),
        "p" | "pb" | "pib" => 1024f64.powi(5),
        _ => return None,
    };
    let bytes = amount * multiplier;
    (bytes <= u64::MAX as f64).then_some(bytes.round() as u64)
}

fn parse_search_date(value: &str) -> Option<i64> {
    let mut parts = value.trim().split('-');
    let year = parts.next()?.parse::<i32>().ok()?;
    let month = parts.next()?.parse::<u32>().ok()?;
    let day = parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day == 0 || day > days_in_month {
        return None;
    }
    Some(listing::days_from_civil(year, month, day).saturating_mul(86_400))
}

fn search_criteria(
    kind: &gtk::DropDown,
    min_size: &gtk::Entry,
    max_size: &gtk::Entry,
    after_date: &gtk::Entry,
    before_date: &gtk::Entry,
    case_sensitive: &gtk::CheckButton,
    regex: &gtk::CheckButton,
) -> loaf_core::search::Criteria {
    loaf_core::search::Criteria {
        min_size: parse_search_size(&min_size.text()),
        max_size: parse_search_size(&max_size.text()),
        modified_after: parse_search_date(&after_date.text()),
        modified_before: parse_search_date(&before_date.text()).map(|value| value + 86_399),
        kind: match kind.selected() {
            1 => "files".into(),
            2 => "folders".into(),
            _ => "any".into(),
        },
        case_sensitive: case_sensitive.is_active(),
        regex: regex.is_active(),
        ..Default::default()
    }
}

fn start_recursive_search(
    query: &str,
    show_hidden: bool,
    contents: bool,
    criteria: loaf_core::search::Criteria,
    root_override: Option<PathBuf>,
    nav: &Rc<RefCell<Navigation>>,
    list: &gtk::ListBox,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    if query.trim().is_empty() && !criteria.narrows() {
        status.set_text("Enter a search term or choose a search filter");
        return;
    }
    if root_override.is_none() && (nav.borrow().current.to_string_lossy().starts_with("archive://") || nav.borrow().current == Path::new("recent://") || nav.borrow().current == Path::new("starred://")) {
        status.set_text("Recursive search is not available in virtual views");
        return;
    }
    let root = root_override.unwrap_or_else(|| nav.borrow().current.clone());
    // The recursive engine already applies the query, including content
    // matches whose filenames do not contain it. Do not apply the local
    // filename-only filter a second time to those results.
    {
        let mut state = nav.borrow_mut();
        state.view.set_filter("");
        state.directory_monitor = None;
        state.recursive_search_active = true;
    }
    let request_id = NEXT_LOAD_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let generation = nav.borrow().scan_generation.clone();
    generation.store(request_id, std::sync::atomic::Ordering::Relaxed);
    let query_text = query.to_string();
    let ranking_query = query_text.to_lowercase();
    let ranking_root = root.clone();
    let (sender, receiver) = std::sync::mpsc::channel::<Option<Vec<listing::Entry>>>();
    status.set_text("Searching…");
    std::thread::spawn(move || {
        let request = loaf_core::search::Query {
            text: query_text,
            root,
            show_hidden,
            contents,
            max_results: 10_000,
        };
        loaf_core::search::run_with(
            &request,
            &criteria,
            &|| generation.load(std::sync::atomic::Ordering::Relaxed) != request_id,
            &mut |batch| {
                let _ = sender.send(Some(batch));
            },
        );
        let _ = sender.send(None);
    });

    let nav = nav.clone();
    let list = list.clone();
    let location = location.clone();
    let status = status.clone();
    let mut results: Vec<listing::Entry> = Vec::new();
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(45), move || {
        loop {
            match receiver.try_recv() {
                Ok(Some(batch)) => {
                    if nav.borrow().scan_generation.load(std::sync::atomic::Ordering::Relaxed) != request_id {
                        return gtk::glib::ControlFlow::Break;
                    }
                    results.extend(batch);
                    let now = loaf_core::util::now_secs();
                    results.sort_by_cached_key(|entry| (
                        std::cmp::Reverse(loaf_core::search::relevance(
                            Some(&ranking_root),
                            &ranking_query,
                            entry,
                            now,
                        )),
                        entry.name_lower.clone(),
                        entry.path.clone(),
                    ));
                    render_files(&list, results.clone(), &nav, &location, &status);
                    status.set_text(&format!("Searching… {} result(s)", results.len()));
                }
                Ok(None) => {
                    if nav.borrow().scan_generation.load(std::sync::atomic::Ordering::Relaxed) == request_id {
                        status.set_text(&format!("Search complete — {} result(s)", results.len()));
                    }
                    return gtk::glib::ControlFlow::Break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    return gtk::glib::ControlFlow::Continue;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    status.set_text("Search stopped unexpectedly");
                    return gtk::glib::ControlFlow::Break;
                }
            }
        }
    });
}

fn append_sidebar_place(
    sidebar: &gtk::ListBox,
    location: &gtk::Entry,
    icon: &str,
    title: &str,
    path: &Path,
    is_bookmark: bool,
) {
    let row = gtk::ListBoxRow::new();
    row.set_tooltip_text(Some(&path.to_string_lossy()));
    let item = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    item.set_margin_top(7);
    item.set_margin_bottom(7);
    item.set_margin_start(10);
    item.set_margin_end(10);
    if let Some(glyph) = phosphor_icon_label(icon, 20) {
        item.append(&glyph);
    } else {
        item.append(&gtk::Image::from_icon_name(icon));
    }
    let place_label = gtk::Label::new(Some(title));
    place_label.set_xalign(0.0);
    place_label.set_hexpand(true);
    item.append(&place_label);
    let button = gtk::Button::new();
    button.set_hexpand(true);
    button.set_halign(gtk::Align::Fill);
    button.set_child(Some(&item));
    button.add_css_class("flat");
    row.set_child(Some(&button));
    sidebar.append(&row);
    let location = location.clone();
    let bookmark_path = path.to_path_buf();
    let path = path.to_path_buf();
    button.connect_clicked(move |_| {
        location.set_text(&path.to_string_lossy());
        location.emit_activate();
    });
    if is_bookmark {
        let popover = gtk::Popover::new();
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 4);
        menu.set_margin_top(6);
        menu.set_margin_bottom(6);
        menu.set_margin_start(6);
        menu.set_margin_end(6);
        let remove = gtk::Button::with_label("Remove Bookmark");
        remove.add_css_class("flat");
        menu.append(&remove);
        popover.set_child(Some(&menu));
        popover.set_parent(&row);
        let row_weak = row.downgrade();
        let popover_weak = popover.downgrade();
        remove.connect_clicked(move |_| {
            match loaf_core::xdg::remove_bookmark(&bookmark_path) {
                Ok(()) => {
                    if let Some(row) = row_weak.upgrade() {
                        if let Some(parent) = row.parent().and_downcast::<gtk::ListBox>() {
                            parent.remove(&row);
                        }
                    }
                }
                Err(_) => {}
            }
            if let Some(popover) = popover_weak.upgrade() {
                popover.popdown();
            }
        });
        let gesture = gtk::GestureClick::new();
        gesture.set_button(3);
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
        let popover_weak = popover.downgrade();
        gesture.connect_pressed(move |_, _, _, _| {
            if let Some(popover) = popover_weak.upgrade() {
                popover.popup();
            }
        });
        row.add_controller(gesture);
    }
}

fn format_relative_time(timestamp: std::time::SystemTime, now: std::time::SystemTime) -> String {
    let (future, elapsed) = match now.duration_since(timestamp) {
        Ok(age) => (false, age),
        Err(error) => (true, error.duration()),
    };
    let seconds = elapsed.as_secs();
    let (amount, unit) = if seconds < 60 {
        return if future { "in a moment".into() } else { "just now".into() };
    } else if seconds < 3_600 {
        (seconds / 60, "min")
    } else if seconds < 86_400 {
        (seconds / 3_600, "hr")
    } else if seconds < 7 * 86_400 {
        (seconds / 86_400, "day")
    } else if seconds < 30 * 86_400 {
        (seconds / (7 * 86_400), "week")
    } else if seconds < 365 * 86_400 {
        (seconds / (30 * 86_400), "month")
    } else {
        (seconds / (365 * 86_400), "year")
    };
    let plural = if amount == 1 { "" } else { "s" };
    if future {
        format!("in {amount} {unit}{plural}")
    } else {
        format!("{amount} {unit}{plural} ago")
    }
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_preview_children_filter_to_direct_members_and_sort_directories_first() {
        use loaf_core::archive::Entry;
        let entries = vec![
            Entry { path: "root/zeta.txt".into(), is_dir: false, size: 1, modified: String::new() },
            Entry { path: "root/nested/inside.txt".into(), is_dir: false, size: 1, modified: String::new() },
            Entry { path: "root/Alpha".into(), is_dir: true, size: 0, modified: String::new() },
            Entry { path: "root/beta.txt".into(), is_dir: false, size: 2, modified: String::new() },
            Entry { path: "root/alpha.txt".into(), is_dir: false, size: 3, modified: String::new() },
            Entry { path: "outside.txt".into(), is_dir: false, size: 4, modified: String::new() },
        ];
        let visible = archive_preview_children(&entries, "root");
        let names: Vec<_> = visible.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(names, vec!["root/Alpha", "root/alpha.txt", "root/beta.txt", "root/zeta.txt"]);
        assert!(visible[0].is_dir);
        assert!(!visible.iter().any(|entry| entry.path.contains("inside.txt")));
    }

    #[test]
    fn archive_preview_children_accept_root_and_normalize_slashes() {
        use loaf_core::archive::Entry;
        let entries = vec![
            Entry { path: "folder/file.txt".into(), is_dir: false, size: 1, modified: String::new() },
            Entry { path: "top.txt".into(), is_dir: false, size: 2, modified: String::new() },
        ];
        assert_eq!(archive_preview_children(&entries, "").len(), 1);
        assert_eq!(archive_preview_children(&entries, "/folder/").len(), 1);
    }

    #[test]
    fn pdf_text_search_returns_matching_page_numbers_case_insensitively() {
        let text = "first PAGE\u{000c}Second page has Needle\u{000c}needle again\u{000c}";
        assert_eq!(pdf_matching_pages(text, "needle"), vec![2, 3]);
        assert_eq!(pdf_matching_pages(text, " FIRST "), vec![1]);
        assert!(pdf_matching_pages(text, "missing").is_empty());
        assert!(pdf_matching_pages(text, "   ").is_empty());
    }

    #[test]
    fn pdf_match_navigation_wraps_in_both_directions() {
        assert_eq!(pdf_match_index_after_move(0, 3, -1), 2);
        assert_eq!(pdf_match_index_after_move(2, 3, 1), 0);
        assert_eq!(pdf_match_index_after_move(1, 3, 1), 2);
        assert_eq!(pdf_match_index_after_move(0, 0, 1), 0);
    }

    #[test]
    fn media_duration_formats_hours_minutes_and_invalid_values() {
        assert_eq!(format_media_duration(0.0), "0:00");
        assert_eq!(format_media_duration(65.4), "1:05");
        assert_eq!(format_media_duration(3661.0), "1:01:01");
        assert_eq!(format_media_duration(f64::NAN), "");
        assert_eq!(format_media_duration(-1.0), "");
    }

    #[test]
    fn audio_artwork_cache_path_is_stable_and_namespaced() {
        let first = audio_artwork_cache_path(Path::new("/tmp/example.flac"));
        let second = audio_artwork_cache_path(Path::new("/tmp/example.flac"));
        assert_eq!(first, second);
        assert!(first.to_string_lossy().contains("loaf-gtk-audio-artwork"));
        assert!(first.extension().is_some_and(|extension| extension == "jpg"));
    }

    #[test]
    fn pdf_page_jump_clamps_invalid_and_out_of_range_values() {
        assert_eq!(pdf_clamp_page_number(-4, 12), 1);
        assert_eq!(pdf_clamp_page_number(1, 12), 1);
        assert_eq!(pdf_clamp_page_number(7, 12), 7);
        assert_eq!(pdf_clamp_page_number(99, 12), 12);
        assert_eq!(pdf_clamp_page_number(99, 0), 99);
    }

    #[test]
    fn pdf_fit_width_respects_rendering_bounds_and_viewport_gutter() {
        assert_eq!(pdf_fit_width_render_size(640), 700);
        assert_eq!(pdf_fit_width_render_size(1032), 1000);
        assert_eq!(pdf_fit_width_render_size(5000), 2800);
    }

    #[test]
    fn pdf_page_cache_is_scoped_by_source_and_page() {
        let first = pdf_cache_path(Path::new("/tmp/loaf-first.pdf"), 1, 1400);
        assert_eq!(first, pdf_cache_path(Path::new("/tmp/loaf-first.pdf"), 1, 1400));
        assert_ne!(first, pdf_cache_path(Path::new("/tmp/loaf-first.pdf"), 2, 1400));
        assert_ne!(first, pdf_cache_path(Path::new("/tmp/loaf-second.pdf"), 1, 1400));
        assert!(first.ends_with("page-1-1400.png"));
        assert_ne!(first, pdf_cache_path(Path::new("/tmp/loaf-first.pdf"), 1, 2100));
    }

    #[test]
    fn office_preview_extension_coverage_matches_common_formats() {
        for extension in ["docx", "odt", "rtf", "pptx", "odp", "xlsx", "ods"] {
            assert!(is_office_preview_extension(extension), "missing {extension}");
        }
        for extension in ["pdf", "epub", "mp3", "rs", "unknown"] {
            assert!(!is_office_preview_extension(extension), "unexpected {extension}");
        }
    }

    #[test]
    fn epub_inline_css_is_sanitized_into_supported_pango_styles() {
        let markup = epub_html_to_pango("<span style=\"color:#123456;background-color:#abcdef;font-weight:bold;font-style:italic;text-decoration:underline\">styled</span>");
        assert!(markup.contains("foreground=\"#123456\""));
        assert!(markup.contains("background=\"#abcdef\""));
        assert!(markup.contains("weight=\"bold\""));
        assert!(markup.contains("style=\"italic\""));
        assert!(markup.contains("underline=\"single\""));
        let unsafe_color = epub_html_to_pango("<span style=\"color:url(javascript:bad)\">plain</span>");
        assert!(!unsafe_color.contains("javascript:"));
    }

    #[test]
    fn epub_superscript_and_subscript_markup_is_preserved() {
        let markup = epub_html_to_pango("H<sup>2</sup>O and x<sub>1</sub>");
        assert!(markup.contains("<span rise=\"5000\" size=\"smaller\">2</span>"));
        assert!(markup.contains("<span rise=\"-3000\" size=\"smaller\">1</span>"));
    }

    #[test]
    fn epub_external_links_are_preserved_but_unsafe_schemes_are_not_activated() {
        let external = epub_html_to_pango("<p><a href=\"https://example.com/read?a=1&amp;b=2\">Read more</a></p>");
        assert!(external.contains("<a href=\"https://example.com/read?a=1&amp;b=2\">"));
        assert!(external.contains("</a>"));
        let javascript = epub_html_to_pango("<a href=\"javascript:alert(1)\">unsafe</a>");
        assert!(!javascript.contains("javascript:"));
        assert!(javascript.contains("<u>unsafe</u>"));
    }

    #[test]
    fn markdown_html_styles_are_converted_to_pango_markup() {
        assert_eq!(
            markdown_pango_markup("<span style=\"color:#123456;\">text</span>"),
            "<span foreground=\"#123456\">text</span>"
        );
        assert_eq!(
            markdown_pango_markup("<span style=\"background-color:#abcdef;\">mark</span>"),
            "<span background=\"#abcdef\">mark</span>"
        );
        assert_eq!(markdown_pango_markup("line<br>next"), "line\nnext");
    }

    #[test]
    #[test]
    fn text_quick_look_matches_qt_head_limit_and_binary_detection() {
        let sample = vec![b'a'; QUICK_LOOK_TEXT_BYTES as usize + 1];
        let (text, truncated) = decode_text_preview(&sample[..QUICK_LOOK_TEXT_BYTES as usize], QUICK_LOOK_TEXT_BYTES + 1).unwrap();
        assert_eq!(text.len(), QUICK_LOOK_TEXT_BYTES as usize);
        assert!(truncated);
        assert!(decode_text_preview(b"hello\0world", 11).is_err());
        let (text, truncated) = decode_text_preview(b"hello", 5).unwrap();
        assert_eq!(text, "hello");
        assert!(!truncated);
    }

        #[test]
    #[test]
    fn office_spreadsheet_column_headers_use_excel_notation() {
        assert_eq!(office_column_name(0), "A");
        assert_eq!(office_column_name(25), "Z");
        assert_eq!(office_column_name(26), "AA");
        assert_eq!(office_column_name(701), "ZZ");
        assert_eq!(office_column_name(702), "AAA");
    }

    fn office_spreadsheet_colors_only_accept_safe_hex_values() {
        assert_eq!(safe_office_color(&serde_json::json!("#123abc")), Some("#123abc"));
        assert_eq!(safe_office_color(&serde_json::json!("#12345678")), Some("#12345678"));
        assert_eq!(safe_office_color(&serde_json::json!("red")), None);
        assert_eq!(safe_office_color(&serde_json::json!("#fff")), None);
        assert_eq!(safe_office_color(&serde_json::json!("#123456; background: url(x)")), None);
    }


    fn epub_html_preview_preserves_rich_text_and_escapes_content() {
        let markup = epub_html_to_pango(
            "<h1>Chapter &amp; One</h1><p>Hello <strong>reader</strong> &lt;safe&gt;.</p><pre>let x = 1;</pre><img src=\"cover.jpg\" alt=\"Cover art\"/>"
        );
        assert!(markup.contains("<span size=\"xx-large\" weight=\"bold\">Chapter &amp; One</span>"));
        assert!(markup.contains("Hello <b>reader</b> &lt;safe&gt;."));
        assert!(markup.contains("<tt>let x = 1;</tt>"));
        assert!(markup.contains("[ Cover art ]"));
        assert!(!markup.contains("cover.jpg"));
        assert!(epub_html_to_pango("<p>&#8217; &#x2014; &amp;</p>").contains("’ — &amp;"));
    }

    #[test]
    fn epub_html_attribute_parser_handles_quoted_values() {
        assert_eq!(
            epub_html_attribute("img alt='A cover' src=\"cover image.jpg\"", "src").as_deref(),
            Some("cover image.jpg")
        );
    }

        #[test]
    fn epub_image_resolution_stays_inside_extracted_book() {
        let root = std::env::temp_dir().join(format!("loaf-epub-safe-{}", std::process::id()));
        let book = root.join("book");
        let text = book.join("OEBPS/text");
        let images = book.join("OEBPS/images");
        std::fs::create_dir_all(book.join("META-INF")).unwrap();
        std::fs::create_dir_all(&text).unwrap();
        std::fs::create_dir_all(&images).unwrap();
        std::fs::write(text.join("chapter.xhtml"), "<body/>").unwrap();
        std::fs::write(images.join("cover.jpg"), b"image").unwrap();
        std::fs::write(root.join("escape.jpg"), b"outside").unwrap();
        let chapter = text.join("chapter.xhtml");
        assert_eq!(
            resolve_epub_image_path(&chapter, "../images/cover.jpg"),
            Some(images.join("cover.jpg").canonicalize().unwrap())
        );
        assert!(resolve_epub_image_path(&chapter, "../../../escape.jpg").is_none());
        assert!(resolve_epub_image_path(&chapter, "https://example.com/cover.jpg").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }



    #[test]
    fn quick_look_highlighting_recognizes_language_tokens_and_unicode_offsets() {
        let source = "let café = \"hello\"; // note\n42";
        let spans = code_highlight_spans(source, "rust");
        assert!(spans.contains(&(0, 3, "keyword")));
        assert!(spans.contains(&(11, 18, "string")));
        assert!(spans.iter().any(|(_, _, kind)| *kind == "comment"));
        assert!(spans.iter().any(|(_, _, kind)| *kind == "number"));
        let python = code_highlight_spans("value = 1 # comment", "python");
        assert!(python.iter().any(|(_, _, kind)| *kind == "comment"));
    }

        #[test]
    fn quick_look_highlighting_handles_rust_lifetimes_and_sql_comments() {
        let rust = code_highlight_spans("fn borrow<'a>(value: &'a str) { let count = 2; }", "rust");
        assert!(rust.iter().any(|(start, end, kind)| *kind == "keyword"
            && "fn borrow<'a>(value: &'a str) { let count = 2; }".chars().collect::<Vec<_>>()[*start..*end] == ['l','e','t']));
        assert!(rust.iter().any(|(_, _, kind)| *kind == "number"));
        let sql = code_highlight_spans("SELECT 1 -- note\nFROM files", "sql");
        assert!(sql.iter().any(|(_, _, kind)| *kind == "comment"));
        assert_eq!(preview_code_language("Main.kt"), "java");
        assert_eq!(preview_code_language("Dockerfile"), "shell");
    }





    #[test]
    fn sunburst_hit_testing_uses_chart_angles_and_ignores_hole() {
        let values = vec![
            ("top".to_string(), 50),
            ("right".to_string(), 25),
            ("bottom".to_string(), 25),
        ];
        let (w, h) = (280.0, 280.0);
        let cx = w / 2.0;
        let cy = h / 2.0;
        let radius = 100.0;
        assert_eq!(sunburst_segment_at(&values, cx, cy - radius, w, h), Some(0));
        assert_eq!(sunburst_segment_at(&values, cx + radius, cy, w, h), Some(0));
        assert_eq!(sunburst_segment_at(&values, cx, cy + radius, w, h), Some(1));
        assert_eq!(sunburst_segment_at(&values, cx, cy, w, h), None);
        assert_eq!(sunburst_segment_at(&values, 0.0, 0.0, w, h), None);
    }

    #[test]
    fn sunburst_hit_testing_skips_zero_sized_segments() {
        let values = vec![
            ("empty".to_string(), 0),
            ("used".to_string(), 100),
            ("also-empty".to_string(), 0),
        ];
        assert_eq!(sunburst_segment_at(&values, 140.0, 40.0, 280.0, 280.0), Some(1));
        assert_eq!(sunburst_segment_at(&[], 140.0, 40.0, 280.0, 280.0), None);
        assert_eq!(sunburst_segment_at(&values, f64::NAN, 40.0, 280.0, 280.0), None);
    }

    #[test]
    fn relative_time_formats_past_and_future_boundaries() {
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(2_000_000_000);
        assert_eq!(format_relative_time(now - std::time::Duration::from_secs(20), now), "just now");
        assert_eq!(format_relative_time(now - std::time::Duration::from_secs(120), now), "2 mins ago");
        assert_eq!(format_relative_time(now - std::time::Duration::from_secs(7_200), now), "2 hrs ago");
        assert_eq!(format_relative_time(now - std::time::Duration::from_secs(2 * 86_400), now), "2 days ago");
        assert_eq!(format_relative_time(now + std::time::Duration::from_secs(120), now), "in 2 mins");
    }

    #[test]
    fn new_file_name_validation_rejects_paths_and_special_components() {
        for invalid in ["", ".", "..", "nested/file.txt", r"nested\\file.txt", "bad\0name"] {
            assert!(!valid_new_file_name(invalid), "accepted invalid name: {invalid:?}");
        }
        for valid in ["notes.txt", "name with spaces.md", "বাংলা.txt", ".hidden"] {
            assert!(valid_new_file_name(valid), "rejected valid name: {valid:?}");
        }
    }

    #[test]
    fn parses_search_size_units_and_fractional_values() {
        assert_eq!(parse_search_size("1024"), Some(1024));
        assert_eq!(parse_search_size("1.5 MB"), Some(1_572_864));
        assert_eq!(parse_search_size("2GiB"), Some(2 * 1024u64.pow(3)));
        assert_eq!(parse_search_size("1PB"), Some(1024u64.pow(5)));
        assert_eq!(parse_search_size("-1"), None);
        assert_eq!(parse_search_size("nonsense"), None);
    }

    #[test]
    fn parses_and_validates_iso_search_dates() {
        assert_eq!(parse_search_date("1970-01-01"), Some(0));
        assert_eq!(parse_search_date("1970-01-02"), Some(86_400));
        assert!(parse_search_date("2024-02-29").is_some());
        assert!(parse_search_date("2023-02-29").is_none());
        assert!(parse_search_date("2024-13-01").is_none());
        assert!(parse_search_date("2024-04-31").is_none());
    }

    #[test]
    fn recursive_search_paths_remain_absolute() {
        let root = Path::new("/home/test");
        assert_eq!(entry_path(root, "/tmp/result.txt"), PathBuf::from("/tmp/result.txt"));
        assert_eq!(entry_path(root, "child.txt"), PathBuf::from("/home/test/child.txt"));
    }

    #[test]
    fn batch_rename_pattern_preserves_extensions_and_numbers() {
        let items = vec![
            (PathBuf::from("/no-such-loaf-dir/alpha.txt"), "alpha.txt".to_string(), false),
            (PathBuf::from("/no-such-loaf-dir/beta.md"), "beta.md".to_string(), false),
        ];
        let (pairs, preview) = batch_rename_preview(
            &items, 1, "", "", "[name] ###", 7, 0, false, false,
        ).unwrap();
        assert_eq!(pairs[0].1.file_name().unwrap(), "alpha 007.txt");
        assert_eq!(pairs[1].1.file_name().unwrap(), "beta 008.md");
        assert!(preview.contains("alpha 007.txt"));
    }

    #[test]
    fn batch_rename_supports_regex_and_case_conversion() {
        let items = vec![
            (PathBuf::from("/no-such-loaf-dir/clip12.mp4"), "clip12.mp4".to_string(), false),
        ];
        let (pairs, _) = batch_rename_preview(
            &items, 0, r"clip(\d+)", "video-$1", "", 1, 0, true, true,
        ).unwrap();
        assert_eq!(pairs[0].1.file_name().unwrap(), "video-12.mp4");

        let (pairs, _) = batch_rename_preview(
            &items, 2, "", "", "", 1, 1, false, false,
        ).unwrap();
        assert_eq!(pairs[0].1.file_name().unwrap(), "CLIP12.mp4");
    }

    #[test]
    fn batch_rename_rejects_duplicate_preview_targets() {
        let items = vec![
            (PathBuf::from("/no-such-loaf-dir/alpha.txt"), "alpha.txt".to_string(), false),
            (PathBuf::from("/no-such-loaf-dir/beta.txt"), "beta.txt".to_string(), false),
        ];
        assert!(batch_rename_preview(
            &items, 1, "", "", "same", 1, 0, false, false,
        ).is_err());
    }

    #[test]
    fn saved_searches_round_trip_all_criteria() {
        let saved = SavedSearch {
            name: "Large videos".into(),
            query: "*.mkv".into(),
            show_hidden: true,
            contents: false,
            kind: 1,
            min_size: "1.5 GB".into(),
            max_size: String::new(),
            after_date: "2025-01-01".into(),
            before_date: String::new(),
            case_sensitive: true,
            regex: false,
        };
        let json = serde_json::to_string(&saved).unwrap();
        let decoded: SavedSearch = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.name, saved.name);
        assert_eq!(decoded.query, saved.query);
        assert_eq!(decoded.min_size, saved.min_size);
        assert_eq!(decoded.after_date, saved.after_date);
        assert_eq!(decoded.kind, saved.kind);
        assert!(decoded.show_hidden && decoded.case_sensitive);
    }

    #[test]
    fn archive_virtual_paths_round_trip_with_encoded_file_uris() {
        let archive = PathBuf::from("/tmp/a file #1.zip");
        let root = archive_root_uri(&archive);
        assert_eq!(parse_archive_location(&root), Some((archive.clone(), String::new())));
        let member = archive_member_uri(&archive, "nested/folder/file.txt", false);
        assert_eq!(
            parse_archive_location(&member),
            Some((archive.clone(), "nested/folder/file.txt".into()))
        );
        let directory = archive_member_uri(&archive, "nested/folder", true);
        assert!(directory.to_string_lossy().ends_with('/'));
        assert_eq!(
            parse_archive_location(&directory),
            Some((archive.clone(), "nested/folder".into()))
        );
        let parent = parent_location(&directory).unwrap();
        assert_eq!(
            parse_archive_location(&parent),
            Some((archive.clone(), "nested".into()))
        );
        assert!(parent_location(&root).is_none());
    }

    #[test]
    fn file_checksums_match_known_vectors() {
        let path = std::env::temp_dir().join(format!("loaf-checksum-{}", std::process::id()));
        std::fs::write(&path, b"abc").unwrap();
        let (md5, sha256) = calculate_file_checksums(&path).unwrap();
        assert_eq!(md5, "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn folder_size_does_not_follow_symlinks() {
        let root = std::env::temp_dir().join(format!("loaf-folder-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/data.bin"), b"12345").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("nested"), root.join("loop")).unwrap();
        let (bytes, files, directories, errors) = calculate_directory_size(&root);
        assert_eq!(bytes, 5);
        assert_eq!(files, 1);
        assert_eq!(directories, 1);
        assert_eq!(errors, 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn effective_uid_parser_uses_effective_not_real_uid() {
        let status = "Name:\ttest\nUid:\t1000\t1001\t1000\t1001\nGid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(effective_uid_from_proc_status(status), Some(1001));
        assert_eq!(effective_uid_from_proc_status("Name:\ttest\nGid:\t1000\n"), None);
    }

    #[test]
    fn recursive_permissions_skip_symbolic_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = std::env::temp_dir().join(format!("loaf-permissions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/file"), b"x").unwrap();
        let link = root.join("link");
        symlink(root.join("nested/file"), &link).unwrap();
        let (changed, _) = apply_permissions(&root, 0o700, true).unwrap();
        assert_eq!(changed, 3);
        assert_eq!(std::fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(root.join("nested/file")).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(std::fs::symlink_metadata(link).unwrap().file_type().is_symlink());
        let _ = std::fs::remove_dir_all(root);
    }
}


#[cfg(test)]
mod clipboard_tests {
    use super::*;

    #[test]
    fn parses_gnome_cut_clipboard_and_decodes_uris() {
        let parsed = parse_file_clipboard_payload(
            "x-special/gnome-copied-files",
            "cut\nfile:///tmp/My%20Folder\nfile:///tmp/second\n",
        ).expect("valid GNOME file clipboard");
        assert!(parsed.cut);
        assert_eq!(parsed.paths, vec![PathBuf::from("/tmp/My Folder"), PathBuf::from("/tmp/second")]);
    }

    #[test]
    fn parses_uri_list_as_copy_and_deduplicates_paths() {
        let parsed = parse_file_clipboard_payload(
            "text/uri-list",
            "# comment\r\nfile:///tmp/a\r\nfile:///tmp/a\r\nfile:///tmp/b\r\n",
        ).expect("valid URI list");
        assert!(!parsed.cut);
        assert_eq!(parsed.paths, vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
    }

    #[test]
    fn rejects_non_file_clipboard_data() {
        assert!(parse_file_clipboard_payload("x-special/gnome-copied-files", "move\nfile:///tmp/a\n").is_none());
        assert!(parse_file_clipboard_payload("text/uri-list", "https://example.com/file").is_none());
    }
}

#[cfg(test)]
mod template_menu_tests {
    use super::*;

    #[test]
    fn flattens_nested_template_and_script_paths_without_losing_context() {
        let items = vec![loaf_core::xdg::MenuFile {
            name: "Office".into(),
            path: "/tmp/Templates/Office".into(),
            children: vec![
                loaf_core::xdg::MenuFile {
                    name: "Report.odt".into(),
                    path: "/tmp/Templates/Office/Report.odt".into(),
                    children: Vec::new(),
                },
                loaf_core::xdg::MenuFile {
                    name: "Letters".into(),
                    path: "/tmp/Templates/Office/Letters".into(),
                    children: vec![loaf_core::xdg::MenuFile {
                        name: "Letter.odt".into(),
                        path: "/tmp/Templates/Office/Letters/Letter.odt".into(),
                        children: Vec::new(),
                    }],
                },
            ],
        }];
        let mut flattened = Vec::new();
        flatten_menu_files(&items, "", &mut flattened);
        assert_eq!(
            flattened,
            vec![
                ("Office / Report.odt".into(), PathBuf::from("/tmp/Templates/Office/Report.odt")),
                ("Office / Letters / Letter.odt".into(), PathBuf::from("/tmp/Templates/Office/Letters/Letter.odt")),
            ]
        );
    }
}


#[cfg(test)]
mod trash_selection_tests {
    use super::*;

    #[test]
    fn restore_uses_full_selection_when_clicked_item_is_selected() {
        let first = PathBuf::from("/trash/first");
        let second = PathBuf::from("/trash/second");
        assert_eq!(
            trash_action_paths(&first, &[first.clone(), second.clone()].into_iter().collect()),
            vec![first, second]
        );
    }

    #[test]
    fn restore_uses_only_clicked_item_when_it_is_outside_selection() {
        let clicked = PathBuf::from("/trash/clicked");
        let selected = PathBuf::from("/trash/selected");
        assert_eq!(
            trash_action_paths(&clicked, &[selected.clone()].into_iter().collect()),
            vec![clicked]
        );
    }

    #[test]
    fn restore_path_set_is_unique() {
        let first = PathBuf::from("/trash/first");
        assert_eq!(
            trash_action_paths(&first, &[first.clone()].into_iter().collect()),
            vec![first]
        );
    }
}

#[cfg(test)]
mod checksum_verification_tests {
    use super::*;

    #[test]
    fn accepts_md5_and_sha256_case_insensitively() {
        assert!(checksum_matches("900150983cd24fb0d6963f7d28e17f72",
            "900150983cd24fb0d6963f7d28e17f72", "ba7816bf8f01cfea"));
        assert!(checksum_matches(" BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD ",
            "900150983cd24fb0d6963f7d28e17f72", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    }

    #[test]
    fn rejects_empty_and_mismatched_hashes() {
        assert!(!checksum_matches("", "abc", "def"));
        assert!(!checksum_matches("  ", "abc", "def"));
        assert!(!checksum_matches("abcd", "abc", "def"));
    }

    #[test]
    fn groups_exif_and_ffprobe_metadata_by_media_category() {
        let exif = r#"[{"EXIF:Make":"Canon","EXIF:Model":"EOS R5","EXIF:ImageWidth":6000,"EXIF:ImageHeight":4000,"EXIF:ISO":400}]"#;
        let probe = r#"{"format":{"duration":"12.5","bit_rate":"2500000","tags":{"title":"Demo clip","artist":"Test Artist"}},"streams":[{"codec_type":"video","codec_name":"h264","width":1920,"height":1080,"avg_frame_rate":"30000/1001"},{"codec_type":"audio","codec_name":"aac"}]}"#;
        let groups = collect_media_metadata_from_json(exif, probe);
        let photo = &groups.iter().find(|(name, _)| name == "Camera & Photo").unwrap().1;
        assert!(photo.iter().any(|(label, value)| label == "Camera Make" && value == "Canon"));
        assert!(photo.iter().any(|(label, value)| label == "Dimensions" && value == "6000 × 4000"));
        let media = &groups.iter().find(|(name, _)| name == "Audio & Video").unwrap().1;
        assert!(media.iter().any(|(label, value)| label == "Duration" && value == "12.5 s"));
        assert!(media.iter().any(|(label, value)| label == "Artist" && value == "Test Artist"));
        assert!(media.iter().any(|(label, value)| label == "Video Codec" && value == "h264"));
        assert!(media.iter().any(|(label, value)| label == "Audio Codec" && value == "aac"));
    }

    #[cfg(unix)]
    #[test]
    fn folder_breakdown_deduplicates_hardlinks_and_skips_symlinks() {
        use std::os::unix::fs::{symlink, MetadataExt};
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("loaf-breakdown-{}-{unique}", std::process::id()));
        let nested = root.join("Nested");
        std::fs::create_dir_all(&nested).unwrap();
        let file = root.join("first.bin");
        let hard = nested.join("hard.bin");
        std::fs::write(&file, vec![7u8; 8192]).unwrap();
        std::fs::hard_link(&file, &hard).unwrap();
        symlink(&file, root.join("linked.bin")).unwrap();
        std::fs::write(nested.join("second.bin"), vec![8u8; 4096]).unwrap();
        let rows = calculate_directory_breakdown(&root);
        let expected_allocated = std::fs::metadata(&file).unwrap().blocks() * 512
            + std::fs::metadata(&root.join("Nested/second.bin")).unwrap().blocks() * 512;
        assert_eq!(rows.iter().map(|row| row.1).sum::<u64>(), 12_288);
        assert_eq!(rows.iter().map(|row| row.2).sum::<u64>(), expected_allocated);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.0 == "first.bin"));
        assert!(rows.iter().any(|row| row.0 == "Nested"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn file_type_icon_keys_group_common_formats_and_keep_unknown_extensions_distinct() {
        assert_eq!(file_type_icon_key(Path::new("/tmp/photo.JPEG"), false).as_deref(), Some("image"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/movie.mkv"), false).as_deref(), Some("video"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/book.pdf"), false).as_deref(), Some("pdf"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/source.rs"), false).as_deref(), Some("code"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/typeface.woff2"), false).as_deref(), Some("font"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/book.epub"), false).as_deref(), Some("ebook"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/captions.vtt"), false).as_deref(), Some("subtitle"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/disk.qcow2"), false).as_deref(), Some("disk-image"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/data.xyz"), false).as_deref(), Some("extension:xyz"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/folder"), true).as_deref(), Some("folder"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/README"), false).as_deref(), Some("text"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/Makefile"), false).as_deref(), Some("code"));
        assert_eq!(file_type_icon_key(Path::new("/tmp/.gitignore"), false).as_deref(), Some("code"));
    }

    #[test]
    fn phosphor_icon_specs_validate_glyph_weight_and_color() {
        assert!(parse_phosphor_icon_spec(r##"{"kind":"glyph","name":"house","color":"#5e5ce6","weight":"regular"}"##).is_some());
        assert!(parse_phosphor_icon_spec(r##"{"kind":"glyph","name":"house","color":"#ABCDEF","weight":"duotone"}"##).is_some());
        assert!(parse_phosphor_icon_spec(r##"{"kind":"glyph","name":"house","color":"#5e5ce6","weight":"ultra"}"##).is_none());
        assert!(parse_phosphor_icon_spec(r##"{"kind":"glyph","name":"house","color":"blue","weight":"regular"}"##).is_none());
        assert!(parse_phosphor_icon_spec(r##"{"kind":"glyph","name":"not-a-glyph","color":"#5e5ce6","weight":"regular"}"##).is_none());
        assert!(parse_phosphor_icon_spec(r##"{"kind":"theme","name":"house"}"##).is_none());
    }

    #[test]
    fn phosphor_markup_matches_qt_duotone_overlay_and_plain_glyph_rules() {
        let regular = r##"{"kind":"glyph","name":"house","weight":"regular","color":""}"##;
        let duo = r##"{"kind":"glyph","name":"house","weight":"duotone","color":"#abcdef"}"##;
        let plain = r##"{"kind":"glyph","name":"plus","weight":"duotone","color":""}"##;
        let regular_markup = phosphor_icon_markup(regular, 24).unwrap();
        let duo_markup = phosphor_icon_markup(duo, 24).unwrap();
        let plain_markup = phosphor_icon_markup(plain, 24).unwrap();
        assert!(!regular_markup.contains("foreground_alpha"));
        assert!(duo_markup.contains("foreground_alpha=\"32768\""));
        assert!(duo_markup.contains("#abcdef"));
        assert!(!plain_markup.contains("foreground_alpha"));
        assert!(phosphor_icon_markup(regular, 1).unwrap().contains("size=\"8192\""));
    }

    #[test]
    fn custom_icon_filter_accepts_supported_formats_with_size_limit() {
        assert!(custom_icon_extension_allowed(Path::new("icon.PNG"), 1024));
        assert!(custom_icon_extension_allowed(Path::new("icon.svg"), 1024));
        assert!(!custom_icon_extension_allowed(Path::new("icon.gif"), 1024));
        assert!(!custom_icon_extension_allowed(Path::new("icon.png"), 0));
        assert!(!custom_icon_extension_allowed(Path::new("icon.png"), 16 * 1024 * 1024 + 1));
    }

    #[test]
    fn ignores_empty_and_unknown_metadata_values() {
        let groups = collect_media_metadata_from_json(
            r#"[{"EXIF:Make":"","EXIF:Model":"unknown","EXIF:ISO":0}]"#,
            "",
        );
        assert!(groups.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn allocated_folder_size_skips_symlinks_and_deduplicates_hardlinks() {
        use std::os::unix::fs::{symlink, MetadataExt};
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "loaf-allocated-size-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let original = root.join("original.bin");
        let hard_link = root.join("hard-link.bin");
        let symbolic_link = root.join("symbolic-link.bin");
        std::fs::write(&original, vec![0x5a; 16 * 1024]).unwrap();
        std::fs::hard_link(&original, &hard_link).unwrap();
        symlink(&original, &symbolic_link).unwrap();
        let expected = std::fs::metadata(&original).unwrap().blocks() * 512;
        assert_eq!(calculate_directory_allocated_size(&root), expected);
        std::fs::remove_dir_all(&root).unwrap();
    }
}


#[cfg(test)]
mod disk_usage_chart_tests {
    use super::*;

    fn ring(depth: usize, start: f64, end: f64, node_id: usize) -> disk_usage::Ring {
        disk_usage::Ring {
            node_id: Some(node_id),
            parent_id: 0,
            depth,
            name: format!("node-{node_id}"),
            is_dir: true,
            allocated: 100,
            start,
            end,
            color_slot: node_id,
        }
    }

    #[test]
    fn disk_usage_chart_hit_testing_selects_correct_ring_and_sector() {
        let rings = vec![
            ring(0, 0.0, 0.5, 1),
            ring(0, 0.5, 1.0, 2),
            ring(1, 0.0, 0.5, 3),
        ];
        let (width, height) = (320.0, 320.0);
        let cx = width / 2.0;
        let cy = height / 2.0;
        let outer = width / 2.0 - 4.0;
        let inner = outer * 0.41;
        let radius = inner + (outer - inner) / 6.0;
        assert_eq!(disk_usage_ring_at(&rings, cx, cy - radius, width, height), Some(0));
        assert_eq!(disk_usage_ring_at(&rings, cx, cy + radius, width, height), Some(1));
        let second_ring_radius = inner + (outer - inner) / 2.0;
        assert_eq!(disk_usage_ring_at(&rings, cx, cy - second_ring_radius, width, height), Some(2));
    }

    #[test]
    fn disk_usage_chart_hit_testing_rejects_hole_outside_and_invalid_coordinates() {
        let rings = vec![ring(0, 0.0, 1.0, 1)];
        assert_eq!(disk_usage_ring_at(&rings, 160.0, 160.0, 320.0, 320.0), None);
        assert_eq!(disk_usage_ring_at(&rings, 0.0, 0.0, 320.0, 320.0), None);
        assert_eq!(disk_usage_ring_at(&rings, f64::NAN, 160.0, 320.0, 320.0), None);
        assert_eq!(disk_usage_ring_at(&[], 160.0, 80.0, 320.0, 320.0), None);
    }
}
