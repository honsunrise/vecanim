//! Real integration test for `vecanim-eg` rendering a compiled `VA01` asset directly into
//! an `embedded-graphics-core` `DrawTarget` with zero heap allocation.

use core::convert::Infallible;

use embedded_graphics_core::Pixel;
use embedded_graphics_core::draw_target::DrawTarget;
use embedded_graphics_core::geometry::{OriginDimensions, Point, Size};
use embedded_graphics_core::pixelcolor::{Rgb565, RgbColor};
use vecanim::{AssetRef, CellNode, NodeOverride, RenderOptions, Rgb};
use vecanim_eg::draw_asset_zero_alloc;

struct TestDisplay {
    width: u32,
    height: u32,
    pixels: Vec<Rgb565>,
}

impl TestDisplay {
    fn new(width: u32, height: u32, bg: Rgb565) -> Self {
        Self {
            width,
            height,
            pixels: vec![bg; (width * height) as usize],
        }
    }

    fn get(&self, x: u32, y: u32) -> Rgb565 {
        self.pixels[(y * self.width + x) as usize]
    }
}

impl OriginDimensions for TestDisplay {
    fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }
}

impl DrawTarget for TestDisplay {
    type Color = Rgb565;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(pt, color) in pixels {
            if pt.x >= 0
                && pt.y >= 0
                && (pt.x as u32) < self.width
                && (pt.y as u32) < self.height
            {
                self.pixels[(pt.y as u32 * self.width + pt.x as u32) as usize] = color;
            }
        }
        Ok(())
    }
}

#[test]
fn draw_asset_zero_alloc_renders_into_rgb565_draw_target() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
        <circle cx="12" cy="12" r="10" fill="currentColor"/>
    </svg>"##;
    let bytes = vecanim_compiler::compile_svg_to_bytes(svg, Default::default()).unwrap();
    let asset = AssetRef::parse(&bytes).unwrap();

    let mut display = TestDisplay::new(64, 64, Rgb565::BLACK);
    let mut cells = [CellNode::default(); 256];
    let mut overrides = [NodeOverride::default(); 4];

    // Draw a 32x32 green circle into sub-rectangle (16, 16) .. (48, 48).
    draw_asset_zero_alloc(
        &mut display,
        Point::new(16, 16),
        Size::new(32, 32),
        Rgb::new(0, 0, 0),
        &asset,
        RenderOptions {
            color: Some(Rgb::new(0, 255, 0)),
            ..Default::default()
        },
        &mut cells,
        &mut overrides,
    )
    .unwrap();

    // Outside sub-rectangle remains untouched black.
    assert_eq!(display.get(4, 4), Rgb565::BLACK);
    // Centre of sub-rectangle (32, 32) is solid green.
    assert_eq!(display.get(32, 32), Rgb565::GREEN);
}

#[test]
fn draw_asset_zero_alloc_propagates_display_errors() {
    struct FailingDisplay;
    impl OriginDimensions for FailingDisplay {
        fn size(&self) -> Size {
            Size::new(16, 16)
        }
    }
    impl DrawTarget for FailingDisplay {
        type Color = Rgb565;
        type Error = &'static str;

        fn draw_iter<I>(&mut self, _pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<Self::Color>>,
        {
            Err("spi_bus_error")
        }
    }

    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" fill="#ff0000"/></svg>"##;
    let bytes = vecanim_compiler::compile_svg_to_bytes(svg, Default::default()).unwrap();
    let asset = AssetRef::parse(&bytes).unwrap();
    let mut disp = FailingDisplay;
    let mut cells = [CellNode::default(); 64];
    let mut overrides = [NodeOverride::default(); 2];

    let res = draw_asset_zero_alloc(
        &mut disp,
        Point::zero(),
        Size::new(16, 16),
        Rgb::new(0, 0, 0),
        &asset,
        RenderOptions::default(),
        &mut cells,
        &mut overrides,
    );
    assert_eq!(res, Err(vecanim_eg::DrawAssetError::Display("spi_bus_error")));
}

#[test]
fn transparent_edge_pixels_do_not_overwrite_foreground_with_background() {
    // Regression A12: when div255(alpha * cov) == 0, EmbeddedGraphicsSurface must skip
    // writing rather than overwriting pre-existing foreground pixels with `background`.
    use vecanim::Surface;
    use vecanim_eg::EmbeddedGraphicsSurface;

    let mut display = TestDisplay::new(16, 16, Rgb565::RED);
    {
        let mut surf = EmbeddedGraphicsSurface::new(
            &mut display,
            Point::zero(),
            Size::new(16, 16),
            Rgb::new(0, 0, 255),
        );
        // alpha=1, cov=10 -> div255(10) == 0: must leave RED untouched!
        surf.blend_solid_span(4, 2, 8, [0, 255, 0, 1], 10);
        surf.blend_rgba_span(6, 2, &[[0, 255, 0, 1], [0, 255, 0, 255]], 10);
    }
    assert_eq!(display.get(4, 4), Rgb565::RED, "blend_solid_span with effective alpha 0 overwrote foreground");
    assert_eq!(display.get(2, 6), Rgb565::RED, "blend_rgba_span with effective alpha 0 overwrote foreground");
    assert_ne!(display.get(3, 6), Rgb565::RED, "blend_rgba_span with non-zero effective alpha should draw");
}

#[test]
fn surface_origin_near_i32_max_clips_without_overflow() {
    // Regression R14 #10: origin.x + x must not overflow i32 when sub-rectangle sits at i32::MAX.
    use vecanim::Surface;
    use vecanim_eg::EmbeddedGraphicsSurface;

    let mut display = TestDisplay::new(4, 4, Rgb565::BLACK);
    let mut surf = EmbeddedGraphicsSurface::new(
        &mut display,
        Point::new(i32::MAX, 0),
        Size::new(2, 1),
        Rgb::new(0, 0, 0),
    );
    surf.blend_solid_span(0, 1, 1, [255, 0, 0, 255], 255);
    surf.blend_solid_span(0, 0, 2, [255, 0, 0, 255], 255);
    surf.blend_rgba_span(0, 1, &[[255, 0, 0, 255]], 255);
    surf.blend_rgba_span(0, 0, &[[255, 0, 0, 255], [0, 255, 0, 255]], 255);
    assert!(surf.take_error().is_none());

    // Regression R15 #12: `origin = i32::MIN` + `x = 2^31` sums to `0` in i64 and must render `(0,0)`.
    let mut display2 = TestDisplay::new(1, 1, Rgb565::BLACK);
    {
        let mut surf2 = EmbeddedGraphicsSurface::new(
            &mut display2,
            Point::new(i32::MIN, 0),
            Size::new(2_147_483_649, 1),
            Rgb::new(0, 0, 0),
        );
        surf2.blend_solid_span(0, 2_147_483_648, 1, [255, 0, 0, 255], 255);
        assert!(surf2.take_error().is_none());
    }
    assert_eq!(display2.get(0, 0), Rgb565::RED);

    let mut display3 = TestDisplay::new(1, 1, Rgb565::BLACK);
    {
        let mut surf3 = EmbeddedGraphicsSurface::new(
            &mut display3,
            Point::new(i32::MIN, 0),
            Size::new(2_147_483_649, 1),
            Rgb::new(0, 0, 0),
        );
        surf3.blend_rgba_span(0, 2_147_483_648, &[[0, 255, 0, 255]], 255);
        assert!(surf3.take_error().is_none());
    }
    assert_eq!(display3.get(0, 0), Rgb565::GREEN);

    // Regression R16 #8: `blend_solid_span` at exact `i32::MAX` boundary must submit pixels via
    // `draw_iter` rather than losing them to `Rectangle::points()`'s saturating exclusive end.
    struct CaptureDisplay(Vec<Pixel<Rgb565>>);
    impl OriginDimensions for CaptureDisplay {
        fn size(&self) -> Size {
            Size::new(1, 1)
        }
    }
    impl DrawTarget for CaptureDisplay {
        type Color = Rgb565;
        type Error = Infallible;
        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<Self::Color>>,
        {
            self.0.extend(pixels);
            Ok(())
        }
    }
    let mut cap = CaptureDisplay(Vec::new());
    {
        let mut s = EmbeddedGraphicsSurface::new(
            &mut cap,
            Point::new(i32::MAX, 0),
            Size::new(1, 1),
            Rgb::new(0, 0, 0),
        );
        s.blend_solid_span(0, 0, 1, [255, 0, 0, 255], 255);
        assert!(s.take_error().is_none());
    }
    assert_eq!(cap.0, vec![Pixel(Point::new(i32::MAX, 0), Rgb565::RED)]);
    cap.0.clear();
    {
        let mut s = EmbeddedGraphicsSurface::new(
            &mut cap,
            Point::new(0, i32::MAX),
            Size::new(1, 1),
            Rgb::new(0, 0, 0),
        );
        s.blend_solid_span(0, 0, 1, [0, 255, 0, 255], 255);
        assert!(s.take_error().is_none());
    }
    assert_eq!(cap.0, vec![Pixel(Point::new(0, i32::MAX), Rgb565::GREEN)]);

    // Regression R17 #7: ultra-wide spans (`width > i32::MAX`) and spans ending at `i32::MAX`
    // must partition cleanly without `i32` overflow or `Rectangle::columns()` saturation truncation.
    use embedded_graphics_core::primitives::Rectangle;
    struct SpanRecordDisplay {
        rects: Vec<Rectangle>,
        pixels: Vec<Pixel<Rgb565>>,
    }
    impl OriginDimensions for SpanRecordDisplay {
        fn size(&self) -> Size {
            Size::new(1, 1)
        }
    }
    impl DrawTarget for SpanRecordDisplay {
        type Color = Rgb565;
        type Error = Infallible;
        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<Self::Color>>,
        {
            self.pixels.extend(pixels);
            Ok(())
        }
        fn fill_solid(&mut self, area: &Rectangle, _color: Self::Color) -> Result<(), Self::Error> {
            assert!(
                area.size.width <= i32::MAX as u32,
                "fill_solid chunk width {} exceeds i32::MAX and would truncate in Rectangle::columns()",
                area.size.width
            );
            self.rects.push(*area);
            Ok(())
        }
    }
    let mut rec = SpanRecordDisplay {
        rects: Vec::new(),
        pixels: Vec::new(),
    };
    {
        let mut s = EmbeddedGraphicsSurface::new(
            &mut rec,
            Point::new(-1, 0),
            Size::new(2_147_483_649, 1),
            Rgb::new(0, 0, 0),
        );
        s.blend_solid_span(0, 0, 2_147_483_649, [255, 0, 0, 255], 255);
        assert!(s.take_error().is_none());
    }
    assert_eq!(
        rec.rects,
        vec![
            Rectangle::new(Point::new(-1, 0), Size::new(2_147_483_647, 1)),
            Rectangle::new(Point::new(2_147_483_646, 0), Size::new(1, 1)),
        ]
    );
    assert_eq!(rec.pixels, vec![Pixel(Point::new(i32::MAX, 0), Rgb565::RED)]);

    rec.rects.clear();
    rec.pixels.clear();
    {
        let mut s = EmbeddedGraphicsSurface::new(
            &mut rec,
            Point::new(i32::MIN, 0),
            Size::new(u32::MAX, 1),
            Rgb::new(0, 0, 0),
        );
        s.blend_solid_span(0, 0, u32::MAX, [0, 255, 0, 255], 255);
        assert!(s.take_error().is_none());
    }
    let covered_width: u64 = rec.rects.iter().map(|r| u64::from(r.size.width)).sum();
    assert_eq!(covered_width, u64::from(u32::MAX));
    assert_eq!(rec.rects.first().unwrap().top_left, Point::new(i32::MIN, 0));
    assert_eq!(rec.rects.last().unwrap().columns(), 2_147_483_646..i32::MAX);
    assert!(rec.pixels.is_empty());
}
