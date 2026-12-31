#![windows_subsystem = "windows"]

fn main() {
    app::panic_hook::install();
    let exit_code = app::run_production(std::env::args().skip(1));
    std::process::exit(exit_code);
}
