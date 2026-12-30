// Desktop binary entry; shared logic in lib.rs (mobile entry).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    raxor_desktop_lib::run();
}
