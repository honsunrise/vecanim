//! `#![no_std]` `embedded-graphics-core` `DrawTarget` adapter for [`vecanim`].
//!
//! Streams anti-aliased horizontal scanline spans from [`vecanim`] directly into any
//! [`embedded_graphics_core::draw_target::DrawTarget`] (`Rgb565`, `Rgb888`, `Gray8`,
//! `BinaryColor`) without allocating a framebuffer.

#![no_std]
#![deny(missing_docs)]

use embedded_graphics_core::Pixel;
use embedded_graphics_core::draw_target::DrawTarget;
use embedded_graphics_core::geometry::{OriginDimensions, Point, Size};
use embedded_graphics_core::pixelcolor::{BinaryColor, Gray8, Rgb565, Rgb888};
use embedded_graphics_core::primitives::Rectangle;

use vecanim::{AssetRef, CellNode, IrError, NodeOverride, RenderOptions, Rgb, Surface, render_stream};

/// Pixel conversion and background-blending strategy for an `embedded-graphics` colour type.
pub trait BlendPixelColor: embedded_graphics_core::pixelcolor::PixelColor {
    /// Blends straight `rgba` with coverage `cov` (`0..=255`) over opaque `bg`.
    fn blend_over_bg(rgba: [u8; 4], cov: u8, bg: Rgb) -> Self;
}

#[inline(always)]
fn div255(v: u32) -> u8 {
    let t = v + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline]
fn blend_rgb(rgba: [u8; 4], cov: u8, bg: Rgb) -> [u8; 3] {
    let [bgr, bgg, bgb] = bg.channels();
    let a = div255(rgba[3] as u32 * cov as u32);
    if a == 0 {
        return [bgr, bgg, bgb];
    }
    if a == 255 {
        return [rgba[0], rgba[1], rgba[2]];
    }
    let au = a as u32;
    let inv = 255u32 - au;
    [
        div255(rgba[0] as u32 * au + bgr as u32 * inv),
        div255(rgba[1] as u32 * au + bgg as u32 * inv),
        div255(rgba[2] as u32 * au + bgb as u32 * inv),
    ]
}

impl BlendPixelColor for Rgb565 {
    #[inline]
    fn blend_over_bg(rgba: [u8; 4], cov: u8, bg: Rgb) -> Self {
        let [r, g, b] = blend_rgb(rgba, cov, bg);
        Rgb565::new(r >> 3, g >> 2, b >> 3)
    }
}

impl BlendPixelColor for Rgb888 {
    #[inline]
    fn blend_over_bg(rgba: [u8; 4], cov: u8, bg: Rgb) -> Self {
        let [r, g, b] = blend_rgb(rgba, cov, bg);
        Rgb888::new(r, g, b)
    }
}

impl BlendPixelColor for Gray8 {
    #[inline]
    fn blend_over_bg(rgba: [u8; 4], cov: u8, bg: Rgb) -> Self {
        let [r, g, b] = blend_rgb(rgba, cov, bg);
        let luma = ((r as u32 * 54 + g as u32 * 183 + b as u32 * 19) >> 8) as u8;
        Gray8::new(luma)
    }
}

impl BlendPixelColor for BinaryColor {
    #[inline]
    fn blend_over_bg(rgba: [u8; 4], cov: u8, bg: Rgb) -> Self {
        let [r, g, b] = blend_rgb(rgba, cov, bg);
        let luma = (r as u32 * 54 + g as u32 * 183 + b as u32 * 19) >> 8;
        if luma >= 128 {
            BinaryColor::On
        } else {
            BinaryColor::Off
        }
    }
}

/// Error returned by [`draw_asset_zero_alloc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawAssetError<E> {
    /// Failed to decode or evaluate the `VA01` asset.
    Ir(IrError),
    /// The underlying `embedded-graphics` `DrawTarget` returned an error.
    Display(E),
}

/// Zero-allocation [`vecanim::Surface`] writing anti-aliased spans into an `embedded-graphics`
/// [`DrawTarget`] at a configurable `(origin, size)` sub-rectangle.
///
/// Because `embedded-graphics` `DrawTarget`s are write-only, anti-aliased edge pixels are
/// blended against `background` before being sent to the display.
pub struct EmbeddedGraphicsSurface<'a, D: DrawTarget> {
    target: &'a mut D,
    origin: Point,
    size: Size,
    background: Rgb,
    error: Option<D::Error>,
}

impl<'a, D> EmbeddedGraphicsSurface<'a, D>
where
    D: DrawTarget,
    D::Color: BlendPixelColor,
{
    /// Creates a surface covering the entire `target` bounding box.
    pub fn full_screen(target: &'a mut D, background: Rgb) -> Self
    where
        D: OriginDimensions,
    {
        let size = target.size();
        Self {
            target,
            origin: Point::zero(),
            size,
            background,
            error: None,
        }
    }

    /// Creates a surface rendering into a sub-rectangle `(origin, size)` of `target`.
    pub const fn new(target: &'a mut D, origin: Point, size: Size, background: Rgb) -> Self {
        Self {
            target,
            origin,
            size,
            background,
            error: None,
        }
    }

    /// Returns `true` if the underlying `DrawTarget` reported a write error during rendering.
    #[inline]
    pub const fn had_error(&self) -> bool {
        self.error.is_some()
    }

    /// Takes the first write error reported by the underlying `DrawTarget`, if any.
    #[inline]
    pub fn take_error(&mut self) -> Option<D::Error> {
        self.error.take()
    }
}

impl<D> Surface for EmbeddedGraphicsSurface<'_, D>
where
    D: DrawTarget,
    D::Color: BlendPixelColor,
{
    #[inline]
    fn width(&self) -> u32 {
        self.size.width
    }

    #[inline]
    fn height(&self) -> u32 {
        self.size.height
    }

    fn blend_solid_span(&mut self, y: u32, x: u32, len: u32, rgba: [u8; 4], cov: u8) {
        if self.error.is_some()
            || y >= self.size.height
            || x >= self.size.width
            || len == 0
            || cov == 0
            || rgba[3] == 0
            || div255(rgba[3] as u32 * cov as u32) == 0
        {
            return;
        }
        let py64 = i64::from(self.origin.y) + i64::from(y);
        let Ok(py) = i32::try_from(py64) else {
            return;
        };
        let start_x64 = i64::from(self.origin.x) + i64::from(x);
        let avail_len = len.min(self.size.width - x);
        let end_x64 = start_x64 + i64::from(avail_len);
        let clip_start = start_x64.max(i64::from(i32::MIN));
        let clip_end = end_x64.min(i64::from(i32::MAX) + 1);
        if clip_start >= clip_end {
            return;
        }
        let color = D::Color::blend_over_bg(rgba, cov, self.background);
        // `embedded-graphics-core`'s `Rectangle::columns()`/`rows()` convert size to `i32` with
        // `saturating_as` and add to `top_left` with `saturating_add`, which truncates widths
        // `> i32::MAX` and drops pixels at `x == i32::MAX` or `y == i32::MAX`.
        let res = if py == i32::MAX {
            self.target
                .draw_iter((clip_start..clip_end).map(|x64| Pixel(Point::new(x64 as i32, py), color)))
        } else {
            let mut cur = clip_start;
            let rect_end = clip_end.min(i64::from(i32::MAX));
            let mut status = Ok(());
            while cur < rect_end {
                let chunk = (rect_end - cur).min(i64::from(i32::MAX)) as u32;
                let area = Rectangle::new(Point::new(cur as i32, py), Size::new(chunk, 1));
                if let Err(err) = self.target.fill_solid(&area, color) {
                    status = Err(err);
                    break;
                }
                cur += i64::from(chunk);
            }
            if status.is_ok() && clip_end > i64::from(i32::MAX) {
                status = self
                    .target
                    .draw_iter(core::iter::once(Pixel(Point::new(i32::MAX, py), color)));
            }
            status
        };
        if let Err(err) = res {
            self.error = Some(err);
        }
    }

    fn blend_rgba_span(&mut self, y: u32, x: u32, pixels: &[[u8; 4]], cov: u8) {
        if self.error.is_some()
            || y >= self.size.height
            || x >= self.size.width
            || pixels.is_empty()
            || cov == 0
        {
            return;
        }
        let py64 = i64::from(self.origin.y) + i64::from(y);
        let Ok(py) = i32::try_from(py64) else {
            return;
        };
        let start_x64 = i64::from(self.origin.x) + i64::from(x);
        let avail = pixels.len().min((self.size.width - x) as usize);
        let end_x64 = start_x64 + avail as i64;
        let clip_start = start_x64.max(i64::from(i32::MIN));
        let clip_end = end_x64.min(i64::from(i32::MAX) + 1);
        if clip_start >= clip_end {
            return;
        }
        let skip = (clip_start - start_x64) as usize;
        let count = (clip_end - clip_start) as usize;
        let bg = self.background;
        let iter = pixels[skip..skip + count]
            .iter()
            .enumerate()
            .filter(|(_, px)| div255(px[3] as u32 * cov as u32) > 0)
            .map(|(i, &px)| {
                Pixel(
                    Point::new((clip_start + i as i64) as i32, py),
                    D::Color::blend_over_bg(px, cov, bg),
                )
            });
        if let Err(err) = self.target.draw_iter(iter) {
            self.error = Some(err);
        }
    }
}

/// Convenience helper rendering a Flash/ROM `VA01` asset directly into an `embedded-graphics`
/// [`DrawTarget`] with zero heap allocation, propagating both IR and display write errors.
#[allow(clippy::too_many_arguments)]
pub fn draw_asset_zero_alloc<'a, D>(
    target: &mut D,
    origin: Point,
    size: Size,
    background: Rgb,
    asset: &AssetRef<'a>,
    opts: RenderOptions,
    cells: &mut [CellNode],
    overrides: &mut [NodeOverride<'a>],
) -> Result<(), DrawAssetError<D::Error>>
where
    D: DrawTarget,
    D::Color: BlendPixelColor,
{
    let mut surface = EmbeddedGraphicsSurface::new(target, origin, size, background);
    render_stream(asset, opts, &mut surface, cells, overrides, None).map_err(DrawAssetError::Ir)?;
    if let Some(err) = surface.take_error() {
        return Err(DrawAssetError::Display(err));
    }
    Ok(())
}
