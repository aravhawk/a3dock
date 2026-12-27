fn main() {
    let config: serde_json::Value = serde_json::from_str(include_str!("tauri.conf.json")).unwrap();
    for (key, field) in [("DESKTOP_NAME", "productName"), ("DESKTOP_IDENTIFIER", "identifier")] {
        println!("cargo:rustc-env={key}={}", config[field].as_str().unwrap());
    }
    tauri_build::build()
}
