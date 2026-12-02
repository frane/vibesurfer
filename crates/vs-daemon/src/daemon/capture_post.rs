//! `vs_capture --scale=<dpr> [--clip=x,y,w,h]`: a capture at the page's
//! device scale, as Playwright's screenshots are, optionally cropped to a
//! box in CSS px. The engine captures at the screen's backing scale; when
//! that is a whole multiple of the page's, the image is box-downscaled.

use image::{ImageBuffer, Rgba, RgbaImage};
use vs_engine_webkit::inspector::EvalResult;
use vs_engine_webkit::CaptureScope;

use super::Daemon;
use crate::error::{DaemonError, Result};

/// A box in CSS px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl std::str::FromStr for Clip {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, String> {
        let n: Vec<f64> = s
            .split(',')
            .map(|p| p.trim().parse::<f64>())
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| format!("bad clip {s:?} (x,y,w,h)"))?;
        match n[..] {
            [x, y, width, height] if width > 0.0 && height > 0.0 => Ok(Self {
                x,
                y,
                width,
                height,
            }),
            _ => Err(format!("bad clip {s:?} (x,y,w,h with a positive size)")),
        }
    }
}

/// Average `factor`×`factor` blocks into one pixel.
fn downscale(img: &RgbaImage, factor: u32) -> RgbaImage {
    let (w, h) = (
        (img.width() / factor).max(1),
        (img.height() / factor).max(1),
    );
    ImageBuffer::from_fn(w, h, |x, y| {
        let mut sum = [0u32; 4];
        let mut n = 0u32;
        for dy in 0..factor {
            for dx in 0..factor {
                let (sx, sy) = (x * factor + dx, y * factor + dy);
                if sx < img.width() && sy < img.height() {
                    let p = img.get_pixel(sx, sy).0;
                    for c in 0..4 {
                        sum[c] += u32::from(p[c]);
                    }
                    n += 1;
                }
            }
        }
        let avg = |c: usize| u8::try_from(sum[c] / n.max(1)).unwrap_or(u8::MAX);
        Rgba([avg(0), avg(1), avg(2), avg(3)])
    })
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn post_process(img: RgbaImage, css_width: f64, dpr: f64, clip: Option<Clip>) -> RgbaImage {
    let scale = f64::from(img.width())
        / if css_width > 0.0 {
            css_width
        } else {
            f64::from(img.width())
        };
    let img = match clip {
        Some(c) => {
            let x0 = (c.x * scale).floor().max(0.0) as u32;
            let y0 = (c.y * scale).floor().max(0.0) as u32;
            let x1 = ((c.x + c.width) * scale).ceil().min(f64::from(img.width())) as u32;
            let y1 = ((c.y + c.height) * scale)
                .ceil()
                .min(f64::from(img.height())) as u32;
            let (w, h) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
            image::imageops::crop_imm(
                &img,
                x0.min(img.width() - 1),
                y0.min(img.height() - 1),
                w,
                h,
            )
            .to_image()
        }
        None => img,
    };
    let factor = (scale / dpr).round() as u32;
    if factor > 1 {
        downscale(&img, factor)
    } else {
        img
    }
}

impl Daemon {
    /// The body row after a capture's path: the page's CSS viewport and,
    /// for a viewport shot, how many image pixels make one CSS pixel.
    /// Coordinate primitives take CSS pixels, so an agent divides what
    /// it measures on the image by `scale`. The ratio is measured, not
    /// assumed: it is not always the screen's backing scale.
    #[must_use]
    pub fn capture_geometry(
        &self,
        session_id: &str,
        page_id: &str,
        path: &std::path::Path,
        viewport_shot: bool,
    ) -> Option<String> {
        use std::fmt::Write as _;
        let handle = self.engine_handle_for(session_id, page_id).ok()?;
        let Ok(EvalResult::Ok { value, .. }) = self
            .inner
            .engine
            .eval_js(handle, "JSON.stringify([innerWidth, innerHeight])")
        else {
            return None;
        };
        let v: Vec<f64> = serde_json::from_str(&value).ok()?;
        let (w, h) = (*v.first()?, *v.get(1)?);
        let mut row = format!("viewport\t{w:.0}x{h:.0}");
        if viewport_shot && w > 0.0 {
            let (pw, _) = image::image_dimensions(path).ok()?;
            let scale = f64::from(pw) / w;
            let _ = write!(row, "\tscale={}", (scale * 1000.0).round() / 1000.0);
        }
        Some(row)
    }

    /// `capture` at device scale `dpr`, optionally cropped to `clip`. Rewrites the file.
    pub fn capture_scaled(
        &self,
        session_id: &str,
        page_id: &str,
        scope: CaptureScope,
        dpr: Option<f64>,
        clip: Option<Clip>,
    ) -> Result<super::responses::CaptureResponse> {
        let shot = self.capture(session_id, page_id, scope)?;
        let handle = self.engine_handle_for(session_id, page_id)?;
        // The page's CSS width, and its own device pixel ratio for `--scale=device`.
        let (css_width, page_dpr) = match self
            .inner
            .engine
            .eval_js(handle, "JSON.stringify([innerWidth, devicePixelRatio])")
        {
            Ok(EvalResult::Ok { value, .. }) => {
                let v: Vec<f64> = serde_json::from_str(&value).unwrap_or_default();
                (
                    v.first().copied().unwrap_or(0.0),
                    v.get(1).copied().unwrap_or(1.0),
                )
            }
            _ => (0.0, 1.0),
        };
        let dpr = dpr.unwrap_or(page_dpr);
        let bad = |e: String| DaemonError::Other(anyhow::anyhow!("vs_capture: {e}"));
        let img = image::open(&shot.path)
            .map_err(|e| bad(e.to_string()))?
            .to_rgba8();
        post_process(img, css_width, dpr, clip)
            .save(&shot.path)
            .map_err(|e| bad(e.to_string()))?;
        Ok(shot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retina_capture_comes_out_at_device_scale_and_clipped() {
        // A 2x capture of a 400 px wide page.
        let img = RgbaImage::from_pixel(800, 600, Rgba([10, 20, 30, 255]));
        let full = post_process(img.clone(), 400.0, 1.0, None);
        assert_eq!((full.width(), full.height()), (400, 300));
        let same = post_process(img.clone(), 400.0, 2.0, None);
        assert_eq!(same.width(), 800);
        let clip = post_process(
            img,
            400.0,
            1.0,
            Some(Clip {
                x: 10.0,
                y: 10.0,
                width: 120.0,
                height: 80.0,
            }),
        );
        assert_eq!((clip.width(), clip.height()), (120, 80));
        assert_eq!(
            "1,2,3,4".parse::<Clip>().unwrap(),
            Clip {
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0
            }
        );
        assert!("1,2,0,4".parse::<Clip>().is_err());
    }
}
