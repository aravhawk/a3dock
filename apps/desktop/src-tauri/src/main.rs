// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // `a3dock tunnel <host>`: ssh's ProxyCommand. Runs before, and instead of, the app.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "tunnel") {
        std::process::exit(a3dock_lib::ssh::tunnel_main(&args[1..]));
    }
    a3dock_lib::run()
}
