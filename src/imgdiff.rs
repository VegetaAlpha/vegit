//! Pictures in the diff panel: a changed PNG / JPEG / GIF / WebP … shows Before | After side by
//! side (like Fork) instead of "binary file", with a checkerboard behind see-through parts.
//!
//! The screen asks [`Loader::get`] for the two copies it shows; a worker thread reads them (gix
//! for a commit / the index, the disk for the working tree — no git process) and decodes them,
//! and the next frame draws them. Terminals without pictures get them as coloured cells
//! (ratatui-image's halfblocks), like everything else drawn as a picture.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use image::{DynamicImage, Rgba, RgbaImage, imageops};
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;

/// Where one copy of a picture is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Src {
    /// `path` in commit `rev`.
    Rev(gix::ObjectId, String),
    /// The staged copy, with the index file's modified time (ns) and size: staging again is a
    /// new picture.
    Index(String, u128, u64),
    /// The file on disk, with its modified time (ns) and size: a new save is a new picture.
    Work(String, u128, u64),
}

impl Src {
    /// The same file on the same side (the disk, the index), whatever version: while a new
    /// version decodes, the last one stays on screen instead of "loading…".
    fn slot(&self) -> Option<(u8, &str)> {
        match self {
            Src::Rev(..) => None,
            Src::Index(p, ..) => Some((1, p)),
            Src::Work(p, ..) => Some((2, p)),
        }
    }

    /// The staged copy as it is now (`git_dir`: where the index file is).
    pub fn index(git_dir: &Path, path: &str) -> Src {
        let (mtime, len) = stamp(&git_dir.join("index"));
        Src::Index(path.to_string(), mtime, len)
    }

    /// The file on disk as it is now.
    pub fn work(workdir: &Path, path: &str) -> Src {
        let (mtime, len) = stamp(&workdir.join(path));
        Src::Work(path.to_string(), mtime, len)
    }
}

/// A file's modified time (ns) and size; (0, 0) when it can't be read.
fn stamp(file: &Path) -> (u128, u64) {
    let meta = std::fs::metadata(file).ok();
    let mtime = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    (mtime, meta.map_or(0, |m| m.len()))
}

/// A decoded picture: at most [`MAX_SIDE`] pixels a side, with its real size.
pub struct Pic {
    pub img: RgbaImage,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    /// A JPEG file: a photo, sent to the terminal as JPEG too (a fraction of a PNG's size).
    pub jpeg: bool,
}

impl Pic {
    /// Memory the decoded pixels take.
    fn mem(&self) -> usize {
        self.img.as_raw().len()
    }
}

pub type Loaded = Result<Arc<Pic>, String>;

/// Larger pictures are shrunk once decoded: the panel never needs more.
const MAX_SIDE: u32 = 2048;
/// Files larger than this are not read.
const MAX_BYTES: usize = 100 << 20;
/// Decoded pictures kept, in bytes of pixels (the oldest go first).
const CACHE_BYTES: usize = 64 << 20;
/// After the window is resized, the picture drawn at the last size stays on screen until the
/// new size is ready; any other time a picture only shows once drawn at its own size (sending
/// a stand-in first meant two pictures for one, ~1 MB each for a photo).
const STAND_IN_AFTER_RESIZE: Duration = Duration::from_millis(800);

/// A picture this build can decode, by its file name (`.png`, `.jpg`, `.gif`, `.webp`, …).
pub fn is_image(path: &str) -> bool {
    image::ImageFormat::from_path(path).is_ok_and(|f| f.reading_enabled())
}

/// A picture as drawn: (copy, cells wide, cells high).
pub type DrawKey = (Src, u16, u16);

/// Work for the picture thread.
enum Job {
    Load(PathBuf, Src),
    /// Fit `pic` into `key`'s cells and encode it for the terminal (`cell`: pixels of a cell).
    Draw { key: DrawKey, pic: Arc<Pic>, cell: (f32, f32), picker: Box<Picker> },
}

enum Done {
    Loaded(Src, Loaded),
    Drawn(DrawKey, Option<Protocol>),
    /// A newer size of the same picture was asked for meanwhile: this one was skipped.
    Skipped(DrawKey),
}

/// Reads, decodes and draws pictures on a thread of its own (started at the first request):
/// nothing heavy runs on the screen's thread.
#[derive(Default)]
pub struct Loader {
    tx: Option<Sender<Job>>,
    rx: Option<Receiver<Done>>,
    cache: HashMap<Src, Loaded>,
    /// The cache's keys, oldest first.
    order: VecDeque<Src>,
    wanted: HashSet<Src>,
    /// The last pictures handed to the terminal, newest last.
    drawn: Vec<(DrawKey, Protocol)>,
    drawing: HashSet<DrawKey>,
    failed: HashSet<DrawKey>,
    /// Until then a picture drawn at another size may stand in (see [`STAND_IN_AFTER_RESIZE`]).
    stand_in_until: Option<Instant>,
}

impl Loader {
    fn send(&mut self, job: Job) {
        if self.tx.is_none() {
            let (tx, req) = channel::<Job>();
            let (done, rx) = channel();
            std::thread::spawn(move || work(req, done));
            self.tx = Some(tx);
            self.rx = Some(rx);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(job);
        }
    }

    /// The picture and the copy it is of: `src` once it is ready; until then `src` is asked for
    /// (once) and the newest version of the same file comes back while it decodes, or `None`.
    pub fn get(&mut self, workdir: &Path, src: &Src) -> Option<(Src, Loaded)> {
        if let Some(l) = self.cache.get(src) {
            return Some((src.clone(), l.clone()));
        }
        if self.wanted.insert(src.clone()) {
            self.send(Job::Load(workdir.to_path_buf(), src.clone()));
        }
        let slot = src.slot()?;
        let last = self.order.iter().rev().find(|k| k.slot() == Some(slot) && self.cache.get(*k).is_some_and(|l| l.is_ok()))?;
        Some((last.clone(), self.cache[last].clone()))
    }

    /// The window was resized: the pictures on screen may stand in for their new sizes a moment.
    pub fn resized(&mut self) {
        self.stand_in_until = Some(Instant::now() + STAND_IN_AFTER_RESIZE);
    }

    /// The picture drawn for `key`'s cells, with its size in cells. Not drawn yet: it is asked
    /// for (once), and meanwhile a size that fits comes back of another version of the same file
    /// (the one on screen until now) or, right after a window resize, of the same copy; or `None`.
    pub fn drawn(&mut self, key: &DrawKey, pic: &Arc<Pic>, cell: (f32, f32), picker: &Picker) -> Option<((u16, u16), &Protocol)> {
        if let Some(i) = self.drawn.iter().position(|(k, _)| k == key) {
            return Some(((key.1, key.2), &self.drawn[i].1));
        }
        if !self.failed.contains(key) && self.drawing.insert(key.clone()) {
            self.send(Job::Draw { key: key.clone(), pic: pic.clone(), cell, picker: Box::new(picker.clone()) });
        }
        let resizing = self.stand_in_until.is_some_and(|t| Instant::now() <= t);
        let slot = key.0.slot();
        self.drawn
            .iter()
            .rev()
            .find(|(k, _)| {
                let other_version = slot.is_some() && k.0 != key.0 && k.0.slot() == slot;
                let fits = k.1 <= key.1 && k.2 <= key.2;
                fits && (other_version || (resizing && k.0 == key.0))
            })
            .map(|(k, p)| ((k.1, k.2), p))
    }

    /// Takes what the thread finished; true when something arrived (draw again).
    pub fn drain(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        let got: Vec<Done> = rx.try_iter().collect();
        let any = !got.is_empty();
        for d in got {
            match d {
                Done::Loaded(src, l) => {
                    self.wanted.remove(&src);
                    self.keep(src, l);
                }
                Done::Drawn(key, p) => {
                    self.drawing.remove(&key);
                    match p {
                        Some(p) => {
                            if self.drawn.len() >= 6 {
                                self.drawn.remove(0);
                            }
                            self.drawn.push((key, p));
                        }
                        None => {
                            self.failed.insert(key);
                        }
                    }
                }
                Done::Skipped(key) => {
                    self.drawing.remove(&key);
                }
            }
        }
        any
    }

    /// Caches a decoded picture; the oldest go while the pixels kept pass [`CACHE_BYTES`]
    /// (the newest always stays).
    fn keep(&mut self, src: Src, l: Loaded) {
        let mem = |l: &Loaded| l.as_ref().map_or(0, |p| p.mem());
        if self.cache.insert(src.clone(), l).is_none() {
            self.order.push_back(src);
        }
        let mut total: usize = self.cache.values().map(mem).sum();
        while total > CACHE_BYTES && self.order.len() > 1 {
            let Some(old) = self.order.pop_front() else { break };
            total -= self.cache.remove(&old).as_ref().map_or(0, mem);
        }
    }

    /// Pictures asked for and not decoded / drawn yet.
    pub fn busy(&self) -> bool {
        !self.wanted.is_empty() || !self.drawing.is_empty()
    }
}

/// The picture thread: decodes every request; of several sizes of one picture asked for while
/// it was busy (a window being resized) only the newest is drawn.
fn work(req: Receiver<Job>, done: Sender<Done>) {
    while let Ok(first) = req.recv() {
        let mut jobs = vec![first];
        jobs.extend(req.try_iter());
        let newest: HashMap<Src, DrawKey> = jobs
            .iter()
            .filter_map(|j| match j {
                Job::Draw { key, .. } => Some((key.0.clone(), key.clone())),
                Job::Load(..) => None,
            })
            .collect();
        for job in jobs {
            let out = match job {
                Job::Load(wd, src) => {
                    let r = load(&wd, &src).map(Arc::new);
                    Done::Loaded(src, r)
                }
                Job::Draw { key, .. } if newest.get(&key.0) != Some(&key) => Done::Skipped(key),
                Job::Draw { key, pic, cell, picker } => {
                    let p = encode(&pic, key.1, key.2, cell, &picker);
                    Done::Drawn(key, p)
                }
            };
            if done.send(out).is_err() {
                return;
            }
        }
    }
}

/// The picture fitted to `cols × rows` cells, in the terminal's protocol: the iTerm2 protocol
/// takes a 2× picture sized in cells (sharp on Retina, like the graph) — a photo as JPEG —,
/// others ratatui-image's.
fn encode(pic: &Pic, cols: u16, rows: u16, cell: (f32, f32), picker: &Picker) -> Option<Protocol> {
    let scale = crate::termimg::graph_scale(picker.protocol_type(), picker.tmux_detected());
    let size = ratatui::layout::Size::new(cols, rows);
    let iterm2 = |data| Protocol::ITerm2(ratatui_image::protocol::iterm2::Iterm2 { data, size, is_tmux: false });
    if scale > 1.0 && pic.jpeg {
        return crate::termimg::iterm2_jpeg_in_cells(&photo(pic, cols, rows, (cell.0 * scale, cell.1 * scale)), size).map(iterm2);
    }
    let img = picture(pic, cols, rows, (cell.0 * scale, cell.1 * scale));
    if scale > 1.0 {
        crate::termimg::iterm2_in_cells(&img, size).map(iterm2)
    } else {
        picker.new_protocol(img, size, ratatui_image::Resize::Fit(None)).ok()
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

/// The copy's bytes. Its size is checked first (the file's length, the object's header): a
/// huge file is refused without being read.
fn read(workdir: &Path, src: &Src) -> Result<Vec<u8>, String> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    let too_large = |n: u64| (n > MAX_BYTES as u64).then(|| format!("{} — too large to show", size_text(n)));
    match src {
        Src::Work(path, ..) => {
            let file = workdir.join(path);
            if let Some(m) = std::fs::metadata(&file).ok().and_then(|m| too_large(m.len())) {
                return Err(m);
            }
            std::fs::read(file).map_err(|x| e(&x))
        }
        Src::Rev(rev, path) => {
            let repo = gix::open(workdir).map_err(|x| e(&x))?;
            let tree = repo.find_commit(*rev).map_err(|x| e(&x))?.tree().map_err(|x| e(&x))?;
            let entry = tree.lookup_entry_by_path(path).map_err(|x| e(&x))?.ok_or("not in that commit")?;
            object(&repo, entry.object_id())
        }
        Src::Index(path, ..) => {
            let repo = gix::open(workdir).map_err(|x| e(&x))?;
            let index = repo.index_or_empty().map_err(|x| e(&x))?;
            let id = index.entry_by_path(path.as_bytes().into()).ok_or("not staged")?.id;
            object(&repo, id)
        }
    }
}

/// An object's bytes, refused from its header when larger than [`MAX_BYTES`].
fn object(repo: &gix::Repository, id: gix::ObjectId) -> Result<Vec<u8>, String> {
    if let Ok(h) = repo.find_header(id)
        && h.size() > MAX_BYTES as u64
    {
        return Err(format!("{} — too large to show", size_text(h.size())));
    }
    Ok(repo.find_object(id).map_err(|x| x.to_string())?.detach().data)
}

/// Bytes → picture (the format from the bytes themselves, not the file name).
pub fn decode(data: &[u8]) -> Result<Pic, String> {
    let mut r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(512 << 20);
    r.limits(limits);
    let jpeg = r.format() == Some(image::ImageFormat::Jpeg);
    let img = r.decode().map_err(|e| e.to_string())?;
    let (width, height) = (img.width(), img.height());
    let img = if width.max(height) > MAX_SIDE { img.thumbnail(MAX_SIDE, MAX_SIDE) } else { img };
    Ok(Pic { img: img.to_rgba8(), width, height, bytes: data.len() as u64, jpeg })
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
/// Side by side: pictures, a blank row, the captions. Stacked: picture, caption, blank row,
/// picture, caption — both halves the same height.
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
    let stack = shown(cols.saturating_sub(2), rows.saturating_sub(3) / 2);
    stack > side
}

/// The picture drawn into `cols × rows` cells of `cell` pixels: as large as fits, centred, a
/// checkerboard behind it (see-through parts show it), transparent around it (the terminal's
/// own background shows there, as around the graph).
pub fn canvas(pic: &Pic, cols: u16, rows: u16, cell: (f32, f32)) -> RgbaImage {
    // a big picture shown larger than its pixels: draw it at its own size, the terminal
    // enlarges the whole canvas to the cells anyway (enlarging here = work for nothing).
    // Small icons are enlarged here, with sharp pixels.
    let (w0, h0) = (pic.img.width().max(1) as f32, pic.img.height().max(1) as f32);
    let grow = (cols as f32 * cell.0 / w0).min(rows as f32 * cell.1 / h0);
    let cell = if grow > 1.0 && w0 * h0 >= 250_000.0 { (cell.0 / grow, cell.1 / grow) } else { cell };
    let (cw, ch) = ((cols as f32 * cell.0).round().max(1.0) as u32, (rows as f32 * cell.1).round().max(1.0) as u32);
    let mut out = RgbaImage::new(cw, ch);
    let (w, h) = (pic.img.width().max(1), pic.img.height().max(1));
    let s = (cw as f32 / w as f32).min(ch as f32 / h as f32);
    let (iw, ih) = (((w as f32 * s).round() as u32).clamp(1, cw), ((h as f32 * s).round() as u32).clamp(1, ch));
    let (ox, oy) = ((cw - iw) / 2, (ch - ih) / 2);
    // enlarging a tiny icon smoothly blurs it: keep its pixels sharp then
    let filter = if iw >= w { imageops::FilterType::Nearest } else { imageops::FilterType::Triangle };
    let resized;
    let scaled = if (iw, ih) == (w, h) {
        &pic.img
    } else {
        resized = imageops::resize(&pic.img, iw, ih, filter);
        &resized
    };
    // the checkerboard and the picture over it in one pass (integer blend: the image crate's
    // overlay blends in floats, several times slower on a big picture)
    let square = ((cell.0 * 0.75).round() as u32).max(2);
    for (x, y, px) in scaled.enumerate_pixels() {
        let dark = ((x / square) + (y / square)).is_multiple_of(2);
        let bg: [u32; 3] = if dark { [0x2b, 0x2e, 0x35] } else { [0x35, 0x39, 0x43] };
        let [r, g, b, a] = px.0;
        let mix = |c: u8, k: usize| ((c as u32 * a as u32 + bg[k] * (255 - a as u32) + 127) / 255) as u8;
        let p = if a == 255 { Rgba([r, g, b, 255]) } else { Rgba([mix(r, 0), mix(g, 1), mix(b, 2), 255]) };
        out.put_pixel(ox + x, oy + y, p);
    }
    out
}

/// A photo (no see-through parts) for `cols × rows` cells, without the margins `canvas` adds:
/// the terminal fits it into the cells keeping its shape, so it never needs to be larger than
/// its own pixels (a big one is shrunk to what the cells show).
pub fn photo(pic: &Pic, cols: u16, rows: u16, cell: (f32, f32)) -> image::RgbImage {
    let (w, h) = (pic.img.width().max(1), pic.img.height().max(1));
    let (cw, ch) = (cols as f32 * cell.0, rows as f32 * cell.1);
    let s = (cw / w as f32).min(ch / h as f32);
    let rgba = if s >= 1.0 {
        pic.img.clone()
    } else {
        let (iw, ih) = (((w as f32 * s).round() as u32).max(1), ((h as f32 * s).round() as u32).max(1));
        imageops::resize(&pic.img, iw, ih, imageops::FilterType::Triangle)
    };
    DynamicImage::ImageRgba8(rgba).into_rgb8()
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

    /// `VEGIT_BENCH_PNG=<file> cargo test --release -- --ignored picture_steps --nocapture`
    #[test]
    #[ignore]
    fn picture_steps_take() {
        let Some(path) = std::env::var_os("VEGIT_BENCH_PNG") else { return };
        let data = std::fs::read(path).unwrap();
        let t = std::time::Instant::now();
        let pic = decode(&data).unwrap();
        let decode_t = t.elapsed();
        // a stacked half in a big review panel (≈ the user's screenshot), cells 9×19, 2× for iTerm2
        let (c, r) = fit(pic.width, pic.height, 180, 38, (9.0, 19.0));
        let t = std::time::Instant::now();
        let img = picture(&pic, c, r, (18.0, 38.0));
        let canvas_t = t.elapsed();
        let t = std::time::Instant::now();
        let seq = crate::termimg::iterm2_in_cells(&img, ratatui::layout::Size::new(c, r)).unwrap();
        let encode_t = t.elapsed();
        println!("decode {decode_t:?} (worker) | canvas {canvas_t:?} | png+base64 for iTerm2 {encode_t:?} → {} KB sent once | {c}×{r} cells, {}×{} px", seq.len() / 1024, img.width(), img.height());
    }

    #[test]
    fn photos_are_jpeg_without_margins() {
        let mut jpg = Vec::new();
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(400, 200, Rgba([10, 120, 200, 255]))).write_to(&mut std::io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg).unwrap();
        let pic = decode(&jpg).unwrap();
        assert!(pic.jpeg, "a JPEG file is a photo");
        assert!(!decode(&png(4, 4, [0, 0, 0, 255])).unwrap().jpeg);
        // shrunk to what the cells show, keeping its shape, no margins
        let small = photo(&pic, 10, 10, (9.0, 19.0)); // 90×190 px of cells
        assert_eq!((small.width(), small.height()), (90, 45));
        // never enlarged: the terminal fits it into the cells
        let big = photo(&pic, 100, 40, (18.0, 38.0));
        assert_eq!((big.width(), big.height()), (400, 200));
        let seq = crate::termimg::iterm2_jpeg_in_cells(&big, ratatui::layout::Size::new(100, 40)).unwrap();
        assert!(seq.contains("preserveAspectRatio=1"), "iTerm2 keeps its shape");
    }

    #[test]
    fn a_huge_file_is_refused_without_reading_it() {
        let dir = std::env::temp_dir().join(format!("vegit-imgdiff-huge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // a sparse file: 200 MB long, nothing on disk
        std::fs::File::create(dir.join("huge.png")).unwrap().set_len(200 << 20).unwrap();
        let e = read(&dir, &Src::work(&dir, "huge.png")).unwrap_err();
        assert!(e.contains("too large"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cache_keeps_the_newest_pictures_within_its_budget() {
        let mut l = Loader::default();
        let pic = |side: u32| Ok(Arc::new(decode(&png(side, side, [1, 2, 3, 255])).unwrap()));
        // 2048² RGBA = 16 MB each: five do not fit in 64 MB
        for i in 0..5 {
            l.keep(Src::Index(format!("{i}.png"), 0, 0), pic(2048));
        }
        assert_eq!(l.cache.len(), 4);
        assert!(!l.cache.contains_key(&Src::Index("0.png".into(), 0, 0)), "the oldest went first");
        assert!(l.cache.contains_key(&Src::Index("4.png".into(), 0, 0)));
        // one larger than the budget still stays (the one on screen)
        let mut l = Loader::default();
        l.keep(Src::Index("a".into(), 0, 0), pic(10));
        l.cache.insert(Src::Index("b".into(), 0, 0), pic(10));
        l.order.push_back(Src::Index("b".into(), 0, 0));
        assert_eq!(l.cache.len(), 2);
    }

    #[test]
    fn a_stand_in_only_right_after_a_resize() {
        let mut l = Loader::default();
        let pic = Arc::new(decode(&png(64, 64, [1, 2, 3, 255])).unwrap());
        let src = Src::Index("a.png".into(), 0, 0);
        let size = ratatui::layout::Size::new(10, 5);
        let proto = Protocol::ITerm2(ratatui_image::protocol::iterm2::Iterm2 { data: String::new(), size, is_tmux: false });
        l.drawn.push(((src.clone(), 10, 5), proto));
        let picker = Picker::halfblocks();
        // another layout (another commit, the panel split differently): wait for the real size
        assert!(l.drawn(&(src.clone(), 12, 6), &pic, (9.0, 19.0), &picker).is_none());
        // the window is being resized: the last size stays meanwhile
        l.resized();
        assert_eq!(l.drawn(&(src.clone(), 14, 7), &pic, (9.0, 19.0), &picker).map(|(s, _)| s), Some((10, 5)));
    }

    #[test]
    fn an_edited_picture_shows_the_new_version_without_a_blank() {
        use ratatui::widgets::Widget;
        let dir = std::env::temp_dir().join(format!("vegit-imgdiff-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), png(64, 64, [255, 0, 0, 255])).unwrap();
        let picker = Picker::halfblocks();
        // one frame as draw_pictures does it: the colour in the middle of the panel, None = blank
        let frame = |l: &mut Loader, src: &Src| -> Option<ratatui::style::Color> {
            let (shown, Ok(pic)) = l.get(&dir, src)? else { return None };
            let (_, p) = l.drawn(&(shown, 10, 5), &pic, (9.0, 19.0), &picker)?;
            let rect = ratatui::layout::Rect::new(0, 0, 10, 5);
            let mut buf = ratatui::buffer::Buffer::empty(rect);
            ratatui_image::Image::new(p).render(rect, &mut buf);
            Some(buf[(5u16, 2u16)].fg)
        };
        // every frame until the picture thread is done
        let frames = |l: &mut Loader, src: &Src| {
            let mut seen = vec![frame(l, src)];
            for _ in 0..1000 {
                l.drain();
                seen.push(frame(l, src));
                if !l.busy() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            seen
        };
        let red = Some(ratatui::style::Color::Rgb(255, 0, 0));
        let blue = Some(ratatui::style::Color::Rgb(0, 0, 255));
        let mut l = Loader::default();
        let v1 = Src::work(&dir, "a.png");
        assert_eq!(frames(&mut l, &v1).last(), Some(&red));
        // saved again at the same size
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(dir.join("a.png"), png(64, 64, [0, 0, 255, 255])).unwrap();
        let v2 = Src::work(&dir, "a.png");
        assert_ne!(v1, v2);
        let seen = frames(&mut l, &v2);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(seen.iter().all(|c| *c == red || *c == blue), "the panel went blank: {seen:?}");
        assert_eq!(seen.last(), Some(&blue));
    }

    #[test]
    fn sizes_read_like_a_file_manager() {
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(2048), "2.0 KB");
        assert_eq!(size_text(3 << 20), "3.0 MB");
    }
}
