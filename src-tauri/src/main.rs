#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--sterm-agy-title") {
        sterm_lib::agy_title_callback();
    } else {
        sterm_lib::run();
    }
}
