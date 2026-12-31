use adw::prelude::*;
use gtk::prelude::*;
use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Default)]
struct Navigation {
    current: PathBuf,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
}

fn main() {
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
        ..Default::default()
    }));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Loaf")
        .default_width(1100)
        .default_height(720)
        .build();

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

    let content = gtk::Paned::new(gtk::Orientation::Horizontal);
    content.set_wide_handle(true);
    content.set_vexpand(true);

    let sidebar = gtk::ListBox::new();
    sidebar.add_css_class("navigation-sidebar");
    sidebar.set_selection_mode(gtk::SelectionMode::None);
    sidebar.set_width_request(190);

    let places = [
        ("user-home-symbolic", "Home", home.clone()),
        ("folder-download-symbolic", "Downloads", home.join("Downloads")),
        ("folder-documents-symbolic", "Documents", home.join("Documents")),
        ("folder-pictures-symbolic", "Pictures", home.join("Pictures")),
        ("folder-music-symbolic", "Music", home.join("Music")),
        ("folder-videos-symbolic", "Videos", home.join("Videos")),
    ];

    for (icon, title, path) in places {
        let row = gtk::ListBoxRow::new();
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        item.set_margin_top(7);
        item.set_margin_bottom(7);
        item.set_margin_start(10);
        item.set_margin_end(10);
        item.append(&gtk::Image::from_icon_name(icon));
        item.append(&gtk::Label::new(Some(title)));
        row.set_child(Some(&item));
        sidebar.append(&row);

        let nav = navigation.clone();
        let location_entry = location.clone();
        let list = gtk::ListBox::new();
        // The row's activation is handled through a small button overlay below.
        let button = gtk::Button::new();
        button.set_child(Some(&item));
        button.add_css_class("flat");
        row.set_child(Some(&button));
        let status_placeholder = gtk::Label::new(None);
        let _ = (&list, &status_placeholder);
        button.connect_clicked(move |_| {
            navigate(&nav, &path, true);
            location_entry.set_text(&path.to_string_lossy());
        });
    }

    let files_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .build();
    let file_list = gtk::ListBox::new();
    file_list.add_css_class("boxed-list");
    file_list.set_selection_mode(gtk::SelectionMode::None);
    files_scroll.set_child(Some(&file_list));

    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.add_css_class("dim-label");
    status.set_margin_start(14);
    status.set_margin_end(14);
    status.set_margin_top(6);
    status.set_margin_bottom(8);

    let main_area = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_area.append(&files_scroll);
    main_area.append(&status);

    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&sidebar)
        .build();
    content.set_start_child(Some(&sidebar_scroll));
    content.set_end_child(Some(&main_area));
    content.set_position(210);

    root.append(&header);
    root.append(&content);
    window.set_content(Some(&root));

    let refresh_view = {
        let nav = navigation.clone();
        let list = file_list.clone();
        let location_entry = location.clone();
        let status_label = status.clone();
        move || {
            let current = nav.borrow().current.clone();
            location_entry.set_text(&current.to_string_lossy());
            populate_files(&list, &current, &nav, &location_entry, &status_label);
        }
    };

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
                nav.borrow_mut().current = path;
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
                nav.borrow_mut().current = path;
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
        location.connect_activate(move |entry| {
            let path = PathBuf::from(entry.text().as_str());
            if path.is_dir() {
                navigate(&nav, &path, true);
                refresh();
            }
        });
    }

    refresh_view();
    window.present();
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    button.add_css_class("flat");
    button
}

fn navigate(nav: &Rc<RefCell<Navigation>>, path: &Path, remember: bool) {
    let mut state = nav.borrow_mut();
    if remember && state.current != path {
        let old = state.current.clone();
        state.back.push(old);
        state.forward.clear();
    }
    state.current = path.to_path_buf();
}

fn populate_files(
    list: &gtk::ListBox,
    directory: &Path,
    nav: &Rc<RefCell<Navigation>>,
    location: &gtk::Entry,
    status: &gtk::Label,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }

    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            status.set_text(&format!("Cannot read folder: {error}"));
            return;
        }
    };

    let mut items: Vec<_> = entries.flatten().collect();
    items.sort_by_key(|entry| {
        let path = entry.path();
        (!path.is_dir(), entry.file_name().to_string_lossy().to_lowercase())
    });

    let mut count = 0usize;
    for entry in items {
        let path = entry.path();
        let is_dir = path.is_dir();
        let name = entry.file_name().to_string_lossy().into_owned();

        let row = gtk::ListBoxRow::new();
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        line.set_margin_top(7);
        line.set_margin_bottom(7);
        line.set_margin_start(12);
        line.set_margin_end(12);

        let icon = if is_dir { "folder-symbolic" } else { "text-x-generic-symbolic" };
        let image = gtk::Image::from_icon_name(icon);
        image.set_pixel_size(24);
        let label = gtk::Label::new(Some(&name));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        line.append(&image);
        line.append(&label);

        if !is_dir {
            if let Ok(metadata) = entry.metadata() {
                let size = gtk::Label::new(Some(&format_size(metadata.len())));
                size.add_css_class("dim-label");
                line.append(&size);
            }
        }

        let open_button = gtk::Button::new();
        open_button.set_child(Some(&line));
        open_button.add_css_class("flat");
        open_button.set_hexpand(true);
        row.set_child(Some(&open_button));

        let target = path.clone();
        let nav_ref = nav.clone();
        let location_ref = location.clone();
        let list_ref = list.clone();
        let status_ref = status.clone();
        open_button.connect_clicked(move |_| {
            if target.is_dir() {
                navigate(&nav_ref, &target, true);
                populate_files(&list_ref, &target, &nav_ref, &location_ref, &status_ref);
            } else {
                let uri = gtk::gio::File::for_path(&target).uri();
                if let Err(error) = gtk::gio::AppInfo::launch_default_for_uri(
                    &uri,
                    None::<&gtk::gio::AppLaunchContext>,
                ) {
                    status_ref.set_text(&format!("Could not open file: {error}"));
                }
            }
        });

        list.append(&row);
        count += 1;
    }

    status.set_text(&format!("{count} items"));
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
