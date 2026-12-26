#[cfg(windows)]
#[path = "src/logo.rs"]
mod logo;

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    use std::{env, fs, path::PathBuf};

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/logo.rs");
    println!("cargo:rerun-if-changed=panel.manifest");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }
    let icon = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("codesearch.ico");
    fs::write(&icon, make_icon())?;
    winresource::WindowsResource::new()
        .set("ProductName", "CodeSearch")
        .set("FileDescription", "CodeSearch Panel")
        .set("OriginalFilename", "CodeSearchPanel.exe")
        .set_icon(icon.to_str().unwrap())
        .set_manifest_file("panel.manifest")
        .compile()
}

// Produce standard, uncompressed 32-bit ICO entries at common Windows DPI
// scales. The EXE, notification icon and in-app logo share the same vectors.
#[cfg(windows)]
fn make_icon() -> Vec<u8> {
    let sizes = [16u32, 20, 24, 32, 40, 48, 64, 128];
    let mut header = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut data = Vec::new();
    for size in sizes {
        let mut image = tiny_skia::Pixmap::new(size, size).unwrap();
        logo::paint(&mut image.as_mut(), 0., 0., size as f32);
        let start = data.len();
        let width = size as usize;
        for word in [40, size, size * 2, 0x200001, 0, size * size * 4, 0, 0, 0, 0] {
            data.extend_from_slice(&word.to_le_bytes());
        }
        for row in image.data().chunks_exact(width * 4).rev() {
            for px in row.as_chunks::<4>().0 {
                let a = px[3] as u32;
                for b in &px[..3] {
                    data.push(((*b as u32 * 255 + a / 2) / a.max(1)) as u8);
                }
                data.push(px[3]);
            }
        }
        data.resize(data.len() + width.div_ceil(32) * 4 * width, 0);
        header.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        header.extend(((data.len() - start) as u32).to_le_bytes());
        header.extend(((6 + 16 * sizes.len() + start) as u32).to_le_bytes());
    }
    header.extend(data);
    header
}

#[cfg(not(windows))]
fn main() {}
