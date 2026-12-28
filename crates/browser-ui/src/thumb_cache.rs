//! Lightweight, zero-dependency disk cache for Start Page mini thumbnails.
//!
//! Each entry is stored as `<hash>.lthumb` inside `%LOCALAPPDATA%\Lume\thumbs\`
//! with a 20-byte header:
//! - Magic: `b"LTHM"` (4 bytes)
//! - Timestamp: Unix epoch seconds (`u64`, little-endian)
//! - Width: `u32` (little-endian)
//! - Height: `u32` (little-endian)
//! - Raw RGBA8 pixel data (`width * height * 4` bytes)
//!
//! Entries expire after `THUMB_TTL` (24 hours) so screenshots refresh daily
//! while staying instant throughout the day.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use browser_engine::FrameBuffer;

const MAGIC: &[u8; 4] = b"LTHM";
const HEADER_LEN: usize = 4 + 8 + 4 + 4;

/// How long a cached Start Page thumbnail stays fresh on disk (1 day).
pub const THUMB_TTL: Duration = Duration::from_secs(24 * 60 * 60);

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// FNV-1a 64-bit hash for safe, deterministic filenames on Windows.
fn hash_key(key: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn cache_dir() -> Option<PathBuf> {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return Some(Path::new(&local).join("Lume").join("thumbs"));
    }
    if let Ok(home) = std::env::var("HOME") {
        return Some(Path::new(&home).join(".config").join("lume").join("thumbs"));
    }
    None
}

fn entry_path(url_key: &str) -> Option<PathBuf> {
    Some(cache_dir()?.join(format!("{:016x}.lthumb", hash_key(url_key))))
}

fn read_header(path: &Path) -> Option<(u64, u32, u32)> {
    let mut file = File::open(path).ok()?;
    let mut hdr = [0u8; HEADER_LEN];
    file.read_exact(&mut hdr).ok()?;
    if &hdr[0..4] != MAGIC {
        return None;
    }
    let ts = u64::from_le_bytes(hdr[4..12].try_into().ok()?);
    let w = u32::from_le_bytes(hdr[12..16].try_into().ok()?);
    let h = u32::from_le_bytes(hdr[16..20].try_into().ok()?);
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    Some((ts, w, h))
}

fn is_timestamp_fresh(ts_secs: u64) -> bool {
    let now = now_unix_secs();
    now >= ts_secs && now.saturating_sub(ts_secs) < THUMB_TTL.as_secs()
}

/// Checks only the 20-byte header to see if a valid, non-expired thumbnail exists.
pub fn is_fresh(url_key: &str) -> bool {
    let Some(path) = entry_path(url_key) else {
        return false;
    };
    matches!(read_header(&path), Some((ts, _, _)) if is_timestamp_fresh(ts))
}

/// Loads a cached thumbnail if present and younger than `THUMB_TTL`.
/// Deletes expired or corrupt files automatically.
pub fn load(url_key: &str) -> Option<FrameBuffer> {
    let path = entry_path(url_key)?;
    let bytes = fs::read(&path).ok()?;
    if bytes.len() < HEADER_LEN || &bytes[0..4] != MAGIC {
        let _ = fs::remove_file(&path);
        return None;
    }
    let ts = u64::from_le_bytes(bytes[4..12].try_into().ok()?);
    let w = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    let h = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    if w == 0 || h == 0 || w > 1024 || h > 1024 || !is_timestamp_fresh(ts) {
        let _ = fs::remove_file(&path);
        return None;
    }
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if bytes.len() != HEADER_LEN + expected {
        let _ = fs::remove_file(&path);
        return None;
    }
    Some(FrameBuffer {
        width: w,
        height: h,
        rgba: bytes[HEADER_LEN..].to_vec(),
    })
}

/// Saves a thumbnail with the current Unix timestamp.
pub fn save(url_key: &str, frame: &FrameBuffer) {
    let Some(dir) = cache_dir() else {
        return;
    };
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!("{:016x}.lthumb", hash_key(url_key)));
    let Ok(mut file) = File::create(&path) else {
        return;
    };
    let ts = now_unix_secs();
    let _ = file.write_all(MAGIC);
    let _ = file.write_all(&ts.to_le_bytes());
    let _ = file.write_all(&frame.width.to_le_bytes());
    let _ = file.write_all(&frame.height.to_le_bytes());
    let _ = file.write_all(&frame.rgba);
}

/// Removes a cached thumbnail from disk (e.g. when a site is unpinned).
pub fn remove(url_key: &str) {
    if let Some(path) = entry_path(url_key) {
        let _ = fs::remove_file(path);
    }
}

/// Removes expired or invalid `.lthumb` files from disk on startup.
pub fn prune_expired() {
    let Some(dir) = cache_dir() else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("lthumb") {
            continue;
        }
        let fresh = matches!(read_header(&path), Some((ts, _, _)) if is_timestamp_fresh(ts));
        if !fresh {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_check_works() {
        let now = now_unix_secs();
        assert!(is_timestamp_fresh(now));
        assert!(is_timestamp_fresh(now.saturating_sub(3600)));
        assert!(!is_timestamp_fresh(now.saturating_sub(THUMB_TTL.as_secs() + 1)));
    }
}
