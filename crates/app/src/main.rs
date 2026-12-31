#![windows_subsystem = "windows"]

fn main() {
    let exit_code = app::run_production(std::env::args().skip(1));
    std::process::exit(exit_code);
}
