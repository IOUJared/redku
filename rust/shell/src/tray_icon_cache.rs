//! On-disk cache for tray pixmap icons.
//!
//! The QML bar draws tray icons at 14-16 px (TrayWidget sourceSize 14,
//! TrayPanel sourceSize 16, RailTray Theme.iconSm = 16), so a pixmap app
//! ships at 1024 px is stored here downscaled instead of as a multi-MB
//! full-size PNG. Files are named by a hash of the final pixels, never by
//! the registering service: a D-Bus unique name (`:1.180`) changes on
//! every app restart, which is how the old naming leaked one file per
//! restart. Unreferenced files are pruned on startup and when items
//! leave, keeping only names a live item still points at.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::dbus_services::tray::rgba_to_png;

/// Largest dimension stored on disk: twice the 24 px pixmap target the
/// tray selection already prefers (`tray::ICON_TARGET`), hence at
/// least the 2x HiDPI size of the 16 px largest QML display.
pub const ICON_STORE_MAX: i32 = 48;

/// Shrinks RGBA pixels so neither dimension exceeds `max_dim`, by plain
/// box averaging weighted by alpha so transparent pixels do not bleed
/// their (meaningless) colour into the result. Pixels already within
/// the bound are returned unchanged; upscaling never happens.
pub fn downscale_to_fit(rgba: &[u8], w: i32, h: i32, max_dim: i32) -> Option<(Vec<u8>, i32, i32)> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let needed = w.checked_mul(h)?.checked_mul(4)?;
    if rgba.len() < needed {
        return None;
    }
    let src = &rgba[..needed];
    if max_dim <= 0 || (w.max(h) as i32) <= max_dim {
        return Some((src.to_vec(), w as i32, h as i32));
    }
    let scale = max_dim as f64 / w.max(h) as f64;
    let dst_w = ((w as f64 * scale).round() as usize).clamp(1, w);
    let dst_h = ((h as f64 * scale).round() as usize).clamp(1, h);
    let mut out = vec![0u8; dst_w * dst_h * 4];
    for dy in 0..dst_h {
        let y0 = dy * h / dst_h;
        let y1 = ((dy + 1) * h / dst_h).max(y0 + 1).min(h);
        for dx in 0..dst_w {
            let x0 = dx * w / dst_w;
            let x1 = ((dx + 1) * w / dst_w).max(x0 + 1).min(w);
            let (mut sr, mut sg, mut sb, mut sa, mut count) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for y in y0..y1 {
                let row = &src[y * w * 4..(y + 1) * w * 4];
                for x in x0..x1 {
                    let px = &row[x * 4..x * 4 + 4];
                    let a = px[3] as u64;
                    sr += px[0] as u64 * a;
                    sg += px[1] as u64 * a;
                    sb += px[2] as u64 * a;
                    sa += a;
                    count += 1;
                }
            }
            let at = (dy * dst_w + dx) * 4;
            // Zero total alpha leaves the pixel transparent black.
            let avg = |sum: u64| (sum + sa / 2).checked_div(sa).unwrap_or(0) as u8;
            out[at] = avg(sr);
            out[at + 1] = avg(sg);
            out[at + 2] = avg(sb);
            out[at + 3] = (sa + count / 2).checked_div(count).unwrap_or(0) as u8;
        }
    }
    Some((out, dst_w as i32, dst_h as i32))
}

/// Cache file name for a set of final pixels: a SHA-256 over the
/// dimensions and bytes, so identical icons from any registration
/// (including a restarted app under a new unique name) share one file.
pub fn icon_cache_name(rgba: &[u8], w: i32, h: i32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(w.to_be_bytes());
    hasher.update(h.to_be_bytes());
    hasher.update(rgba);
    let mut name = String::with_capacity(5 + 64 + 4);
    name.push_str("icon-");
    for byte in hasher.finalize() {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(".png");
    name
}

/// Downscales, encodes, and stores one icon, returning its path. An
/// icon whose pixels are already cached is not rewritten. The write
/// goes to a temporary sibling first so a reader never sees a partial
/// PNG.
pub fn store_icon(cache_dir: &Path, rgba: &[u8], w: i32, h: i32) -> Option<PathBuf> {
    let (pixels, sw, sh) = downscale_to_fit(rgba, w, h, ICON_STORE_MAX)?;
    std::fs::create_dir_all(cache_dir).ok()?;
    let path = cache_dir.join(icon_cache_name(&pixels, sw, sh));
    if path.exists() {
        return Some(path);
    }
    let png = rgba_to_png(&pixels, sw, sh)?;
    let tmp = cache_dir.join(format!(
        "{}.tmp{}",
        path.file_name()?.to_string_lossy(),
        std::process::id()
    ));
    std::fs::write(&tmp, png).ok()?;
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        // A concurrent store of the same pixels won the rename; its
        // file carries identical bytes.
        if path.exists() {
            return Some(path);
        }
        return None;
    }
    Some(path)
}

fn is_cache_file(name: &str) -> bool {
    // Final icons only. In-flight temp siblings (`<name>.png.tmp<pid>`)
    // belong to a store in progress and are never pruned from under it.
    name.starts_with("icon-") && name.ends_with(".png")
}

/// Deletes cached icons no live item references. Only regular files
/// directly inside `cache_dir` whose names match the cache pattern
/// are ever removed; `keep` holds the full paths live items point at.
pub fn prune_unreferenced(cache_dir: &Path, keep: &HashSet<PathBuf>) -> usize {
    let keep_names: HashSet<String> = keep
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let Ok(entries) = std::fs::read_dir(cache_dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if keep_names.contains(&name) || !is_cache_file(&name) {
            continue;
        }
        let is_file = entry
            .file_type()
            .map(|kind| kind.is_file() || kind.is_symlink())
            .unwrap_or(false);
        if is_file && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> TestDir {
            let n = NEXT_DIR.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "redku-tray-cache-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("test dir");
            TestDir(path)
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.0)
                .expect("read test dir")
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn solid(w: i32, h: i32, px: [u8; 4]) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            rgba.extend_from_slice(&px);
        }
        rgba
    }

    fn png_dims(png: &[u8]) -> (u32, u32) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        (
            u32::from_be_bytes(png[16..20].try_into().unwrap()),
            u32::from_be_bytes(png[20..24].try_into().unwrap()),
        )
    }

    // The old cache named files by the D-Bus unique name, so the same
    // app restarting under a new name (`:1.180`, then `:1.999`) wrote a
    // fresh file each time. Content naming must collapse both
    // registrations onto one file.
    #[test]
    fn same_icon_after_restart_shares_one_file() {
        let dir = TestDir::new("restart");
        let rgba = solid(32, 32, [200, 30, 90, 255]);
        let first = store_icon(&dir.0, &rgba, 32, 32).expect("first store");
        let second = store_icon(&dir.0, &rgba, 32, 32).expect("second store");
        assert_eq!(first, second);
        let files = dir.files();
        assert_eq!(files.len(), 1, "one cached file, got {files:?}");
        assert!(files[0].starts_with("icon-") && files[0].ends_with(".png"));
        assert!(!first.to_string_lossy().contains("_1_"));
    }

    // A 1024x1024 pixmap used to land on disk as a ~4.2 MB uncompressed
    // PNG. Stored, it must come down to the tray store bound.
    #[test]
    fn oversized_pixmap_is_stored_at_target_size() {
        let dir = TestDir::new("oversized");
        let mut rgba = vec![0u8; 1024 * 1024 * 4];
        for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i % 251) as u8;
            px[1] = (i % 239) as u8;
            px[2] = (i % 227) as u8;
            px[3] = 255;
        }
        let path = store_icon(&dir.0, &rgba, 1024, 1024).expect("store");
        let png = std::fs::read(&path).expect("stored png");
        assert_eq!(png_dims(&png), (48, 48));
        assert!(png.len() < 64 * 1024, "stored {} bytes", png.len());
        let (small, sw, sh) = downscale_to_fit(&rgba, 1024, 1024, ICON_STORE_MAX).expect("scale");
        assert_eq!((sw, sh), (48, 48));
        assert_eq!(small.len(), 48 * 48 * 4);
    }

    #[test]
    fn prune_removes_unreferenced_and_legacy_keeps_live() {
        let dir = TestDir::new("prune");
        let live = store_icon(&dir.0, &solid(16, 16, [10, 20, 30, 255]), 16, 16).expect("live");
        let dead = store_icon(&dir.0, &solid(16, 16, [40, 50, 60, 255]), 16, 16).expect("dead");
        // A legacy per-registration file and a foreign file.
        std::fs::write(dir.0.join("icon-_1_180_StatusNotifierItem.png"), b"old").expect("legacy");
        std::fs::write(dir.0.join("keepme.txt"), b"not ours").expect("foreign");
        let outside = dir.0.join("../outside-marker.png");
        std::fs::write(&outside, b"outside").expect("outside");

        let keep: HashSet<PathBuf> = [live.clone()].into_iter().collect();
        let removed = prune_unreferenced(&dir.0, &keep);

        assert!(live.exists(), "live icon kept");
        assert!(!dead.exists(), "unreferenced icon removed");
        assert!(
            !dir.0.join("icon-_1_180_StatusNotifierItem.png").exists(),
            "legacy file removed"
        );
        assert!(dir.0.join("keepme.txt").exists(), "foreign file untouched");
        assert!(outside.exists(), "nothing outside the cache dir is deleted");
        assert_eq!(removed, 2);
        let _ = std::fs::remove_file(outside);
    }

    #[test]
    fn shared_icon_survives_prune_while_referenced() {
        let dir = TestDir::new("shared");
        let rgba = solid(24, 24, [1, 2, 3, 255]);
        let one = store_icon(&dir.0, &rgba, 24, 24).expect("one");
        let two = store_icon(&dir.0, &rgba, 24, 24).expect("two");
        assert_eq!(one, two);
        // One registration leaves, the other still references the file.
        let keep: HashSet<PathBuf> = [two.clone()].into_iter().collect();
        assert_eq!(prune_unreferenced(&dir.0, &keep), 0);
        assert!(one.exists());
    }

    #[test]
    fn downscale_box_average_and_passthrough() {
        // 2x2 -> 1x1 over solid quadrants averages to the mean colour.
        let rgba: Vec<u8> = [
            [100u8, 0, 0, 255],
            [0, 100, 0, 255],
            [0, 0, 100, 255],
            [200, 200, 200, 255],
        ]
        .concat();
        let (small, w, h) = downscale_to_fit(&rgba, 2, 2, 1).expect("scale");
        assert_eq!((w, h), (1, 1));
        assert_eq!(small, vec![75, 75, 75, 255]);

        // Already within the bound: unchanged.
        let (same, w, h) = downscale_to_fit(&rgba, 2, 2, ICON_STORE_MAX).expect("passthrough");
        assert_eq!((w, h), (2, 2));
        assert_eq!(same, rgba);

        assert!(downscale_to_fit(&[0u8; 3], 1, 1, 48).is_none());
        assert!(downscale_to_fit(&[], 0, 0, 48).is_none());
    }

    #[test]
    fn cache_name_depends_on_pixels_not_origin() {
        let a = solid(4, 4, [9, 9, 9, 255]);
        let mut b = a.clone();
        b[0] = 8;
        assert_eq!(icon_cache_name(&a, 4, 4), icon_cache_name(&a, 4, 4));
        assert_ne!(icon_cache_name(&a, 4, 4), icon_cache_name(&b, 4, 4));
        assert_ne!(icon_cache_name(&a, 4, 4), icon_cache_name(&a, 16, 1));
    }
}
