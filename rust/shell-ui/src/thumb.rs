//! Downscaled, bounded image cache for shell-ui surfaces.
//!
//! GPUI's `img(path)` decodes the full-resolution image into its
//! process-wide asset cache keyed by path and never evicts it, so a
//! stream of distinct notification icons grew shell-ui by the decoded
//! size of every image forever (20 distinct 1024x1024 PNGs: +75 MB
//! anon, measured in the rig). Every surface image instead resolves
//! through this cache: raster files are decoded once, shrunk to their
//! display box at 2x, and handed to GPUI as an in-memory
//! `RenderImage`, which bypasses the asset cache entirely. The cache
//! is LRU-bounded and entries no live record references are pruned.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::RenderImage;
use image::imageops::FilterType;
use smallvec::SmallVec;

/// Hard bound on cached thumbnails. At the largest target (512 px)
/// one entry is ~1 MB decoded; typical popup entries are ~50 KB.
pub const THUMB_CACHE_CAP: usize = 64;
/// Notification popup image box (56 pt) at 2x.
pub const NOTIF_IMAGE_PX: u32 = 112;
/// Notification popup themed-icon box (40 pt) at 2x.
pub const NOTIF_ICON_PX: u32 = 80;
/// Clipboard image card: 150 pt tall, cover-cropped from a card up
/// to ~256 pt wide; 512 px on the longest edge covers 2x.
pub const CLIP_IMAGE_PX: u32 = 512;
/// Launcher row icon box (28 pt) at 2x.
pub const LAUNCHER_ICON_PX: u32 = 56;

/// Largest size that fits `max_px` on the longest edge, preserving
/// aspect. Never upscales.
pub fn fit_within(width: u32, height: u32, max_px: u32) -> (u32, u32) {
    if max_px == 0 || (width <= max_px && height <= max_px) {
        return (width, height);
    }
    let longest = width.max(height) as f32;
    let scale = max_px as f32 / longest;
    (
        ((width as f32 * scale).round() as u32).max(1),
        ((height as f32 * scale).round() as u32).max(1),
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub max_px: u32,
}

/// A resolved surface image: either a downscaled in-memory image our
/// cache owns, or a pass-through path GPUI loads itself (SVG, which
/// the raster decoder cannot read, and undecodable files, which keep
/// GPUI's previous blank-on-error behaviour). Pass-through loads land
/// in GPUI's asset cache, so evicting one queues its path in
/// `ThumbCache::take_removals` for `ImageSource::remove_asset`;
/// evicting an in-memory image queues it in
/// `ThumbCache::take_dropped_images` for `App::drop_image`, which
/// releases its sprite-atlas copies.
#[derive(Debug, Clone)]
pub enum ThumbRef {
    Image(Arc<RenderImage>),
    Passthrough(PathBuf),
}

#[derive(Debug)]
pub struct ThumbCache {
    cap: usize,
    map: HashMap<ThumbKey, ThumbRef>,
    /// Least-recently-used first; front is the next eviction victim.
    order: VecDeque<ThumbKey>,
    removals: Vec<PathBuf>,
    dropped: Vec<Arc<RenderImage>>,
}

impl Default for ThumbCache {
    fn default() -> Self {
        Self::new(THUMB_CACHE_CAP)
    }
}

impl ThumbCache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            map: HashMap::new(),
            order: VecDeque::new(),
            removals: Vec::new(),
            dropped: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, key: &ThumbKey) -> bool {
        self.map.contains_key(key)
    }

    /// Resolve `path` for display at `max_px`: cache hit, fresh
    /// downscale, pass-through for SVG/undecodable, or `None` when
    /// there is no readable file at the path.
    pub fn resolve(&mut self, path: &Path, max_px: u32) -> Option<ThumbRef> {
        let key = ThumbKey {
            path: path.to_path_buf(),
            max_px,
        };
        if let Some(found) = self.map.get(&key).cloned() {
            self.touch(&key);
            return Some(found);
        }
        if !path.is_file() {
            return None;
        }
        let resolved = if is_svg_path(path) {
            ThumbRef::Passthrough(path.to_path_buf())
        } else {
            match load_downscaled(path, max_px) {
                Some(image) => ThumbRef::Image(image),
                None => ThumbRef::Passthrough(path.to_path_buf()),
            }
        };
        self.insert(key, resolved.clone());
        Some(resolved)
    }

    pub(crate) fn insert(&mut self, key: ThumbKey, value: ThumbRef) {
        let is_new = !self.map.contains_key(&key);
        self.map.insert(key.clone(), value);
        if is_new {
            self.order.push_back(key);
        } else {
            self.touch(&key);
        }
        while self.map.len() > self.cap {
            let Some(victim) = self.order.pop_front() else {
                break;
            };
            self.drop_entry(&victim);
        }
    }

    /// Drop every entry no live record references. Returns how many
    /// entries were dropped.
    pub fn prune_unreferenced(&mut self, keep: &HashSet<ThumbKey>) -> usize {
        let dead: Vec<ThumbKey> = self
            .order
            .iter()
            .filter(|key| !keep.contains(*key))
            .cloned()
            .collect();
        let dropped = dead.len();
        for key in &dead {
            self.drop_entry(key);
        }
        self.order.retain(|key| keep.contains(key));
        dropped
    }

    fn drop_entry(&mut self, key: &ThumbKey) {
        match self.map.remove(key) {
            Some(ThumbRef::Passthrough(path)) => self.removals.push(path),
            Some(ThumbRef::Image(image)) => self.dropped.push(image),
            None => {}
        }
    }

    /// Pass-through paths evicted since the last drain; the caller
    /// (a render, with an `App` at hand) must remove each from
    /// GPUI's asset cache.
    pub fn take_removals(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.removals)
    }

    /// In-memory images evicted since the last drain; the caller
    /// (a render, with an `App` at hand) must pass each to
    /// `App::drop_image` so its atlas copies are released too.
    pub fn take_dropped_images(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.dropped)
    }

    fn touch(&mut self, key: &ThumbKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.clone());
        }
    }
}

fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

/// Decode `path`, shrink it to fit `max_px`, and wrap it as a GPUI
/// render image (frames are BGRA, the conversion GPUI's own decoder
/// applies). Only the first frame is kept; surface images are static.
pub fn load_downscaled(path: &Path, max_px: u32) -> Option<Arc<RenderImage>> {
    use image::ImageDecoder as _;
    let reader = image::ImageReader::open(path).ok()?;
    let mut decoder = reader.with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let fitted = fit_within(image.width(), image.height(), max_px);
    if fitted != (image.width(), image.height()) {
        image = image.resize_exact(fitted.0, fitted.1, FilterType::Triangle);
    }
    let mut rgba = image.into_rgba8();
    let raw: &mut [u8] = &mut rgba;
    for pixel in raw.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(SmallVec::from_elem(
        image::Frame::new(rgba),
        1,
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> ThumbKey {
        ThumbKey {
            path: PathBuf::from(format!("/{name}.png")),
            max_px: NOTIF_IMAGE_PX,
        }
    }

    fn tmp_png(name: &str, width: u32, height: u32, pixel: [u8; 4]) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "redku-thumb-test-{}-{name}.png",
            std::process::id()
        ));
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(pixel));
        image.save(&path).expect("write test png");
        path
    }

    #[test]
    fn fit_within_never_upscales() {
        assert_eq!(fit_within(2000, 1000, 112), (112, 56));
        assert_eq!(fit_within(50, 40, 112), (50, 40));
        assert_eq!(fit_within(1000, 1000, 80), (80, 80));
        assert_eq!(fit_within(3, 2, 2), (2, 1));
        assert_eq!(fit_within(1024, 1024, 0), (1024, 1024));
    }

    #[test]
    fn cache_is_bounded_and_evicts_oldest_first() {
        let mut cache = ThumbCache::new(4);
        for name in ["a", "b", "c", "d", "e", "f"] {
            cache.insert(
                key(name),
                ThumbRef::Passthrough(PathBuf::from(format!("/{name}.png"))),
            );
        }
        assert_eq!(cache.len(), 4, "cache must stay within its cap");
        assert!(!cache.contains(&key("a")), "oldest entry evicted");
        assert!(!cache.contains(&key("b")), "second-oldest entry evicted");
        assert!(cache.contains(&key("f")), "newest entry kept");
    }

    #[test]
    fn resolve_marks_entry_recently_used() {
        let mut cache = ThumbCache::new(3);
        for name in ["a", "b", "c"] {
            cache.insert(
                key(name),
                ThumbRef::Passthrough(PathBuf::from(format!("/{name}.png"))),
            );
        }
        // Touch "a" so "b" becomes the least recently used entry.
        let touched = cache.resolve(Path::new("/a.png"), NOTIF_IMAGE_PX);
        assert!(matches!(touched, Some(ThumbRef::Passthrough(_))));
        cache.insert(key("d"), ThumbRef::Passthrough(PathBuf::from("/d.png")));
        assert!(cache.contains(&key("a")), "recently used entry survives");
        assert!(!cache.contains(&key("b")), "least recently used evicted");
    }

    #[test]
    fn prune_unreferenced_drops_dead_entries_and_queues_removals() {
        let mut cache = ThumbCache::new(8);
        for name in ["a", "b", "c"] {
            cache.insert(
                key(name),
                ThumbRef::Passthrough(PathBuf::from(format!("/{name}.png"))),
            );
        }
        cache.insert(
            key("d"),
            ThumbRef::Image(Arc::new(RenderImage::new(SmallVec::new()))),
        );
        let keep: HashSet<ThumbKey> = [key("b")].into_iter().collect();
        let dropped = cache.prune_unreferenced(&keep);
        assert_eq!(dropped, 3);
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(&key("b")));
        let mut removals = cache.take_removals();
        removals.sort();
        assert_eq!(
            removals,
            vec![PathBuf::from("/a.png"), PathBuf::from("/c.png")],
            "evicted pass-throughs queue GPUI asset removal"
        );
        assert!(cache.take_removals().is_empty(), "removal queue drains");
        assert_eq!(
            cache.take_dropped_images().len(),
            1,
            "evicted in-memory images queue atlas drops"
        );
        assert!(
            cache.take_dropped_images().is_empty(),
            "dropped-image queue drains"
        );
    }

    #[test]
    fn downscale_shrinks_large_image_to_the_display_box() {
        let path = tmp_png("big", 400, 200, [255, 0, 0, 255]);
        let image = load_downscaled(&path, NOTIF_IMAGE_PX).expect("decode");
        assert_eq!(image.size(0), gpui::size(112.into(), 56.into()));
        let bytes = image.as_bytes(0).expect("frame bytes");
        assert_eq!(bytes.len(), 112 * 56 * 4, "decoded copy is display-sized");
        // GPUI frames are BGRA: pure red in RGBA is [0, 0, 255, 255].
        assert_eq!(&bytes[0..4], &[0, 0, 255, 255]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn downscale_never_upscales_small_images() {
        let path = tmp_png("small", 40, 30, [0, 255, 0, 255]);
        let image = load_downscaled(&path, NOTIF_IMAGE_PX).expect("decode");
        assert_eq!(image.size(0), gpui::size(40.into(), 30.into()));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn svg_paths_pass_through_without_decoding() {
        let path =
            std::env::temp_dir().join(format!("redku-thumb-test-{}-icon.svg", std::process::id()));
        std::fs::write(&path, "<svg xmlns='http://www.w3.org/2000/svg'/>").expect("write test svg");
        let mut cache = ThumbCache::default();
        let resolved = cache.resolve(&path, NOTIF_ICON_PX);
        assert!(matches!(resolved, Some(ThumbRef::Passthrough(_))));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_resolves_to_none_and_is_not_cached() {
        let mut cache = ThumbCache::default();
        let resolved = cache.resolve(Path::new("/nonexistent/redku/nope.png"), 112);
        assert!(resolved.is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn resolved_raster_is_cached_by_path_and_size() {
        let path = tmp_png("cached", 300, 300, [0, 0, 255, 255]);
        let mut cache = ThumbCache::default();
        let first = cache.resolve(&path, NOTIF_IMAGE_PX).expect("resolve");
        let second = cache.resolve(&path, NOTIF_IMAGE_PX).expect("resolve");
        match (&first, &second) {
            (ThumbRef::Image(a), ThumbRef::Image(b)) => {
                assert!(Arc::ptr_eq(a, b), "cache hit returns the same image");
                assert_eq!(a.size(0), gpui::size(112.into(), 112.into()));
            }
            _ => panic!("raster resolve must yield an in-memory image"),
        }
        assert_eq!(cache.len(), 1);
        let _ = std::fs::remove_file(&path);
    }
}
