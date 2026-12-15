//! Pictures in the diff panel: a changed PNG / JPEG / GIF / WebP … shows Before | After side by
//! side (like Fork) instead of "binary file", with a checkerboard behind see-through parts.
//!
//! The screen asks [`Loader::get`] for the two copies it shows; a worker thread reads them (gix
//! for a commit / the index, the disk for the working tree — no git process) and decodes them,
//! and the next frame draws them. Terminals without pictures get them as coloured cells
//! (ratatui-image's halfblocks), like everything else drawn as a picture.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use image::{DynamicImage, Rgba, RgbaImage, imageops};

/// Where one copy of a picture is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Src {
    /// `path` in commit `rev`.
    Rev(gix::ObjectId, String),
    /// The staged copy; `gen` = the status generation (the index changes in place).
    Index(String, u64),
    /// The file on disk, with its modified time (ns) and size: a new save is a new picture.
    Work(String, u128, u64),
}

impl Src {
    /// The same file on the same side (the disk, the index), whatever version: while a new
    /// version decodes, the last one stays on screen instead of "loading…".
    fn slot(&self) -> Option<(u8, &str)> {
        match self {
            Src::Rev(..) => None,
            Src::Index(p, _) => Some((1, p)),
            Src::Work(p, ..) => Some((2, p)),
        }
    }

    /// The file on disk as it is now.
    pub fn work(workdir: &Path, path: &str) -> Src {
        let meta = std::fs::metadata(workdir.join(path)).ok();
        let mtime = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        Src::Work(path.to_string(), mtime, meta.map_or(0, |m| m.len()))
    }
}

/// A decoded picture: at most [`MAX_SIDE`] pixels a side, with its real size.
pub struct Pic {
    pub img: RgbaImage,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

pub type Loaded = Result<Arc<Pic>, String>;

/// Larger pictures are shrunk once decoded: the panel never needs more.
const MAX_SIDE: u32 = 2048;
/// Files larger than this are not read.
const MAX_BYTES: usize = 100 << 20;

/// A picture this build can decode, by its file name (`.png`, `.jpg`, `.gif`, `.webp`, …).
pub fn is_image(path: &str) -> bool {
    image::ImageFormat::from_path(path).is_ok_and(|f| f.reading_enabled())
}

/// Reads and decodes pictures on a thread of its own (started at the first request).
#[derive(Default)]
pub struct Loader {
    tx: Option<Sender<(PathBuf, Src)>>,
    rx: Option<Receiver<(Src, Loaded)>>,
    cache: HashMap<Src, Loaded>,
    wanted: HashSet<Src>,
}

impl Loader {
    /// The picture if it is ready; otherwise it is asked for (once) and the last version of the
    /// same file comes back while it decodes, or `None`.
    pub fn get(&mut self, workdir: &Path, src: &Src) -> Option<Loaded> {
        if let Some(l) = self.cache.get(src) {
            return Some(l.clone());
        }
        if self.wanted.insert(src.clone()) {
            if self.tx.is_none() {
                let (tx, req) = channel::<(PathBuf, Src)>();
                let (done, rx) = channel();
                std::thread::spawn(move || {
                    for (wd, src) in req {
                        let r = load(&wd, &src).map(Arc::new);
                        if done.send((src, r)).is_err() {
                            break;
                        }
                    }
                });
                self.tx = Some(tx);
                self.rx = Some(rx);
            }
            if let Some(tx) = &self.tx {
                let _ = tx.send((workdir.to_path_buf(), src.clone()));
            }
        }
        let slot = src.slot()?;
        self.cache.iter().find(|(k, l)| k.slot() == Some(slot) && l.is_ok()).map(|(_, l)| l.clone())
    }

    /// Takes what the worker finished; true when something arrived (draw again).
    pub fn drain(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        let got: Vec<(Src, Loaded)> = rx.try_iter().collect();
        for (src, l) in &got {
            self.wanted.remove(src);
            if self.cache.len() >= 24 {
                self.cache.clear();
            }
            self.cache.insert(src.clone(), l.clone());
        }
        !got.is_empty()
    }

    /// Pictures asked for and not decoded yet.
    pub fn busy(&self) -> bool {
        !self.wanted.is_empty()
    }
}

/// `path` is a file in commit `rev`.
pub fn in_commit(workdir: &Path, rev: gix::ObjectId, path: &str) -> bool {
    let Ok(repo) = gix::open(workdir) else { return false };
    repo.find_commit(rev).ok().and_then(|c| c.tree().ok()).and_then(|t| t.lookup_entry_by_path(path).ok().flatten()).is_some()
}

fn load(workdir: &Path, src: &Src) -> Result<Pic, String> {
    let data = read(workdir, src)?;
    if data.len() > MAX_BYTES {
        return Err(format!("{} — too large to show", size_text(data.len() as u64)));
    }
    decode(&data)
}

fn read(workdir: &Path, src: &Src) -> Result<Vec<u8>, String> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    match src {
        Src::Work(path, ..) => std::fs::read(workdir.join(path)).map_err(|x| e(&x)),
        Src::Rev(rev, path) => {
            let repo = gix::open(workdir).map_err(|x| e(&x))?;
            let tree = repo.find_commit(*rev).map_err(|x| e(&x))?.tree().map_err(|x| e(&x))?;
            let entry = tree.lookup_entry_by_path(path).map_err(|x| e(&x))?.ok_or("not in that commit")?;
            Ok(entry.object().map_err(|x| e(&x))?.detach().data)
        }
        Src::Index(path, _) => {
            let repo = gix::open(workdir).map_err(|x| e(&x))?;
            let index = repo.index_or_empty().map_err(|x| e(&x))?;
            let id = index.entry_by_path(path.as_bytes().into()).ok_or("not staged")?.id;
            Ok(repo.find_object(id).map_err(|x| e(&x))?.detach().data)
        }
    }
}

/// Bytes → picture (the format from the bytes themselves, not the file name).
pub fn decode(data: &[u8]) -> Result<Pic, String> {
    let mut r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(512 << 20);
    r.limits(limits);
    let img = r.decode().map_err(|e| e.to_string())?;
    let (width, height) = (img.width(), img.height());
    let img = if width.max(height) > MAX_SIDE { img.thumbnail(MAX_SIDE, MAX_SIDE) } else { img };
    Ok(Pic { img: img.to_rgba8(), width, height, bytes: data.len() as u64 })
}

/// "2.0 KB", "1.4 MB", "512 B".
pub fn size_text(n: u64) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// The cells a `w × h` picture takes inside `cols × rows` cells of `cell` pixels, keeping its
/// shape; small pictures are enlarged at most 2×.
pub fn fit(w: u32, h: u32, cols: u16, rows: u16, cell: (f32, f32)) -> (u16, u16) {
    if w == 0 || h == 0 || cols == 0 || rows == 0 {
        return (0, 0);
    }
    let s = (cols as f32 * cell.0 / w as f32).min(rows as f32 * cell.1 / h as f32).min(2.0);
    let c = (w as f32 * s / cell.0).round().clamp(1.0, cols as f32) as u16;
    let r = (h as f32 * s / cell.1).round().clamp(1.0, rows as f32) as u16;
    (c, r)
}

/// Columns between Before and After when side by side.
pub const GAP: u16 = 2;

/// Before above After (else side by side) in a panel of `cols × rows` cells: whichever shows
/// the pictures larger — wide pictures in a tall panel stack, tall ones in a wide panel don't.
/// Each layout keeps a caption row under every picture (and a blank row above it).
pub fn stacked(sizes: &[(u32, u32)], cols: u16, rows: u16, cell: (f32, f32)) -> bool {
    if sizes.is_empty() {
        return false;
    }
    let shown = |c: u16, r: u16| -> f32 {
        sizes
            .iter()
            .map(|&(w, h)| {
                let (a, b) = fit(w, h, c, r, cell);
                a as f32 * b as f32
            })
            .sum()
    };
    let side = shown(cols.saturating_sub(2 + GAP) / 2, rows.saturating_sub(2));
    let stack = shown(cols.saturating_sub(2), (rows / 2).saturating_sub(2));
    stack > side
}

/// The picture drawn into `cols × rows` cells of `cell` pixels: as large as fits, centred, a
/// checkerboard behind it (see-through parts show it), transparent around it (the terminal's
/// own background shows there, as around the graph).
pub fn canvas(pic: &Pic, cols: u16, rows: u16, cell: (f32, f32)) -> RgbaImage {
    let (cw, ch) = ((cols as f32 * cell.0).round().max(1.0) as u32, (rows as f32 * cell.1).round().max(1.0) as u32);
    let mut out = RgbaImage::new(cw, ch);
    let (w, h) = (pic.img.width().max(1), pic.img.height().max(1));
    let s = (cw as f32 / w as f32).min(ch as f32 / h as f32);
    let (iw, ih) = (((w as f32 * s).round() as u32).clamp(1, cw), ((h as f32 * s).round() as u32).clamp(1, ch));
    let (ox, oy) = ((cw - iw) / 2, (ch - ih) / 2);
    let square = ((cell.0 * 0.75).round() as u32).max(4);
    for y in 0..ih {
        for x in 0..iw {
            let dark = ((x / square) + (y / square)).is_multiple_of(2);
            out.put_pixel(ox + x, oy + y, if dark { Rgba([0x2b, 0x2e, 0x35, 255]) } else { Rgba([0x35, 0x39, 0x43, 255]) });
        }
    }
    // enlarging a tiny icon smoothly blurs it: keep its pixels sharp then
    let filter = if iw >= w { imageops::FilterType::Nearest } else { imageops::FilterType::Triangle };
    let scaled = imageops::resize(&pic.img, iw, ih, filter);
    imageops::overlay(&mut out, &scaled, ox as i64, oy as i64);
    out
}

/// `canvas` as the picture handed to the terminal.
pub fn picture(pic: &Pic, cols: u16, rows: u16, cell: (f32, f32)) -> DynamicImage {
    DynamicImage::ImageRgba8(canvas(pic, cols, rows, cell))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, Rgba(px));
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn knows_pictures_by_name() {
        for p in ["a.png", "dir/B.PNG", "x.jpg", "x.jpeg", "x.gif", "x.webp", "x.bmp", "x.ico"] {
            assert!(is_image(p), "{p}");
        }
        for p in ["a.svg", "a.psd", "a.txt", "Makefile", "a.png.orig"] {
            assert!(!is_image(p), "{p}");
        }
    }

    #[test]
    fn decodes_by_content_and_keeps_the_real_size() {
        let p = decode(&png(3000, 1000, [255, 0, 0, 255])).unwrap();
        assert_eq!((p.width, p.height), (3000, 1000));
        assert_eq!(p.img.width(), MAX_SIDE, "shrunk once decoded");
        assert!(decode(b"not a picture").is_err());
    }

    #[test]
    fn fits_cells_keeping_the_shape() {
        let cell = (9.0, 19.0);
        // a square picture in a wide, short area: limited by the height
        let (c, r) = fit(256, 256, 38, 9, cell);
        assert_eq!(r, 9);
        assert!((c as f32 * 9.0 - r as f32 * 19.0).abs() <= 9.0, "square on screen: {c}×{r}");
        // a tiny icon is enlarged at most 2×
        assert_eq!(fit(16, 16, 80, 40, cell), (4, 2));
        assert_eq!(fit(0, 10, 10, 10, cell), (0, 0));
    }

    #[test]
    fn canvas_centres_the_picture_over_a_checkerboard() {
        let pic = decode(&png(10, 10, [0, 0, 0, 0])).unwrap(); // fully see-through
        let img = canvas(&pic, 6, 2, (9.0, 19.0)); // 54×38 px, the picture 38×38 in the middle
        assert_eq!((img.width(), img.height()), (54, 38));
        assert_eq!(img.get_pixel(0, 0)[3], 0, "transparent around it");
        assert_eq!(img.get_pixel(27, 19)[3], 255, "checkerboard behind it");
        let solid = decode(&png(10, 10, [200, 10, 10, 255])).unwrap();
        assert_eq!(canvas(&solid, 6, 2, (9.0, 19.0)).get_pixel(27, 19), &Rgba([200, 10, 10, 255]));
    }

    #[test]
    fn stacks_wide_pictures_in_a_tall_panel() {
        let cell = (9.0, 19.0);
        let wide = [(2880, 1520), (2880, 1520)];
        let tall = [(600, 1200), (600, 1200)];
        // a tall panel (the user's review zoom): wide screenshots go one above the other
        assert!(stacked(&wide, 110, 70, cell));
        // a wide, short panel: side by side
        assert!(!stacked(&wide, 150, 14, cell));
        assert!(!stacked(&tall, 110, 70, cell));
        // nothing known yet: side by side
        assert!(!stacked(&[], 110, 70, cell));
    }

    #[test]
    fn sizes_read_like_a_file_manager() {
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(2048), "2.0 KB");
        assert_eq!(size_text(3 << 20), "3.0 MB");
    }
}
