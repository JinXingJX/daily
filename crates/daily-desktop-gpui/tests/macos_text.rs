// AppKit initialization must run on the main thread.
fn main() {
    #[cfg(target_os = "macos")]
    check_glyphs();
}

#[cfg(target_os = "macos")]
fn check_glyphs() {
    use gpui::{point, px, FontRun, RenderGlyphParams, TextStyle};

    let platform = gpui_platform::current_platform(true);
    let text_system = platform.text_system();
    let font = text_system.font_id(&TextStyle::default().font()).unwrap();
    let text = "Daily打开";
    let font_size = px(16.);
    let layout = text_system.layout_line(
        text,
        font_size,
        &[FontRun {
            len: text.len(),
            font_id: font,
        }],
    );
    assert_eq!(
        layout
            .runs
            .iter()
            .map(|run| run.glyphs.len())
            .sum::<usize>(),
        text.chars().count()
    );
    for run in layout.runs {
        for glyph in run.glyphs {
            let params = RenderGlyphParams {
                font_id: run.font_id,
                glyph_id: glyph.id,
                font_size,
                subpixel_variant: point(0, 0),
                scale_factor: 2.,
                is_emoji: glyph.is_emoji,
                subpixel_rendering: false,
                dilation: 0,
            };
            let bounds = text_system.glyph_raster_bounds(&params).unwrap();
            let (_, pixels) = text_system.rasterize_glyph(&params, bounds).unwrap();
            assert!(
                pixels.iter().any(|&pixel| pixel != 0),
                "Missing glyph for {}",
                &text[glyph.index..]
            );
        }
    }
}
