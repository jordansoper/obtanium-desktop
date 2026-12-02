#![windows_subsystem = "windows"]
mod detect;
mod tracker;
mod ui;

fn main() {
    if let Err(error) = ui::run() {
        ui::alert(&error.to_string());
    }
}
