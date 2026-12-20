//! Embeds the app icon (the star of `src/star_icon.rs`) into the Windows
//! executable, so pinned shortcuts and the Start menu show it.

#[allow(dead_code)]
#[path = "src/star_icon.rs"]
mod star_icon;

fn main() {
    println!("cargo:rerun-if-changed=src/star_icon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out.join("claude-deck.ico");

    let mut dir = ico::IconDir::new(ico::ResourceType::Icon);
    for size in [16, 24, 32, 48, 64, 128, 256] {
        let image = ico::IconImage::from_rgba_data(size, size, star_icon::rasterize(size));
        dir.add_entry(ico::IconDirEntry::encode(&image).expect("encode icon"));
    }
    let file = std::fs::File::create(&ico_path).expect("create .ico");
    dir.write(file).expect("write .ico");

    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("utf-8 OUT_DIR"));
    res.compile().expect("embed Windows resources");
}
