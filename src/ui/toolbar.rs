use gtk::prelude::*;

/// Handles to the pieces of the navigation row the caller wires up.
pub struct NavigationBar {
    pub nav_box: gtk::Box,
    pub back_button: gtk::Button,
    pub forward_button: gtk::Button,
    pub up_button: gtk::Button,
    pub address_entry: gtk::Entry,
    pub path_bar: crate::ui::path_bar::PathBar,
}

pub fn build_navigation_bar() -> NavigationBar {
    let nav_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .margin_start(6)
        .margin_end(6)
        .margin_top(6)
        .margin_bottom(6)
        .build();

    // Icon-only buttons need an explicit tooltip - it's the only accessible
    // label a screen reader (or a sighted user just hovering) gets, since
    // there's no visible text alongside the icon.
    let back_button = gtk::Button::from_icon_name("go-previous-symbolic");
    back_button.set_tooltip_text(Some("Back"));
    back_button.update_property(&[gtk::accessible::Property::Label("Back")]);
    let forward_button = gtk::Button::from_icon_name("go-next-symbolic");
    forward_button.set_tooltip_text(Some("Forward"));
    forward_button.update_property(&[gtk::accessible::Property::Label("Forward")]);
    let up_button = gtk::Button::from_icon_name("go-up-symbolic");
    up_button.set_tooltip_text(Some("Up to Parent Folder"));
    up_button.update_property(&[gtk::accessible::Property::Label("Up to Parent Folder")]);

    // Wired through the tab's `win.go-home` action rather than a returned
    // handle, so the function's return tuple stays as it was.
    let home_button = gtk::Button::from_icon_name("go-home-symbolic");
    home_button.set_tooltip_text(Some("Home"));
    home_button.update_property(&[gtk::accessible::Property::Label("Home")]);
    home_button.set_action_name(Some("win.go-home"));

    let address_entry = gtk::Entry::builder()
        .hexpand(true)
        .tooltip_text("Type a path and press Enter to navigate there")
        .build();

    nav_box.append(&back_button);
    nav_box.append(&forward_button);
    nav_box.append(&up_button);
    nav_box.append(&home_button);
    // The entry stays the editing surface (Tab completion, Escape revert);
    // the path bar shows breadcrumbs until the user asks to type.
    let path_bar = crate::ui::path_bar::PathBar::new(&address_entry);
    nav_box.append(path_bar.widget());

    NavigationBar {
        nav_box,
        back_button,
        forward_button,
        up_button,
        address_entry,
        path_bar,
    }
}
