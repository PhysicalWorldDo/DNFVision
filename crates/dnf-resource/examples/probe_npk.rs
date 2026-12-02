use dnf_resource::NpkArchive;
use sha2::{Digest, Sha256};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("pass one explicit NPK path")?;
    let archive = NpkArchive::open(path)?;
    println!("entries={}", archive.entries().len());
    for entry in archive
        .entries()
        .iter()
        .filter(|e| e.inner_path.to_ascii_lowercase().ends_with(".img"))
        .take(4)
    {
        let img = archive.read_img(entry)?;
        let frames = img.frames()?;
        if let Some(frame) = frames.first() {
            let rgba = img.decode_frame(frame.frame_index)?;
            println!("{} version={} frame_count={} frame0={}x{} offset=({}, {}) canvas={}x{} rgba_sha256={:x}",entry.inner_path,frame.img_version,frames.len(),rgba.width(),rgba.height(),frame.offset_x,frame.offset_y,frame.canvas_width,frame.canvas_height,Sha256::digest(rgba.as_raw()));
        }
    }
    Ok(())
}
