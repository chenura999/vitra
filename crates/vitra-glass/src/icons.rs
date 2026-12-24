//! Asynchronous XDG application icon resolver & 64×64 premultiplied RGBA decoder.
//!
//! Runs on a single idle background worker thread (`0.0%` CPU when no new icons
//! are requested) so the compositor frame loop never stalls on disk I/O, PNG
//! decompression, or SVG rasterization. Decoded icons are uploaded once into
//! [`crate::UiRenderer`]'s shared `1024×1024` `RGBA8` GPU atlas and rendered in
//! the same single instanced draw call as text and shapes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use image::imageops::FilterType;
use tracing::{debug, info};

/// Side length (in physical pixels) of each cached icon tile in the GPU atlas.
pub const ICON_PX: u32 = 64;

/// Decoded icon ready for one-shot upload to the GPU atlas.
pub struct DecodedIcon {
    pub name: String,
    /// `ICON_PX * ICON_PX * 4` premultiplied `RGBA8` bytes, or `None` if not found.
    pub rgba: Option<Vec<u8>>,
}

/// Non-blocking handle to the background XDG icon decoder thread.
pub struct IconLoader {
    req_tx: Sender<String>,
    res_rx: Receiver<DecodedIcon>,
    wake: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

impl IconLoader {
    /// Spawns the idle background icon worker (`vitra-icons`).
    pub fn new() -> Self {
        let (req_tx, req_rx) = mpsc::channel::<String>();
        let (res_tx, res_rx) = mpsc::channel::<DecodedIcon>();
        let wake: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> = Arc::new(Mutex::new(None));
        let wake_worker = Arc::clone(&wake);

        let _ = thread::Builder::new()
            .name("vitra-icons".into())
            .spawn(move || {
                // Lazily initialize theme roots on the first icon request so startup is 0 ms.
                let mut resolver: Option<IconResolver> = None;

                while let Ok(name) = req_rx.recv() {
                    let res = resolver.get_or_insert_with(IconResolver::detect);
                    let rgba = res.load_icon(&name);
                    if res_tx.send(DecodedIcon { name, rgba }).is_err() {
                        break;
                    }
                    if let Ok(guard) = wake_worker.lock() {
                        if let Some(cb) = guard.as_ref() {
                            cb();
                        }
                    }
                }
            });

        Self { req_tx, res_rx, wake }
    }

    /// Registers a wakeup callback (e.g. `calloop::ping`) fired whenever an icon
    /// finishes decoding so the compositor repaints immediately.
    pub fn set_wake_callback(&self, cb: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.wake.lock() {
            *guard = Some(cb);
        }
    }

    /// Queues an icon name or absolute path for asynchronous background decoding.
    pub fn request(&self, name: String) {
        let _ = self.req_tx.send(name);
    }

    /// Non-blocking drain of all freshly decoded icons.
    pub fn try_recv(&self) -> Option<DecodedIcon> {
        self.res_rx.try_recv().ok()
    }
}

impl Default for IconLoader {
    fn default() -> Self {
        Self::new()
    }
}

/// XDG icon theme lookup state (lives exclusively on the background worker thread).
pub struct IconResolver {
    roots: Vec<PathBuf>,
    themes: Vec<String>,
    pixmaps: Vec<PathBuf>,
    has_rsvg: bool,
}

impl IconResolver {
    /// Detects the active user icon theme, its `Inherits=` chain, XDG icon roots,
    /// and whether `rsvg-convert` is available for SVG rasterization.
    pub fn detect() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut roots = Vec::new();
        for p in [
            format!("{home}/.local/share/icons"),
            format!("{home}/.icons"),
            format!("{home}/.local/share/flatpak/exports/share/icons"),
            "/var/lib/flatpak/exports/share/icons".to_string(),
            "/usr/local/share/icons".to_string(),
            "/usr/share/icons".to_string(),
        ] {
            let pb = PathBuf::from(p);
            if pb.is_dir() {
                roots.push(pb);
            }
        }

        let mut pixmaps = Vec::new();
        for p in [
            "/usr/share/pixmaps".to_string(),
            "/usr/local/share/pixmaps".to_string(),
            format!("{home}/.local/share/pixmaps"),
        ] {
            let pb = PathBuf::from(p);
            if pb.is_dir() {
                pixmaps.push(pb);
            }
        }

        let active = detect_active_icon_theme();
        let themes = build_theme_chain(&roots, active.as_deref());
        let has_rsvg = Command::new("rsvg-convert")
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        info!(
            "IconResolver ready: themes={:?} | roots={} | rsvg-convert={}",
            themes,
            roots.len(),
            has_rsvg
        );

        Self { roots, themes, pixmaps, has_rsvg }
    }

    /// Resolves `icon_name` to a concrete image file path following XDG Icon Theme rules.
    pub fn resolve_path(&self, icon_name: &str) -> Option<PathBuf> {
        let trimmed = icon_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let cleaned = trimmed.strip_prefix("file://").unwrap_or(trimmed);

        // 1. Direct absolute path (common for custom / AppImage / Game Launcher `.desktop` files).
        if cleaned.starts_with('/') {
            let p = PathBuf::from(cleaned);
            if p.is_file() {
                return Some(p);
            }
            return None;
        }

        // Strip known extension if the desktop file wrote `Icon=foo.png` or `Icon=foo.svg`.
        let stem = strip_known_ext(cleaned);
        let exts: &[&str] = if self.has_rsvg {
            &["png", "svg", "webp"]
        } else {
            &["png", "webp", "jpg", "jpeg"]
        };

        // Preferred crisp sizes for 26-32pt HiDPI launcher/notification icons.
        const SIZES: [&str; 9] = [
            "64x64", "48x48", "128x128", "96x96", "256x256", "scalable", "32x32", "512x512", "24x24",
        ];
        const CATS: [&str; 7] = [
            "apps", "categories", "places", "devices", "status", "mimetypes", "actions",
        ];
        // KDE Breeze uses `apps/48`, `apps/64`, `apps/32` instead of `48x48/apps`.
        const BREEZE_DIRS: [&str; 4] = ["apps/64", "apps/48", "apps/32", "categories/48"];

        // 2. Search themes in priority order.
        for theme in &self.themes {
            for root in &self.roots {
                let theme_dir = root.join(theme);
                if !theme_dir.is_dir() {
                    continue;
                }
                for size in SIZES {
                    let size_dir = theme_dir.join(size);
                    if !size_dir.is_dir() {
                        continue;
                    }
                    for cat in CATS {
                        let cat_dir = size_dir.join(cat);
                        if !cat_dir.is_dir() {
                            continue;
                        }
                        if let Some(found) = probe_dir(&cat_dir, cleaned, stem, exts) {
                            return Some(found);
                        }
                    }
                }
                for sub in BREEZE_DIRS {
                    let sub_dir = theme_dir.join(sub);
                    if !sub_dir.is_dir() {
                        continue;
                    }
                    if let Some(found) = probe_dir(&sub_dir, cleaned, stem, exts) {
                        return Some(found);
                    }
                }
            }
        }

        // 3. Direct lookup in `/usr/share/pixmaps` and icon root directories
        //    (catches e.g. `/usr/share/icons/moe.launcher.an-anime-game-launcher.png`).
        for dir in self.pixmaps.iter().chain(self.roots.iter()) {
            if let Some(found) = probe_dir(dir, cleaned, stem, exts) {
                return Some(found);
            }
        }

        None
    }

    /// Resolves and decodes `icon_name` into a `64×64` premultiplied `RGBA8` buffer.
    ///
    /// Supports an optional `"cover:<path>"` prefix for 16:10 center-cropped
    /// wallpaper gallery thumbnails (zero extra GPU textures or draw calls!).
    pub fn load_icon(&self, icon_name: &str) -> Option<Vec<u8>> {
        if let Some(raw_path) = icon_name.strip_prefix("cover:") {
            let p = Path::new(raw_path);
            let bytes = std::fs::read(p).ok()?;
            return decode_cover_thumbnail(&bytes, 16.0 / 10.0);
        }

        let path = self.resolve_path(icon_name)?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        let rgba = if ext == "svg" || ext == "svgz" {
            decode_svg_via_rsvg(&path)
        } else {
            decode_raster_file(&path)
        };

        if rgba.is_none() {
            debug!("Failed to decode icon '{}' at {}", icon_name, path.display());
        }
        rgba
    }
}

fn probe_dir(dir: &Path, raw_name: &str, stem: &str, exts: &[&str]) -> Option<PathBuf> {
    if raw_name.contains('.') {
        let exact = dir.join(raw_name);
        if exact.is_file() {
            return Some(exact);
        }
    }
    for ext in exts {
        let candidate = dir.join(format!("{stem}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn strip_known_ext(name: &str) -> &str {
    for suffix in [".png", ".svg", ".svgz", ".webp", ".jpg", ".jpeg", ".xpm"] {
        if let Some(s) = name.strip_suffix(suffix) {
            return s;
        }
    }
    name
}

fn detect_active_icon_theme() -> Option<String> {
    if let Ok(out) = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_matches('\'')
                .trim_matches('"')
                .to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }

    // Fallback: parse `~/.config/gtk-3.0/settings.ini` (`gtk-icon-theme-name=...`).
    if let Ok(home) = std::env::var("HOME") {
        if let Ok(content) = std::fs::read_to_string(format!("{home}/.config/gtk-3.0/settings.ini"))
        {
            for line in content.lines() {
                let line = line.trim();
                if let Some((k, v)) = line.split_once('=') {
                    if k.trim() == "gtk-icon-theme-name" {
                        let v = v.trim();
                        if !v.is_empty() {
                            return Some(v.to_string());
                        }
                    }
                }
            }
        }
    }

    None
}

fn build_theme_chain(roots: &[PathBuf], active: Option<&str>) -> Vec<String> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();

    let mut queue = Vec::new();
    if let Some(a) = active {
        queue.push(a.to_string());
    }
    for fallback in ["Papirus-Dark", "Papirus", "breeze-dark", "breeze", "Adwaita", "hicolor"] {
        queue.push(fallback.to_string());
    }

    let mut idx = 0;
    while idx < queue.len() {
        let theme = queue[idx].clone();
        idx += 1;
        if theme.is_empty() || !seen.insert(theme.clone()) {
            continue;
        }
        chain.push(theme.clone());

        // Common variant family fallback (e.g. `Papirus-Dark` -> `Papirus`).
        if let Some((base, _)) = theme.split_once('-') {
            if !seen.contains(base) {
                queue.insert(idx, base.to_string());
            }
        }

        // Follow `Inherits=` from `index.theme` when present.
        for root in roots {
            let index = root.join(&theme).join("index.theme");
            if let Ok(content) = std::fs::read_to_string(&index) {
                for line in content.lines() {
                    let line = line.trim();
                    if let Some(rest) = line.strip_prefix("Inherits=") {
                        for parent in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            if !seen.contains(parent) {
                                queue.push(parent.to_string());
                            }
                        }
                        break;
                    }
                }
                break;
            }
        }
    }

    chain
}

fn decode_raster_file(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    decode_image_bytes(&bytes)
}

fn decode_svg_via_rsvg(path: &Path) -> Option<Vec<u8>> {
    let px = ICON_PX.to_string();
    let out = Command::new("rsvg-convert")
        .args(["-w", &px, "-h", &px, "-a", "-f", "png"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    decode_image_bytes(&out.stdout)
}

/// Decodes PNG/JPEG/WebP bytes into a centered, aspect-preserving `ICON_PX×ICON_PX`
/// premultiplied `RGBA8` pixel buffer ready for GPU atlas upload.
pub fn decode_image_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }

    let resized = if w == ICON_PX && h == ICON_PX {
        img.to_rgba8()
    } else {
        img.resize(ICON_PX, ICON_PX, FilterType::Triangle).to_rgba8()
    };

    let (rw, rh) = (resized.width(), resized.height());
    let ox = (ICON_PX.saturating_sub(rw)) / 2;
    let oy = (ICON_PX.saturating_sub(rh)) / 2;

    let mut out = vec![0u8; (ICON_PX * ICON_PX * 4) as usize];
    let src = resized.as_raw();
    for y in 0..rh {
        let dst_row = ((oy + y) * ICON_PX + ox) as usize * 4;
        let src_row = (y * rw) as usize * 4;
        for x in 0..rw as usize {
            let si = src_row + x * 4;
            let di = dst_row + x * 4;
            let a = src[si + 3] as u32;
            // Premultiply RGB by alpha so bilinear filtering never produces dark halos.
            out[di] = ((src[si] as u32 * a + 127) / 255) as u8;
            out[di + 1] = ((src[si + 1] as u32 * a + 127) / 255) as u8;
            out[di + 2] = ((src[si + 2] as u32 * a + 127) / 255) as u8;
            out[di + 3] = a as u8;
        }
    }
    Some(out)
}

/// Decodes a wallpaper image into a `16:10`-cropped, full-bleed `ICON_PX×ICON_PX`
/// opaque premultiplied `RGBA8` tile (rendered cleanly into a `16:10` gallery card).
pub fn decode_cover_thumbnail(bytes: &[u8], target_aspect: f32) -> Option<Vec<u8>> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    // Fast pre-shrink huge 4K/5K wallpapers before exact crop & filter.
    let working = if w > 512 || h > 512 {
        img.thumbnail(384, 384)
    } else {
        img
    };
    let (ww, wh) = (working.width(), working.height());
    let src_aspect = ww as f32 / wh.max(1) as f32;
    let cropped = if src_aspect > target_aspect {
        let new_w = ((wh as f32 * target_aspect).round() as u32).clamp(1, ww);
        let cx = (ww - new_w) / 2;
        working.crop_imm(cx, 0, new_w, wh)
    } else {
        let new_h = ((ww as f32 / target_aspect).round() as u32).clamp(1, wh);
        let cy = (wh - new_h) / 2;
        working.crop_imm(0, cy, ww, new_h)
    };
    let scaled = cropped.resize_exact(ICON_PX, ICON_PX, FilterType::Triangle).to_rgba8();
    let mut out = scaled.into_raw();
    for px in out.chunks_exact_mut(4) {
        px[3] = 255;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplies_and_centers_rgba_icon() {
        // Build a tiny 2x2 PNG in memory with semi-transparent red.
        let mut buf = image::RgbaImage::new(2, 2);
        for p in buf.pixels_mut() {
            *p = image::Rgba([200, 100, 50, 128]);
        }
        let mut png = Vec::new();
        buf.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();

        let out = decode_image_bytes(&png).unwrap();
        assert_eq!(out.len(), (ICON_PX * ICON_PX * 4) as usize);
        // Center pixel should be roughly premultiplied (200 * 128 / 255 ≈ 100).
        let ci = ((ICON_PX / 2) * ICON_PX + (ICON_PX / 2)) as usize * 4;
        assert!((out[ci] as i32 - 100).abs() <= 2);
        assert_eq!(out[ci + 3], 128);
    }

    #[test]
    fn strip_ext_handles_common_formats() {
        assert_eq!(strip_known_ext("firefox.png"), "firefox");
        assert_eq!(strip_known_ext("discord.svg"), "discord");
        assert_eq!(strip_known_ext("org.mozilla.firefox"), "org.mozilla.firefox");
    }
}
