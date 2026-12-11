use std::env;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=assets/opalcam.ico");

    if env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        if Path::new("assets/opalcam.ico").exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("assets/opalcam.ico");
            if let Ok(windres) = env::var("WINDRES") {
                res.set_windres_path(&windres);
            }
            if let Err(e) = res.compile() {
                println!("cargo:warning=winresource skipped: {e}");
            }
        }

        for lib in [
            "mfplat",
            "mfreadwrite",
            "mfuuid",
            "d3d11",
            "dxgi",
            "dwmapi",
            "ole32",
            "user32",
            "gdi32",
            "shell32",
        ] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}
