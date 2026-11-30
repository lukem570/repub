//! # Repub Vector Export
//!
//! Scene-driven PDF and SVG export for Repub documents.
//!
//! Both exporters are driven by [`repub_scene`]: each page is composed into a
//! flat [`Scene`](repub_scene::Scene) of resolved primitives, and those
//! primitives are translated into the target format. The exporters never walk
//! the document's shape tree directly, so geometry, WordArt, text-on-path and
//! tables are already resolved by the time they are emitted.
//!
//! - [`pdf`] writes a valid, viewable PDF. Fills and strokes become path
//!   operators; glyph runs become selectable text in the embedded layout font
//!   (base-14 fallback when the provider has no font file); images are
//!   embedded as XObjects; gradients are approximated by a representative
//!   color. See `docs/TODO.md`.
//! - [`svg`] writes an SVG document. Fills and strokes become `<path>`, glyph
//!   runs become `<text>`, pictures become `<image>` (or a placeholder), and
//!   gradients become `<linearGradient>`/`<radialGradient>` definitions.
//!
//! This crate has no serialization layer.

#![warn(missing_docs)]
#![warn(clippy::all)]

pub mod error;
pub mod pdf;
mod scene_source;
pub mod svg;

pub use error::{VectorError, VectorResult};
pub use pdf::{export_pdf, export_pdf_bytes, export_pdf_page_bytes, PdfOptions};
pub use svg::{export_svg, export_svg_bytes, scene_to_svg, SvgOptions};

#[cfg(test)]
mod tests {
    use super::*;
    use repub_color::Color;
    use repub_fonts::SystemFontProvider;
    use repub_geometry::Rect;
    use repub_model::shape::Shape;
    use repub_model::styles::Fill;
    use repub_model::{Document, PageOrientation, PageSize};

    fn sample_doc() -> Document {
        let mut doc = Document::new(PageSize::Letter, PageOrientation::Portrait);
        let page = doc.page_mut(0).unwrap();
        let mut rect = Shape::rectangle(Rect::new(72.0, 72.0, 200.0, 100.0));
        rect.fill = Fill::Solid(Color::from_rgb8(220, 40, 40));
        page.add_shape(rect);
        let text = Shape::text_frame_with_text(Rect::new(72.0, 200.0, 400.0, 40.0), "Hello PDF");
        page.add_shape(text);
        doc
    }

    #[test]
    fn pdf_bytes_are_a_valid_pdf() {
        let doc = sample_doc();
        let fonts = SystemFontProvider::new().unwrap();
        let bytes = export_pdf_bytes(&doc, &PdfOptions::default(), &fonts).unwrap();
        assert!(
            bytes.starts_with(b"%PDF-"),
            "should begin with the PDF header"
        );
        assert!(bytes.len() > 200, "a one-page PDF should be non-trivial");
        // A well-formed PDF ends with an EOF marker.
        let tail = &bytes[bytes.len().saturating_sub(16)..];
        assert!(
            tail.windows(5).any(|w| w == b"%%EOF"),
            "should end with the %%EOF marker"
        );
    }

    #[test]
    fn pdf_single_page_export_works() {
        let doc = sample_doc();
        let fonts = SystemFontProvider::new().unwrap();
        let bytes = export_pdf_page_bytes(&doc, 0, &PdfOptions::default(), &fonts).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
    }

    #[test]
    fn pdf_text_matrix_keeps_glyphs_upright() {
        let doc = sample_doc();
        let fonts = SystemFontProvider::new().unwrap();
        let bytes = export_pdf_bytes(&doc, &PdfOptions::default(), &fonts).unwrap();
        // The page CTM is y-flipped, so every text matrix must flip back:
        // "1 0 0 -1 x y Tm". A "1 0 0 1 ..." matrix drew the text mirrored at
        // the bottom of the page.
        let upright_tm = bytes
            .windows(64)
            .any(|w| w.ends_with(b" Tm") && window_has(w, b" 0 0 -1 "));
        assert!(
            upright_tm,
            "glyph text matrices should flip the page's flip"
        );
        let mirrored_tm = bytes
            .windows(32)
            .any(|w| w.ends_with(b" Tm") && window_has(w, b"1 0 0 1 "));
        assert!(!mirrored_tm, "no text matrix should keep the page's flip");
    }

    /// A provider that can hand the exporter a font file for the default
    /// text style. The platform default face may be un-embeddable (macOS
    /// resolves a .ttc collection), so the bundled font is loaded under the
    /// default style's family explicitly.
    fn embedding_fonts() -> SystemFontProvider {
        let mut fonts = SystemFontProvider::new().unwrap();
        fonts
            .load_font(
                "Arial",
                400,
                false,
                include_bytes!("../../../assets/fonts/fallback.ttf").to_vec(),
            )
            .unwrap();
        fonts
    }

    #[test]
    fn pdf_embeds_the_layout_font() {
        let doc = sample_doc();
        let fonts = embedding_fonts();
        let bytes = export_pdf_bytes(&doc, &PdfOptions::default(), &fonts).unwrap();
        assert!(
            find(&bytes, b"/Subtype /Type0"),
            "text should use an embedded composite font"
        );
        assert!(
            find(&bytes, b"/Encoding /Identity-H"),
            "the composite font shows raw glyph ids"
        );
        assert!(
            find(&bytes, b"/FontFile2"),
            "the font program should be embedded"
        );
        assert!(
            find(&bytes, b"/ToUnicode"),
            "extracted text needs a ToUnicode map"
        );
        assert!(
            find(&bytes, b"/E0"),
            "glyph runs should select the embedded font resource"
        );
    }

    #[test]
    fn pdf_typographic_characters_are_not_question_marks() {
        let mut doc = Document::new(PageSize::Letter, PageOrientation::Portrait);
        let page = doc.page_mut(0).unwrap();
        let text = Shape::text_frame_with_text(
            Rect::new(72.0, 100.0, 400.0, 40.0),
            "Don\u{2019}t \u{2014} \u{201C}curly\u{201D}\u{2026}",
        );
        page.add_shape(text);

        let fonts = embedding_fonts();
        let bytes = export_pdf_bytes(&doc, &PdfOptions::default(), &fonts).unwrap();
        // With the layout font embedded, glyphs are shown as two-byte glyph
        // ids; the old WinAnsi path replaced each of these characters with a
        // literal "(?)" show string.
        assert!(
            !find(&bytes, b"(?)"),
            "no character should fall back to a question mark"
        );
        assert!(
            find(&bytes, b"/Subtype /Type0"),
            "the text should be drawn with the embedded font"
        );
    }

    #[test]
    fn pdf_embeds_a_picture_as_an_image_xobject() {
        use base64::Engine as _;
        use repub_model::shape::{ImageSource, ShapeKind};

        let mut doc = sample_doc();
        let mut png = Vec::new();
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let mut pic = Shape::picture(Rect::new(100.0, 300.0, 200.0, 150.0));
        if let ShapeKind::Picture(data) = &mut pic.kind {
            data.set_source(ImageSource::Embedded {
                data: b64,
                mime_type: "image/png".into(),
            });
        }
        doc.page_mut(0).unwrap().add_shape(pic);

        let fonts = SystemFontProvider::new().unwrap();
        let bytes = export_pdf_bytes(&doc, &PdfOptions::default(), &fonts).unwrap();
        assert!(
            find(&bytes, b"/Subtype /Image"),
            "the PDF should contain an image XObject"
        );
        assert!(
            find(&bytes, b"/Im0 Do"),
            "the content stream should draw the embedded image"
        );
    }

    /// Whether `needle` occurs in `haystack`.
    fn find(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// Whether `needle` occurs in one scanning window.
    fn window_has(window: &[u8], needle: &[u8]) -> bool {
        window.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn pdf_out_of_range_page_errors() {
        let doc = sample_doc();
        let fonts = SystemFontProvider::new().unwrap();
        assert!(matches!(
            export_pdf_page_bytes(&doc, 9, &PdfOptions::default(), &fonts),
            Err(VectorError::PageOutOfRange(9))
        ));
    }

    #[test]
    fn svg_has_root_and_a_path() {
        let doc = sample_doc();
        let fonts = SystemFontProvider::new().unwrap();
        let bytes = export_svg_bytes(&doc, 0, &SvgOptions::default(), &fonts).unwrap();
        let svg = String::from_utf8(bytes).unwrap();
        assert!(svg.contains("<svg"), "has an <svg> root");
        assert!(svg.contains("</svg>"), "closes the <svg> root");
        assert!(
            svg.contains("<path"),
            "emits at least one <path> for the rectangle"
        );
        assert!(svg.contains("<text"), "emits <text> for the text frame");
    }

    #[test]
    fn svg_gradient_emits_definition() {
        let mut doc = sample_doc();
        let grad = repub_color::LinearGradient::horizontal(Color::RED, Color::BLUE);
        let mut shape = Shape::rectangle(Rect::new(300.0, 300.0, 100.0, 100.0));
        shape.fill = Fill::LinearGradient(grad);
        doc.page_mut(0).unwrap().add_shape(shape);
        let fonts = SystemFontProvider::new().unwrap();
        let bytes = export_svg_bytes(&doc, 0, &SvgOptions::default(), &fonts).unwrap();
        let svg = String::from_utf8(bytes).unwrap();
        assert!(
            svg.contains("<linearGradient"),
            "gradient fill becomes a def"
        );
    }
}
