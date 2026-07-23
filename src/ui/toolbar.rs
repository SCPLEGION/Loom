use gtk::prelude::*;

pub fn build_navigation_bar() -> (gtk::Box, gtk::Button, gtk::Button, gtk::Button, gtk::Entry) {
    let nav_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .margin_start(6)
        .margin_end(6)
        .margin_top(6)
        .margin_bottom(6)
        .build();

    let back_button = gtk::Button::from_icon_name("go-previous-symbolic");
    let forward_button = gtk::Button::from_icon_name("go-next-symbolic");
    let up_button = gtk::Button::from_icon_name("go-up-symbolic");

    let address_entry = gtk::Entry::builder().hexpand(true).build();

    nav_box.append(&back_button);
    nav_box.append(&forward_button);
    nav_box.append(&up_button);
    nav_box.append(&address_entry);

    (nav_box, back_button, forward_button, up_button, address_entry)
}
