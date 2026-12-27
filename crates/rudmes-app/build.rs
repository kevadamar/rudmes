//! Embeds the Neobrutalist Windows application icon (`assets/rudmes.ico`) and
//! version metadata into `rudmes.exe` on Windows targets.

#![allow(clippy::print_stdout)]

fn main() {
    println!("cargo:rerun-if-changed=../../assets/rudmes.ico");

    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/rudmes.ico");
        res.set("ProductName", "rudmes");
        res.set(
            "FileDescription",
            "rudmes — Native Rust & GPUI Database Workbench",
        );
        if let Err(err) = res.compile() {
            println!("cargo:warning=failed to embed Windows icon resource: {err}");
        }
    }
}
