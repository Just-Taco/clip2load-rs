fn main() {
    if !std::path::Path::new("ui/app.css").exists() {
        println!("cargo:warning=ui/app.css is missing - run `npm run css` first");
    }
    tauri_build::build()
}
