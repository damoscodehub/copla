use crate::storage::{self, Result};
use base64::Engine;
use image::{ImageDecoder, ImageFormat, ImageReader};
use serde_json::{json, Value};
use std::{fs::{self, File}, io::{BufReader, Cursor, Read}, path::{Path, PathBuf}};
use tauri::Manager;

const MAX_IMAGE_BYTES:u64=256*1024*1024;
fn filename_is_valid(name:&str)->bool {
    if name.is_empty() || name.trim()!=name || name=="." || name==".." || name.chars().any(|c|c<' '||c=='/'||c=='\\') { return false; }
    #[cfg(windows)]
    {
        if name.ends_with('.') || name.chars().any(|c|"<>:\"|?*".contains(c)) { return false; }
        let stem=Path::new(name).file_stem().and_then(|s|s.to_str()).unwrap_or("").to_uppercase();
        if ["CON","PRN","AUX","NUL","COM1","COM2","COM3","COM4","COM5","COM6","COM7","COM8","COM9","LPT1","LPT2","LPT3","LPT4","LPT5","LPT6","LPT7","LPT8","LPT9"].contains(&stem.as_str()) { return false; }
    }
    true
}
fn metadata(path:&Path)->Value {
    let mut values=serde_json::Map::new();
    if let Ok(file)=File::open(path) {
        let mut reader=BufReader::new(file);
        if let Ok(exif)=exif::Reader::new().read_from_container(&mut reader) {
            for field in exif.fields().take(100) { values.insert(field.tag.to_string(),json!(field.display_value().with_unit(&exif).to_string().chars().take(65536).collect::<String>())); }
        }
    }
    if let Ok(bytes)=storage::read_bounded(path,MAX_IMAGE_BYTES) {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            let mut offset=8;
            while offset+12<=bytes.len() {
                let length=u32::from_be_bytes(bytes[offset..offset+4].try_into().unwrap()) as usize;
                if length>bytes.len()-offset-12 {break}
                let kind=&bytes[offset+4..offset+8];let data=&bytes[offset+8..offset+8+length];
                if length<=1024*1024 && (kind==b"tEXt" || kind==b"zTXt" || kind==b"iTXt") {
                    if let Some(end)=data.iter().position(|b|*b==0) {
                        let key=String::from_utf8_lossy(&data[..end]).to_string();
                        let mut text=Vec::new();
                        if kind==b"tEXt" {text.extend_from_slice(&data[end+1..]);}
                        else if kind==b"zTXt" && end+2<=data.len() { let _=flate2::read::ZlibDecoder::new(&data[end+2..]).take(1024*1024).read_to_end(&mut text); }
                        else if kind==b"iTXt" && end+3<=data.len() {
                            let compressed=data[end+1]==1;let mut rest=&data[end+3..];
                            for _ in 0..2 {if let Some(n)=rest.iter().position(|b|*b==0){rest=&rest[n+1..];}else{rest=&[];break;}}
                            if compressed {let _=flate2::read::ZlibDecoder::new(rest).take(1024*1024).read_to_end(&mut text);}else{text.extend_from_slice(rest);}
                        }
                        values.insert(key,json!(String::from_utf8_lossy(&text).to_string()));
                    }
                }
                offset+=length+12;
            }
        }
    }
    Value::Object(values)
}
fn is_video_extension(ext:&str)->bool {
    matches!(ext, "mp4" | "m4v" | "mov" | "webm" | "ogv" | "ogg" | "avi" | "mkv" | "wmv" | "flv" | "3gp" | "3g2" | "mts" | "m2ts" | "ts")
}
fn probe(app:&tauri::AppHandle,path:&str)->Result<Value> {
    let path=Path::new(path).canonicalize().map_err(|e|e.to_string())?;
    let stat=fs::metadata(&path).map_err(|e|e.to_string())?;
    if stat.len()>MAX_IMAGE_BYTES{return Err("File exceeds 256 MB".into())}
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if is_video_extension(&ext) {
        Ok(json!({"path":path.to_string_lossy(),"name":path.file_name().unwrap_or_default().to_string_lossy(),"kind":"video","width":0,"height":0,"duration":0,"size":stat.len(),"modified":stat.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d|d.as_millis().to_string()).unwrap_or_default(),"thumbnail":"","metadata":{}}))
    } else {
        let mut reader=ImageReader::open(&path).map_err(|e|e.to_string())?.with_guessed_format().map_err(|e|e.to_string())?;
        if !matches!(reader.format(),Some(ImageFormat::Png|ImageFormat::Jpeg|ImageFormat::WebP)){return Err("Supported formats are PNG, JPEG, and WebP".into())}
        let mut limits=image::Limits::default();limits.max_image_width=Some(32768);limits.max_image_height=Some(32768);limits.max_alloc=Some(512*1024*1024);reader.limits(limits);
        let mut decoder=reader.into_decoder().map_err(|e|e.to_string())?;
        let orientation=decoder.orientation().map_err(|e|e.to_string())?;
        let mut decoded=image::DynamicImage::from_decoder(decoder).map_err(|e|e.to_string())?;
        decoded.apply_orientation(orientation);
        let (width,height)=(decoded.width(),decoded.height());
        let mut buffer=Cursor::new(Vec::new());decoded.thumbnail(320,240).write_to(&mut buffer,ImageFormat::Png).map_err(|e|e.to_string())?;
        app.asset_protocol_scope().allow_file(&path).map_err(|e|e.to_string())?;
        Ok(json!({"path":path.to_string_lossy(),"name":path.file_name().unwrap_or_default().to_string_lossy(),"width":width,"height":height,"size":stat.len(),"modified":stat.modified().ok().and_then(|t|t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d|d.as_millis().to_string()).unwrap_or_default(),"thumbnail":format!("data:image/png;base64,{}",base64::engine::general_purpose::STANDARD.encode(buffer.into_inner())),"metadata":metadata(&path)}))
    }
}
#[tauri::command]
pub async fn inspect_media(app:tauri::AppHandle,path:String)->Result<Value> {
    tauri::async_runtime::spawn_blocking(move||probe(&app,&path)).await.map_err(|e|e.to_string())?
}
#[tauri::command]
pub async fn rename_image(app:tauri::AppHandle,path:String,name:String,expected:Option<String>)->Result<Value> {
    tauri::async_runtime::spawn_blocking(move||{
        let source=Path::new(&path).canonicalize().map_err(|e|e.to_string())?;
        if !filename_is_valid(&name){return Err("Invalid filename".into())}
        if source.extension()!=Path::new(&name).extension(){return Err("Keep the original file extension".into())}
        let destination=source.parent().unwrap().join(name);
        if destination.exists(){return Err("Destination already exists".into())}
        let digest=storage::fingerprint(&storage::read_bounded(&source,MAX_IMAGE_BYTES)?);
        if expected.is_some_and(|value|value!=digest){return Err("The original file changed; rename was not performed".into())}
        // Creating a hard link is a same-directory, no-clobber operation. Remove the old name only after success.
        fs::hard_link(&source,&destination).map_err(|e|format!("Safe rename unavailable on this filesystem: {e}"))?;
        if let Err(error)=fs::remove_file(&source){let _=fs::remove_file(&destination);return Err(error.to_string())}
        app.asset_protocol_scope().allow_file(&destination).map_err(|e|e.to_string())?;
        Ok(json!({"path":destination.to_string_lossy(),"fingerprint":digest}))
    }).await.map_err(|e|e.to_string())?
}

#[tauri::command]
pub async fn scan_folder(folder: String, name: String) -> Result<Value> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = Path::new(&folder).canonicalize().map_err(|e| e.to_string())?;
        if !root.is_dir() { return Err("Not a directory".into()); }
        let target = name.to_lowercase();
        let mut candidates: Vec<Value> = Vec::new();
        let mut all: Vec<Value> = Vec::new();
        let mut stack: Vec<(PathBuf, u32)> = vec![(root.clone(), 0)];
        let mut visited: u32 = 0;
        while let Some((dir, depth)) = stack.pop() {
            if visited > 5000 { break; }
            if depth > 4 { continue; }
            let entries = match fs::read_dir(&dir) { Ok(e) => e, Err(_) => continue };
            for entry in entries.flatten() {
                visited += 1;
                if visited > 5000 { break; }
                let path = entry.path();
                if path.is_dir() {
                    if depth < 4 { stack.push((path, depth + 1)); }
                    continue;
                }
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                if !["png", "jpg", "jpeg", "webp"].contains(&ext.as_str()) && !["mp4", "m4v", "mov", "webm", "ogv", "ogg", "avi", "mkv", "wmv", "flv", "3gp", "3g2", "mts", "m2ts", "ts"].contains(&ext.as_str()) { continue; }
                let fname = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                let stat = match fs::metadata(&path) { Ok(s) => s, Err(_) => continue };
                let item = json!({"path": path.to_string_lossy(), "name": fname, "size": stat.len(), "modified": stat.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis().to_string()).unwrap_or_default()});
                all.push(item.clone());
                if fname.to_lowercase() == target { candidates.push(item); }
            }
        }
        let mut chosen = if candidates.is_empty() { all } else { candidates };
        chosen.truncate(200);
        Ok(json!(chosen))
    }).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::filename_is_valid;

    #[test]
    fn filename_rules_reject_path_injection_and_control_characters() {
        for name in ["", " ", ".", "..", "nested/image.png", "nested\\image.png", "bad\u{0000}.png"] {
            assert!(!filename_is_valid(name));
        }
        assert!(filename_is_valid("concept-final.png"));
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_filename_rules_allow_colons() {
        assert!(filename_is_valid("Concept: final.png"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_filename_rules_reject_reserved_names() {
        for name in ["CON.png", "AUX.jpg", "trailing-dot.", "bad?.png"] {
            assert!(!filename_is_valid(name));
        }
    }
}