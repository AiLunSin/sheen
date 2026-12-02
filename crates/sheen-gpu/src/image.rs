//! Pixels in, pixels out.
//!
//! Two jobs that have nothing to do with the GPU:
//!
//! * **A stand-in desktop.** A refractive effect is invisible on a flat
//!   colour — you cannot tell a droplet from a smudge. The synthetic desktop
//!   below has a grid, window panels and body text precisely so that bending
//!   the sample position produces something you can see.
//! * **Compositing.** The shader returns premultiplied alpha over transparent
//!   black; the frame you look at is that over the desktop. Doing this on the
//!   CPU keeps the render pass single and the shader contract honest — a
//!   shader that forgets to premultiply looks wrong here, immediately.

use std::fmt;
use std::path::Path;

/// An 8-bit RGBA image, rows top to bottom.
#[derive(Debug, Clone)]
pub struct Rgba {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes, straight (not premultiplied) alpha.
    pub pixels: Vec<u8>,
}

/// Why an image could not be read or written.
#[derive(Debug)]
pub enum ImageError {
    /// The file could not be read.
    Io {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    /// The PNG decoder rejected the data.
    Decode {
        path: std::path::PathBuf,
        message: String,
    },
    /// The PNG encoder refused the buffer.
    Encode { message: String },
    /// A size of zero, or larger than any GPU texture.
    Size { width: u32, height: u32 },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::Decode { path, message } => write!(f, "{}: {message}", path.display()),
            Self::Encode { message } => write!(f, "cannot encode PNG: {message}"),
            Self::Size { width, height } => write!(f, "unusable image size {width}x{height}"),
        }
    }
}

impl std::error::Error for ImageError {}

impl ImageError {
    /// Stable machine-readable identifier.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "io_error",
            Self::Decode { .. } => "desktop_decode_error",
            Self::Encode { .. } => "encode_error",
            Self::Size { .. } => "invalid_size",
        }
    }

    /// How to fix it.
    pub fn hint(&self) -> &'static str {
        match self {
            Self::Io { .. } => "check the path exists and is readable",
            Self::Decode { .. } => "--desktop takes a PNG; re-save the screenshot as .png",
            Self::Encode { .. } => "check the output path is in a writable directory",
            Self::Size { .. } => "use --size with both sides between 16 and 7680",
        }
    }
}

impl Rgba {
    /// A transparent black image.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; (width as usize) * (height as usize) * 4],
        }
    }

    /// Read a PNG from disk.
    pub fn read_png(path: &Path) -> Result<Self, ImageError> {
        let bytes = std::fs::read(path).map_err(|source| ImageError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_png(&bytes, path)
    }

    /// Decode PNG bytes, normalising whatever the file holds to RGBA8.
    pub fn from_png(bytes: &[u8], path: &Path) -> Result<Self, ImageError> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));

        // EXPAND normalises palettes/low bit depths, ALPHA guarantees an alpha
        // channel, and STRIP_16 downshifts 16-bit samples to 8-bit so the
        // per-channel byte walk below is correct. Without STRIP_16 a 16-bit PNG
        // is read at half stride and every pixel after the first is garbage.
        decoder.set_transformations(
            png::Transformations::EXPAND
                | png::Transformations::ALPHA
                | png::Transformations::STRIP_16,
        );

        let mut reader = decoder.read_info().map_err(|err| ImageError::Decode {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;

        let buffer_size = reader
            .output_buffer_size()
            .ok_or_else(|| ImageError::Decode {
                path: path.to_path_buf(),
                message: "PNG header describes an unusable frame".into(),
            })?;
        let mut buffer = vec![0; buffer_size];
        let info = reader
            .next_frame(&mut buffer)
            .map_err(|err| ImageError::Decode {
                path: path.to_path_buf(),
                message: err.to_string(),
            })?;

        let (color, _depth) = reader.output_color_type();
        let channels = match color {
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgba => 4,
            png::ColorType::Grayscale => 1,
            png::ColorType::Rgb => 3,
            png::ColorType::Indexed => {
                return Err(ImageError::Decode {
                    path: path.to_path_buf(),
                    message: "indexed PNG was not expanded".into(),
                });
            }
        };

        let count = (info.width as usize) * (info.height as usize);
        let mut pixels = Vec::with_capacity(count * 4);
        for i in 0..count {
            let base = i * channels;
            let src = &buffer[base..base + channels];
            match channels {
                1 => pixels.extend_from_slice(&[src[0], src[0], src[0], 255]),
                2 => pixels.extend_from_slice(&[src[0], src[0], src[0], src[1]]),
                3 => pixels.extend_from_slice(&[src[0], src[1], src[2], 255]),
                _ => pixels.extend_from_slice(&src[0..4]),
            }
        }

        Ok(Self {
            width: info.width,
            height: info.height,
            pixels,
        })
    }

    /// Encode as PNG bytes.
    pub fn to_png(&self) -> Result<Vec<u8>, ImageError> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|err| ImageError::Encode {
                message: err.to_string(),
            })?;
            writer
                .write_image_data(&self.pixels)
                .map_err(|err| ImageError::Encode {
                    message: err.to_string(),
                })?;
        }
        Ok(out)
    }

    /// Write a PNG to disk, creating parent directories if needed.
    pub fn write_png(&self, path: &Path) -> Result<(), ImageError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|source| ImageError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let bytes = self.to_png()?;
        std::fs::write(path, bytes).map_err(|source| ImageError::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    /// One pixel, as RGBA.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[index],
            self.pixels[index + 1],
            self.pixels[index + 2],
            self.pixels[index + 3],
        ]
    }

    /// Set one pixel.
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        let index = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.pixels[index..index + 4].copy_from_slice(&rgba);
    }

    /// Blend a colour over one pixel.
    fn blend(&mut self, x: u32, y: u32, rgb: [f32; 3], alpha: f32) {
        if x >= self.width || y >= self.height || alpha <= 0.0 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let dst = self.pixel(x, y);
        let mix = |src: f32, dst: u8| {
            let value = src * a + (dst as f32 / 255.0) * (1.0 - a);
            (value.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        self.set_pixel(
            x,
            y,
            [
                mix(rgb[0], dst[0]),
                mix(rgb[1], dst[1]),
                mix(rgb[2], dst[2]),
                dst[3],
            ],
        );
    }

    /// Fill an axis-aligned rectangle, antialiasing nothing. Coordinates are in
    /// pixels and may be fractional; the edges are rounded outward.
    pub fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgb: [f32; 3], alpha: f32) {
        let left = x0.max(0.0) as u32;
        let top = y0.max(0.0) as u32;
        let right = (x1.max(0.0) as u32).min(self.width);
        let bottom = (y1.max(0.0) as u32).min(self.height);

        for y in top..bottom {
            for x in left..right {
                self.blend(x, y, rgb, alpha);
            }
        }
    }

    /// Resample with bilinear filtering. Used to make a supplied screenshot
    /// match `--size`; the aspect ratio is stretched, which is what you want
    /// when the desktop resolution is not the size you asked to render.
    #[must_use]
    pub fn resize(&self, width: u32, height: u32) -> Self {
        let mut out = Self::new(width, height);
        if self.width == 0 || self.height == 0 || width == 0 || height == 0 {
            return out;
        }

        let scale_x = self.width as f32 / width as f32;
        let scale_y = self.height as f32 / height as f32;

        for y in 0..height {
            let sy = (y as f32 + 0.5) * scale_y - 0.5;
            let y0 = sy.floor().clamp(0.0, self.height as f32 - 1.0) as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let fy = (sy - y0 as f32).clamp(0.0, 1.0);

            for x in 0..width {
                let sx = (x as f32 + 0.5) * scale_x - 0.5;
                let x0 = sx.floor().clamp(0.0, self.width as f32 - 1.0) as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let fx = (sx - x0 as f32).clamp(0.0, 1.0);

                let p00 = self.pixel(x0, y0);
                let p10 = self.pixel(x1, y0);
                let p01 = self.pixel(x0, y1);
                let p11 = self.pixel(x1, y1);

                let mut out_pixel = [0u8; 4];
                for channel in 0..4 {
                    let top = p00[channel] as f32 * (1.0 - fx) + p10[channel] as f32 * fx;
                    let bottom = p01[channel] as f32 * (1.0 - fx) + p11[channel] as f32 * fx;
                    out_pixel[channel] = (top * (1.0 - fy) + bottom * fy).round() as u8;
                }
                out.set_pixel(x, y, out_pixel);
            }
        }
        out
    }

    /// Separable box blur, run twice to approximate a gaussian.
    ///
    /// The aux texture of a refractive effect is a blurred copy of the desktop;
    /// on the desktop runtime that comes from the graph's blur pass, here it
    /// comes from this.
    #[must_use]
    pub fn box_blur(&self, radius: u32) -> Self {
        let mut image = self.clone();
        if radius == 0 {
            return image;
        }
        for _ in 0..2 {
            image = image.box_blur_pass(radius);
        }
        image
    }

    fn box_blur_pass(&self, radius: u32) -> Self {
        let mut horizontal = Self::new(self.width, self.height);

        // Horizontal pass.
        for y in 0..self.height {
            for x in 0..self.width {
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                let start = x.saturating_sub(radius);
                let end = (x + radius).min(self.width - 1);
                for sx in start..=end {
                    let p = self.pixel(sx, y);
                    for c in 0..4 {
                        sum[c] += u32::from(p[c]);
                    }
                    count += 1;
                }
                let px = [
                    (sum[0] / count) as u8,
                    (sum[1] / count) as u8,
                    (sum[2] / count) as u8,
                    (sum[3] / count) as u8,
                ];
                horizontal.set_pixel(x, y, px);
            }
        }

        // Vertical pass.
        let mut out = Self::new(self.width, self.height);
        for y in 0..self.height {
            for x in 0..self.width {
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                let start = y.saturating_sub(radius);
                let end = (y + radius).min(self.height - 1);
                for sy in start..=end {
                    let p = horizontal.pixel(x, sy);
                    for c in 0..4 {
                        sum[c] += u32::from(p[c]);
                    }
                    count += 1;
                }
                let px = [
                    (sum[0] / count) as u8,
                    (sum[1] / count) as u8,
                    (sum[2] / count) as u8,
                    (sum[3] / count) as u8,
                ];
                out.set_pixel(x, y, px);
            }
        }
        out
    }

    /// Compose frames side by side into one image: a label strip above each, a
    /// `gap`-wide gutter between cells, `bg` behind everything. Pure CPU, so a
    /// stateful effect can be compared across frames in one PNG instead of
    /// comparing files by hand.
    #[must_use]
    pub fn montage(frames: &[(&Rgba, &str)], gap: u32, bg: [u8; 4]) -> Rgba {
        if frames.is_empty() {
            return Rgba::new(1, 1);
        }
        let gap = gap.max(1);
        let cell_w = frames.iter().map(|(f, _)| f.width).max().unwrap_or(1);
        let cell_h = frames.iter().map(|(f, _)| f.height).max().unwrap_or(1);
        let label_h = gap * 3;
        let count = frames.len() as u32;
        let total_w = cell_w * count + gap * (count - 1);
        let total_h = cell_h + label_h;

        let mut out = Rgba::new(total_w, total_h);
        for i in (0..out.pixels.len()).step_by(4) {
            out.pixels[i..i + 4].copy_from_slice(&bg);
        }

        for (i, (image, _label)) in frames.iter().enumerate() {
            let x0 = i as u32 * (cell_w + gap);
            // A label strip whose tint encodes the cell index, so cells are
            // distinguishable at a glance and exactly in tests.
            let hash = (i as u32).wrapping_mul(2_654_435_761);
            let tint = [
                ((hash >> 16) & 0xff) as u8,
                ((hash >> 8) & 0xff) as u8,
                (hash & 0xff) as u8,
                255,
            ];
            for y in 0..label_h {
                for x in x0..(x0 + cell_w).min(total_w) {
                    out.set_pixel(x, y, tint);
                }
            }
            for y in 0..image.height.min(cell_h) {
                for x in 0..image.width.min(cell_w) {
                    out.set_pixel(x0 + x, label_h + y, image.pixel(x, y));
                }
            }
        }
        out
    }

    /// Host-side `refract` pass for combination packs.
    ///
    /// Treats `self` as a premultiplied perturbation field (rgb = direction, a =
    /// coverage) and samples `desktop` through it, returning a **premultiplied**
    /// frame for the existing composite step to blend over the desktop. This is
    /// the one extra execution pass the combination protocol runs today; like
    /// compositing it is pure CPU, so the headless preview path stays honest.
    #[must_use]
    pub fn refract_over(&self, desktop: &Rgba, strength: f32) -> Rgba {
        let mut out = Self::new(self.width, self.height);
        if self.width == 0 || self.height == 0 {
            return out;
        }
        for y in 0..self.height {
            for x in 0..self.width {
                let field = self.pixel(x, y);
                let alpha = f32::from(field[3]) / 255.0;
                if alpha <= 0.001 {
                    continue;
                }
                // Recover a normalised direction from the premultiplied rgb.
                let dr = (f32::from(field[0]) / 255.0 / alpha).clamp(0.0, 1.0);
                let dg = (f32::from(field[1]) / 255.0 / alpha).clamp(0.0, 1.0);
                let dx = (dr - 0.5) * 2.0 * strength;
                let dy = (dg - 0.5) * 2.0 * strength;
                let u = (x as f32 + 0.5) / self.width as f32 + dx;
                let v = (y as f32 + 0.5) / self.height as f32 + dy;
                let warped = sample_bilinear(desktop, u, v);
                out.set_pixel(
                    x,
                    y,
                    [
                        (f32::from(warped[0]) * alpha).round() as u8,
                        (f32::from(warped[1]) * alpha).round() as u8,
                        (f32::from(warped[2]) * alpha).round() as u8,
                        (alpha * 255.0).round() as u8,
                    ],
                );
            }
        }
        out
    }

    /// Keep the effect only inside regions whose `visible` is true; everywhere
    /// else show the desktop. Same-band visibility masking — the effect is
    /// "partly on, partly off" within one window. Pure CPU, so the preview
    /// pixel-verifies it.
    #[must_use]
    pub fn apply_region_mask(
        image: &Rgba,
        desktop: &Rgba,
        config: &sheen_core::RegionConfig,
    ) -> Rgba {
        let mut out = Rgba {
            width: image.width,
            height: image.height,
            pixels: image.pixels.clone(),
        };
        for y in 0..out.height {
            for x in 0..out.width {
                let show = config
                    .hit_test(x, y)
                    .is_some_and(|index| config.regions[index].visible);
                if !show {
                    let dx = x.min(desktop.width.saturating_sub(1));
                    let dy = y.min(desktop.height.saturating_sub(1));
                    out.set_pixel(x, y, desktop.pixel(dx, dy));
                }
            }
        }
        out
    }

    /// Composite a premultiplied-alpha frame over an opaque background.
    ///
    /// `out = src.rgb + dst.rgb * (1 - src.a)`, which is the whole of the
    /// premultiplied alpha contract. A shader that writes straight alpha here
    /// shows up as fog that is far too bright — visible in the frame, not in
    /// any log.
    #[must_use]
    pub fn composite_premultiplied_over(&self, background: &Rgba) -> Rgba {
        let mut out = Self::new(self.width, self.height);

        for y in 0..self.height {
            for x in 0..self.width {
                let src = self.pixel(x, y);
                let bg = if x < background.width && y < background.height {
                    background.pixel(x, y)
                } else {
                    [0, 0, 0, 255]
                };

                let alpha = f32::from(src[3]) / 255.0;
                let mut result = [0u8; 4];
                for c in 0..3 {
                    let value = f32::from(src[c]) + f32::from(bg[c]) * (1.0 - alpha);
                    result[c] = value.clamp(0.0, 255.0).round() as u8;
                }
                result[3] = 255;
                out.set_pixel(x, y, result);
            }
        }
        out
    }
}

/// Bilinear sample of `image` at normalised `(u, v)`, clamped to the edges.
fn sample_bilinear(image: &Rgba, u: f32, v: f32) -> [u8; 4] {
    if image.width == 0 || image.height == 0 {
        return [0, 0, 0, 0];
    }
    let px = (u * image.width as f32 - 0.5).clamp(0.0, image.width as f32 - 1.0);
    let py = (v * image.height as f32 - 0.5).clamp(0.0, image.height as f32 - 1.0);
    let x0 = px.floor() as u32;
    let y0 = py.floor() as u32;
    let x1 = (x0 + 1).min(image.width - 1);
    let y1 = (y0 + 1).min(image.height - 1);
    let fx = px - x0 as f32;
    let fy = py - y0 as f32;
    let p00 = image.pixel(x0, y0);
    let p10 = image.pixel(x1, y0);
    let p01 = image.pixel(x0, y1);
    let p11 = image.pixel(x1, y1);
    let mut out = [0u8; 4];
    for c in 0..4 {
        let top = f32::from(p00[c]) * (1.0 - fx) + f32::from(p10[c]) * fx;
        let bottom = f32::from(p01[c]) * (1.0 - fx) + f32::from(p11[c]) * fx;
        out[c] = (top * (1.0 - fy) + bottom * fy).round() as u8;
    }
    out
}

/// A deterministic stand-in for the user's desktop.
///
/// Deliberately busy: a fine grid to make refraction obvious, window panels to
/// give the distortion something to bend, and body text so that droplet lensing
/// reads as lensing rather than as noise.
pub fn synthetic_desktop(width: u32, height: u32) -> Rgba {
    let mut image = Rgba::new(width, height);
    let w = width as f32;
    let h = height as f32;

    // Base: a cool vertical gradient with a warm bloom low-left, the shape most
    // desktops have once a wallpaper gets in the way.
    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / w;
            let v = y as f32 / h;

            let mut rgb = [
                0.055 + 0.075 * (1.0 - v) + 0.035 * (1.0 - u),
                0.065 + 0.080 * (1.0 - v) + 0.020 * (1.0 - u),
                0.105 + 0.095 * (1.0 - v) + 0.010 * (1.0 - u),
            ];

            let glow = (1.0 - (u * 1.1 + v * 0.9)).max(0.0).powf(2.4);
            rgb[0] += 0.20 * glow;
            rgb[1] += 0.11 * glow;
            rgb[2] += 0.04 * glow;

            // Grid: the single most useful thing to have behind a refraction.
            if x % 48 == 0 || y % 48 == 0 {
                for c in &mut rgb {
                    *c += 0.030;
                }
            }
            if x % 240 == 0 || y % 240 == 0 {
                for c in &mut rgb {
                    *c += 0.045;
                }
            }

            let vignette = 1.0 - 0.55 * ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
            for c in &mut rgb {
                *c *= vignette.clamp(0.35, 1.0);
            }

            image.set_pixel(
                x,
                y,
                [
                    (rgb[0].clamp(0.0, 1.0) * 255.0) as u8,
                    (rgb[1].clamp(0.0, 1.0) * 255.0) as u8,
                    (rgb[2].clamp(0.0, 1.0) * 255.0) as u8,
                    255,
                ],
            );
        }
    }

    // Two windows. The editor on the left is wide so a droplet field has room.
    draw_window(
        &mut image,
        0.045 * w,
        0.115 * h,
        0.575 * w,
        0.885 * h,
        "editor",
    );
    draw_window(
        &mut image,
        0.615 * w,
        0.170 * h,
        0.955 * w,
        0.700 * h,
        "terminal",
    );

    image
}

/// One fake window: body, title bar, and code-like body text.
fn draw_window(image: &mut Rgba, x0: f32, y0: f32, x1: f32, y1: f32, kind: &str) {
    let body = if kind == "editor" {
        [0.098, 0.105, 0.128]
    } else {
        [0.055, 0.060, 0.075]
    };

    image.fill_rect(x0, y0, x1, y1, body, 0.94);
    image.fill_rect(x0, y0, x1, y0 + 2.0, [0.42, 0.46, 0.58], 0.55); // top highlight
    image.fill_rect(x0, y0, x0 + 2.0, y1, [0.30, 0.33, 0.42], 0.35); // left edge

    // Title bar plus three window controls.
    let title_h = (y1 - y0) * 0.055 + 14.0;
    image.fill_rect(x0, y0, x1, y0 + title_h, [0.135, 0.145, 0.175], 0.95);
    for (i, tint) in [
        [0.85f32, 0.33, 0.32],
        [0.90, 0.72, 0.30],
        [0.35, 0.75, 0.42],
    ]
    .iter()
    .enumerate()
    {
        let cx = x0 + 16.0 + (i as f32) * 16.0;
        image.fill_rect(
            cx - 4.5,
            y0 + title_h * 0.5 - 4.5,
            cx + 4.5,
            y0 + title_h * 0.5 + 4.5,
            *tint,
            0.9,
        );
    }
    image.fill_rect(
        x0 + 88.0,
        y0 + title_h * 0.5 - 3.0,
        x1 - 90.0,
        y0 + title_h * 0.5 + 3.0,
        [0.30, 0.33, 0.40],
        0.45,
    );

    // Body: indented bars of varying length, tinted like syntax.
    let palette = [
        [0.55f32, 0.66, 0.82],
        [0.62, 0.78, 0.60],
        [0.80, 0.66, 0.50],
        [0.70, 0.58, 0.78],
    ];
    let left = x0 + 20.0;
    let usable = (x1 - left - 24.0).max(20.0);
    let line_h = if kind == "editor" { 15.0 } else { 13.0 };
    let mut y = y0 + title_h + 16.0;
    let mut index = 0u32;

    while y + 5.0 < y1 - 12.0 {
        let r = pseudo(index);
        let indent = if r > 0.82 {
            3.0 * 18.0
        } else if r > 0.62 {
            2.0 * 18.0
        } else if r > 0.40 {
            18.0
        } else {
            0.0
        };
        let length = usable * (0.24 + 0.62 * pseudo(index.wrapping_add(101)));
        let tint = palette[(index % 4) as usize];
        image.fill_rect(
            left + indent,
            y,
            left + indent + length.min(usable - indent),
            y + 5.0,
            tint,
            0.62,
        );
        y += line_h;
        index += 1;
    }
}

/// Cheap deterministic noise in 0..1; keeps the fake desktop identical between
/// runs so two renders are actually comparable.
fn pseudo(index: u32) -> f32 {
    let mut h = index.wrapping_mul(2_654_435_761).wrapping_add(0x9E37_79B9);
    h ^= h >> 15;
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    (h % 10_000) as f32 / 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_preserves_pixels() {
        let mut image = Rgba::new(8, 4);
        image.set_pixel(3, 2, [10, 20, 30, 255]);

        let bytes = image.to_png().unwrap();
        let decoded = Rgba::from_png(&bytes, Path::new("memory.png")).unwrap();

        assert_eq!((decoded.width, decoded.height), (8, 4));
        assert_eq!(decoded.pixel(3, 2), [10, 20, 30, 255]);
    }

    #[test]
    fn compositing_a_transparent_frame_shows_the_desktop() {
        let desktop = Rgba {
            width: 2,
            height: 2,
            pixels: [200, 100, 50, 255].repeat(4),
        };
        let empty = Rgba::new(2, 2);

        let out = empty.composite_premultiplied_over(&desktop);
        assert_eq!(out.pixel(0, 0), [200, 100, 50, 255]);
    }

    #[test]
    fn a_premultiplied_half_cover_lands_halfway() {
        let desktop = Rgba {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 255],
        };
        // Half-alpha white, premultiplied: rgb = 127, a = 127.
        let source = Rgba {
            width: 1,
            height: 1,
            pixels: vec![127, 127, 127, 127],
        };
        let out = source.composite_premultiplied_over(&desktop);
        assert_eq!(out.pixel(0, 0), [127, 127, 127, 255]);
    }

    #[test]
    fn the_synthetic_desktop_is_not_flat() {
        // If it were, refraction would be invisible and every preview would
        // look like an untuned blur.
        let desktop = synthetic_desktop(320, 180);
        let a = desktop.pixel(40, 40);
        let b = desktop.pixel(80, 90);
        let c = desktop.pixel(200, 140);
        assert!(a != b || b != c, "the stand-in desktop has no structure");
    }

    #[test]
    fn blur_keeps_the_image_the_same_size_and_softens_contrast() {
        let mut image = Rgba::new(32, 32);
        image.fill_rect(0.0, 0.0, 16.0, 32.0, [1.0, 1.0, 1.0], 1.0);

        let blurred = image.box_blur(3);
        assert_eq!((blurred.width, blurred.height), (32, 32));
        // A sharp white/black edge becomes grey somewhere near the seam.
        let near_edge = blurred.pixel(17, 16)[0];
        assert!(
            near_edge > 20 && near_edge < 235,
            "edge did not blur: {near_edge}"
        );
    }

    #[test]
    fn resizing_stretches_to_the_requested_size() {
        let image = synthetic_desktop(64, 64);
        let resized = image.resize(128, 32);
        assert_eq!((resized.width, resized.height), (128, 32));
        assert_eq!(resized.pixels.len(), 128 * 32 * 4);
    }
}

#[cfg(test)]
mod montage_tests {
    use super::*;

    #[test]
    fn montage_composes_frames_with_labels() {
        let a = Rgba {
            width: 4,
            height: 3,
            pixels: [10, 20, 30, 255].repeat(12),
        };
        let b = Rgba {
            width: 4,
            height: 3,
            pixels: [40, 50, 60, 255].repeat(12),
        };
        let m = Rgba::montage(&[(&a, "a"), (&b, "b")], 2, [0, 0, 0, 255]);
        // width = 4*2 + gap(2) = 10; height = 3 + label(2*3) = 9.
        assert_eq!((m.width, m.height), (10, 9));
        // Label strips differ between the two cells.
        assert_ne!(m.pixel(1, 1), m.pixel(7, 1));
        // Image area (below the 6px label strip) holds each frame.
        assert_eq!(m.pixel(0, 6), a.pixel(0, 0));
        assert_eq!(m.pixel(6, 6), b.pixel(0, 0));
    }

    #[test]
    fn montage_of_nothing_is_a_pixel() {
        let m = Rgba::montage(&[], 4, [0, 0, 0, 255]);
        assert_eq!((m.width, m.height), (1, 1));
    }
}

#[cfg(test)]
mod region_mask_tests {
    use super::*;
    use sheen_core::{OverlapRule, RegionConfig, RegionLayer, RegionRect};

    #[test]
    fn region_mask_keeps_effect_only_inside_visible_regions() {
        // 4x1: effect = red, desktop = green.
        let effect = Rgba {
            width: 4,
            height: 1,
            pixels: vec![
                255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
            ],
        };
        let desktop = Rgba {
            width: 4,
            height: 1,
            pixels: vec![
                0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255,
            ],
        };
        // Visible region covers x in [0,2); x>=2 shows the desktop.
        let config = RegionConfig {
            regions: vec![RegionLayer {
                rect: RegionRect {
                    x: 0,
                    y: 0,
                    w: 2,
                    h: 1,
                },
                placement: None,
                consumes_click: false,
                visible: true,
            }],
            overlap_rule: OverlapRule::LaterWins,
        };
        let out = Rgba::apply_region_mask(&effect, &desktop, &config);
        assert_eq!(
            out.pixel(0, 0),
            [255, 0, 0, 255],
            "inside visible region: effect"
        );
        assert_eq!(out.pixel(1, 0), [255, 0, 0, 255]);
        assert_eq!(
            out.pixel(2, 0),
            [0, 255, 0, 255],
            "outside regions: desktop"
        );
        assert_eq!(out.pixel(3, 0), [0, 255, 0, 255]);
    }
}
