//! Scene-driven PDF export.
//!
//! Each page of the document is composed into a [`Scene`](repub_scene::Scene)
//! and its primitives are translated into PDF content-stream operators:
//!
//! - [`Primitive::FillPath`](repub_scene::Primitive::FillPath) and
//!   [`Primitive::StrokePath`](repub_scene::Primitive::StrokePath) become path
//!   construction (`m`/`l`/`c`) followed by `f`/`f*`/`S`, with the paint's
//!   color. Gradients are approximated by their first stop color (see TODO),
//!   since broad PDF shading support is not yet wired.
//! - [`Primitive::Glyphs`](repub_scene::Primitive::Glyphs) becomes PDF text:
//!   each run is shown with a standard base-14 font (Helvetica family, chosen
//!   by weight/italic). The run is positioned by a text matrix. This produces
//!   selectable, viewable text; the document's actual font is **not** embedded
//!   (documented simplification — see TODO).
//! - [`Primitive::Image`](repub_scene::Primitive::Image) becomes an image
//!   XObject: JPEG bytes are embedded as-is (`DCTDecode`), everything else is
//!   decoded and embedded as Flate-compressed RGB with an alpha soft mask when
//!   the image isn't fully opaque. URL and placeholder sources (no network
//!   access, matching the raster backend) draw a gray placeholder rectangle.
//!
//! The result is a valid, viewable single- or multi-page PDF. A simple page
//! (filled rectangle + text) renders correctly in standard PDF viewers.

use std::path::Path;

use base64::Engine as _;
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect as PdfRect, Ref, Str, TextStr};
use repub_geometry::{Path as GeomPath, PathSegment, Point, Transform2D};
use repub_scene::{FillRule, ImageRef, Paint, Primitive, Scene};

use crate::error::{VectorError, VectorResult};
use crate::scene_source::compose_pages;
use repub_fonts::FontProvider;
use repub_model::Document;

/// Options for PDF export.
#[derive(Debug, Clone, Default)]
pub struct PdfOptions {
    /// Document title.
    pub title: Option<String>,
    /// Document author.
    pub author: Option<String>,
    /// Document subject.
    pub subject: Option<String>,
    /// Document keywords.
    pub keywords: Vec<String>,
}

/// Export the whole document to PDF bytes (one PDF page per document page).
pub fn export_pdf_bytes(
    doc: &Document,
    options: &PdfOptions,
    fonts: &dyn FontProvider,
) -> VectorResult<Vec<u8>> {
    let indices: Vec<usize> = (0..doc.page_count()).collect();
    let scenes = compose_pages(doc, &indices, fonts);
    write_pdf(&scenes, options)
}

/// Export a single page of the document to PDF bytes.
pub fn export_pdf_page_bytes(
    doc: &Document,
    page: usize,
    options: &PdfOptions,
    fonts: &dyn FontProvider,
) -> VectorResult<Vec<u8>> {
    if doc.page(page).is_none() {
        return Err(VectorError::PageOutOfRange(page));
    }
    let scenes = compose_pages(doc, &[page], fonts);
    write_pdf(&scenes, options)
}

/// Export the whole document to a PDF file.
pub fn export_pdf(
    doc: &Document,
    path: &Path,
    options: &PdfOptions,
    fonts: &dyn FontProvider,
) -> VectorResult<()> {
    let bytes = export_pdf_bytes(doc, options, fonts)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Write one or more composed scenes into a PDF document.
fn write_pdf(scenes: &[Scene], options: &PdfOptions) -> VectorResult<Vec<u8>> {
    let mut pdf = Pdf::new();
    let mut next = 1i32;
    let mut alloc = || {
        let r = Ref::new(next);
        next += 1;
        r
    };

    let catalog = alloc();
    let page_tree = alloc();

    // Four standard base-14 fonts: regular, bold, italic, bold-italic.
    let font_refs = [alloc(), alloc(), alloc(), alloc()];
    let font_names = [b"F0".as_slice(), b"F1", b"F2", b"F3"];
    let font_base = [
        b"Helvetica".as_slice(),
        b"Helvetica-Bold",
        b"Helvetica-Oblique",
        b"Helvetica-BoldOblique",
    ];

    let mut page_refs = Vec::with_capacity(scenes.len());
    let mut content_refs = Vec::with_capacity(scenes.len());
    for _ in scenes {
        page_refs.push(alloc());
        content_refs.push(alloc());
    }

    pdf.catalog(catalog).pages(page_tree);

    {
        let mut pages = pdf.pages(page_tree);
        pages.count(scenes.len() as i32);
        pages.kids(page_refs.iter().copied());
        pages.finish();
    }

    // Standard fonts (shared across pages).
    for i in 0..4 {
        pdf.type1_font(font_refs[i]).base_font(Name(font_base[i]));
    }

    // Each distinct image is embedded once and shared by every page that shows
    // it; distinct non-1 opacities each get an ExtGState.
    let mut images: Vec<EmbeddedImage> = Vec::new();
    let mut alphas: Vec<AlphaState> = Vec::new();
    for prim in scenes.iter().flat_map(|s| &s.primitives) {
        let Primitive::Image {
            source, opacity, ..
        } = prim
        else {
            continue;
        };
        if *opacity < 1.0 {
            let key = alpha_key(*opacity);
            if !alphas.iter().any(|a| a.key == key) {
                alphas.push(AlphaState {
                    key,
                    name: format!("Gs{}", alphas.len()).into_bytes(),
                    id: alloc(),
                });
            }
        }
        if images.iter().any(|e| e.source == *source) {
            continue;
        }
        let Some(img) = prepare_image(source) else {
            continue;
        };
        let id = alloc();
        let smask_ref = img.smask.is_some().then(&mut alloc);
        {
            let mut x = pdf.image_xobject(id, &img.data);
            x.width(img.width as i32);
            x.height(img.height as i32);
            x.bits_per_component(8);
            if img.gray {
                x.color_space().device_gray();
            } else {
                x.color_space().device_rgb();
            }
            x.filter(img.filter);
            if let Some(sid) = smask_ref {
                x.s_mask(sid);
            }
            x.finish();
        }
        if let (Some(sid), Some(mask)) = (smask_ref, &img.smask) {
            let mut s = pdf.image_xobject(sid, mask);
            s.width(img.width as i32);
            s.height(img.height as i32);
            s.bits_per_component(8);
            s.color_space().device_gray();
            s.filter(Filter::FlateDecode);
            s.finish();
        }
        images.push(EmbeddedImage {
            source: source.clone(),
            name: format!("Im{}", images.len()).into_bytes(),
            id,
        });
    }
    for a in &alphas {
        pdf.ext_graphics(a.id)
            .non_stroking_alpha(a.key as f32 / 1000.0);
    }

    // Document info.
    {
        let info = alloc();
        let mut info_dict = pdf.document_info(info);
        if let Some(t) = &options.title {
            info_dict.title(TextStr(t));
        }
        if let Some(a) = &options.author {
            info_dict.author(TextStr(a));
        }
        if let Some(s) = &options.subject {
            info_dict.subject(TextStr(s));
        }
        if !options.keywords.is_empty() {
            info_dict.keywords(TextStr(&options.keywords.join(", ")));
        }
        info_dict.creator(TextStr("Repub"));
        info_dict.producer(TextStr("repub-export-vector"));
    }

    for (i, scene) in scenes.iter().enumerate() {
        let (w, h) = (scene.size.width as f32, scene.size.height as f32);

        {
            let mut page = pdf.page(page_refs[i]);
            page.parent(page_tree);
            page.media_box(PdfRect::new(0.0, 0.0, w, h));
            page.contents(content_refs[i]);
            {
                let mut resources = page.resources();
                let mut font_dict = resources.fonts();
                for j in 0..4 {
                    font_dict.pair(Name(font_names[j]), font_refs[j]);
                }
                font_dict.finish();
                if !images.is_empty() {
                    let mut xobjects = resources.x_objects();
                    for e in &images {
                        xobjects.pair(Name(&e.name), e.id);
                    }
                    xobjects.finish();
                }
                if !alphas.is_empty() {
                    let mut states = resources.ext_g_states();
                    for a in &alphas {
                        states.pair(Name(&a.name), a.id);
                    }
                    states.finish();
                }
                resources.finish();
            }
            page.finish();
        }

        let content = build_content(scene, &font_names, &images, &alphas);
        pdf.stream(content_refs[i], &content.finish());
    }

    Ok(pdf.finish())
}

/// Build a page's content stream from its scene.
///
/// PDF uses a bottom-left origin and y-up; the scene uses top-left y-down, so
/// the content starts with a flip transform `[1 0 0 -1 0 height]`.
fn build_content(
    scene: &Scene,
    font_names: &[&[u8]; 4],
    images: &[EmbeddedImage],
    alphas: &[AlphaState],
) -> Content {
    let mut content = Content::new();
    content.transform([1.0, 0.0, 0.0, -1.0, 0.0, scene.size.height as f32]);

    if let Some(bg) = &scene.background {
        let rect = GeomPath::from_rect(repub_geometry::Rect::new(
            0.0,
            0.0,
            scene.size.width,
            scene.size.height,
        ));
        fill_path(
            &mut content,
            &rect,
            Transform2D::IDENTITY,
            bg,
            FillRule::NonZero,
        );
    }

    for prim in &scene.primitives {
        emit_primitive(&mut content, prim, font_names, images, alphas);
    }
    content
}

fn emit_primitive(
    content: &mut Content,
    prim: &Primitive,
    font_names: &[&[u8]; 4],
    images: &[EmbeddedImage],
    alphas: &[AlphaState],
) {
    match prim {
        Primitive::FillPath {
            path,
            paint,
            fill_rule,
            transform,
            ..
        } => {
            fill_path(content, path, *transform, paint, *fill_rule);
        }
        Primitive::StrokePath {
            path,
            paint,
            width,
            dash,
            transform,
            ..
        } => {
            content.save_state();
            let c = paint.primary_color();
            content.set_stroke_rgb(c.r as f32, c.g as f32, c.b as f32);
            content.set_line_width(*width as f32);
            if let Some(dashes) = dash {
                if !dashes.is_empty() {
                    let arr: Vec<f32> = dashes.iter().map(|d| *d as f32).collect();
                    content.set_dash_pattern(arr, 0.0);
                }
            }
            append_path(content, path, *transform);
            content.stroke();
            content.restore_state();
        }
        Primitive::Glyphs {
            font,
            size,
            glyphs,
            paint,
            transform,
            ..
        } => {
            if glyphs.is_empty() {
                return;
            }
            let c = paint.primary_color();
            let font_index = font_index(font.weight, font.italic);
            content.save_state();
            content.begin_text();
            content.set_fill_rgb(c.r as f32, c.g as f32, c.b as f32);
            content.set_font(Name(font_names[font_index]), *size as f32);
            // Each glyph is placed by an absolute text matrix. The content
            // stream's CTM is y-flipped for the scene's top-down coordinates,
            // so the text matrix flips vertically too: the two cancel and the
            // glyphs come out upright at the scene position.
            for g in glyphs {
                let p = transform.transform_point(Point::new(g.x, g.y));
                content.set_text_matrix([1.0, 0.0, 0.0, -1.0, p.x as f32, p.y as f32]);
                let mut buf = [0u8; 4];
                let s = g.ch.encode_utf8(&mut buf);
                content.show(Str(encode_winansi(s).as_slice()));
            }
            content.end_text();
            content.restore_state();
        }
        Primitive::Image {
            source,
            dest,
            crop,
            opacity,
            transform,
            ..
        } => {
            let Some(entry) = images.iter().find(|e| e.source == *source) else {
                // Unresolved source (URL, missing file): gray placeholder box
                content.save_state();
                content.set_fill_rgb(0.88, 0.88, 0.88);
                content.set_stroke_rgb(0.63, 0.63, 0.63);
                content.set_line_width(0.5);
                let rect = GeomPath::from_rect(*dest);
                append_path(content, &rect, *transform);
                content.fill_nonzero_and_stroke();
                content.restore_state();
                return;
            };
            content.save_state();
            if *opacity < 1.0 {
                let key = alpha_key(*opacity);
                if let Some(a) = alphas.iter().find(|a| a.key == key) {
                    content.set_parameters(Name(&a.name));
                }
            }
            // The crop region (normalized, the whole image when none) fills
            // `dest`; anything outside it is clipped away.
            let (cx, cy, cw, ch) = match crop {
                Some(c) => (c.x(), c.y(), c.width().max(1e-6), c.height().max(1e-6)),
                None => (0.0, 0.0, 1.0, 1.0),
            };
            if crop.is_some() {
                append_path(content, &GeomPath::from_rect(*dest), *transform);
                content.clip_nonzero();
                content.end_path();
            }
            let w = dest.width() / cw;
            let h = dest.height() / ch;
            let x = dest.x() - cx * w;
            let y = dest.y() - cy * h;
            content.transform(matrix(transform));
            // Unit image square onto the full image's rect, upright under the
            // page's y-flip: (u, v) -> (x + w*u, y + h - h*v)
            content.transform([w as f32, 0.0, 0.0, -h as f32, x as f32, (y + h) as f32]);
            content.x_object(Name(&entry.name));
            content.restore_state();
        }
    }
}

fn fill_path(
    content: &mut Content,
    path: &GeomPath,
    transform: Transform2D,
    paint: &Paint,
    fill_rule: FillRule,
) {
    content.save_state();
    let c = paint.primary_color();
    content.set_fill_rgb(c.r as f32, c.g as f32, c.b as f32);
    append_path(content, path, transform);
    match fill_rule {
        FillRule::NonZero => content.fill_nonzero(),
        FillRule::EvenOdd => content.fill_even_odd(),
    };
    content.restore_state();
}

/// Append a geometry path's segments to the content stream, transformed.
fn append_path(content: &mut Content, path: &GeomPath, transform: Transform2D) {
    let tp = |p: Point| transform.transform_point(p);
    for seg in &path.segments {
        match *seg {
            PathSegment::MoveTo(p) => {
                let p = tp(p);
                content.move_to(p.x as f32, p.y as f32);
            }
            PathSegment::LineTo(p) => {
                let p = tp(p);
                content.line_to(p.x as f32, p.y as f32);
            }
            PathSegment::QuadTo(c, e) => {
                // Elevate the quadratic to a cubic for PDF, which has no quad op.
                let (c, e) = (tp(c), tp(e));
                // Approximate: use the quad control as both cubic controls.
                content.cubic_to(
                    c.x as f32, c.y as f32, c.x as f32, c.y as f32, e.x as f32, e.y as f32,
                );
            }
            PathSegment::CubicTo(c1, c2, e) => {
                let (c1, c2, e) = (tp(c1), tp(c2), tp(e));
                content.cubic_to(
                    c1.x as f32,
                    c1.y as f32,
                    c2.x as f32,
                    c2.y as f32,
                    e.x as f32,
                    e.y as f32,
                );
            }
            PathSegment::Close => {
                content.close_path();
            }
        }
    }
}

/// An image XObject written into the PDF, matched back to primitives by source.
struct EmbeddedImage {
    source: ImageRef,
    name: Vec<u8>,
    id: Ref,
}

/// An ExtGState carrying one non-stroking alpha, for image opacity.
struct AlphaState {
    key: u16,
    name: Vec<u8>,
    id: Ref,
}

/// Opacities bucketed to 1/1000 so equal values share one ExtGState.
fn alpha_key(opacity: f64) -> u16 {
    (opacity.clamp(0.0, 1.0) * 1000.0).round() as u16
}

/// A [`Transform2D`] as a PDF `cm` matrix.
fn matrix(t: &Transform2D) -> [f32; 6] {
    [
        t.a as f32,
        t.b as f32,
        t.c as f32,
        t.d as f32,
        t.tx as f32,
        t.ty as f32,
    ]
}

/// Image data ready for a PDF XObject.
struct PdfImage {
    width: u32,
    height: u32,
    /// Original JPEG bytes (`DCTDecode`) or Flate-compressed raw samples.
    data: Vec<u8>,
    filter: Filter,
    /// DeviceGray rather than DeviceRGB.
    gray: bool,
    /// Flate-compressed 8-bit alpha channel, when not fully opaque.
    smask: Option<Vec<u8>>,
}

/// Resolve an image source to its encoded bytes. URLs are not fetched (no
/// network access, matching the raster backend) and placeholders have none.
fn image_bytes(source: &ImageRef) -> Option<Vec<u8>> {
    match source {
        ImageRef::File(path) => std::fs::read(path).ok(),
        ImageRef::Embedded { data, .. } => {
            base64::engine::general_purpose::STANDARD.decode(data).ok()
        }
        ImageRef::Url(_) | ImageRef::Placeholder => None,
    }
}

/// Decode an image source into PDF-embeddable form.
fn prepare_image(source: &ImageRef) -> Option<PdfImage> {
    let bytes = image_bytes(source)?;
    let img = image::load_from_memory(&bytes).ok()?;
    let (width, height) = (img.width(), img.height());

    // JPEG streams embed as-is: PDF viewers decode DCT natively
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let gray = match img.color() {
            image::ColorType::Rgb8 => false,
            image::ColorType::L8 => true,
            // Uncommon JPEG color space: fall through to raw embedding
            _ => {
                return Some(raw_image(width, height, &img));
            }
        };
        return Some(PdfImage {
            width,
            height,
            data: bytes,
            filter: Filter::DctDecode,
            gray,
            smask: None,
        });
    }
    Some(raw_image(width, height, &img))
}

/// Embed decoded pixels as Flate-compressed RGB, with an alpha soft mask when
/// the image is not fully opaque.
fn raw_image(width: u32, height: u32, img: &image::DynamicImage) -> PdfImage {
    let rgba = img.to_rgba8();
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    let mut alpha = Vec::with_capacity(rgba.len() / 4);
    let mut opaque = true;
    for px in rgba.pixels() {
        rgb.extend_from_slice(&px.0[..3]);
        alpha.push(px.0[3]);
        opaque &= px.0[3] == 0xFF;
    }
    PdfImage {
        width,
        height,
        data: flate(&rgb),
        filter: Filter::FlateDecode,
        gray: false,
        smask: (!opaque).then(|| flate(&alpha)),
    }
}

/// Zlib-compress a stream for `FlateDecode`.
fn flate(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    // Writing into a Vec cannot fail
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_default()
}

/// Pick the base-14 font index for a weight/italic combination.
fn font_index(weight: u16, italic: bool) -> usize {
    let bold = weight >= 600;
    match (bold, italic) {
        (false, false) => 0,
        (true, false) => 1,
        (false, true) => 2,
        (true, true) => 3,
    }
}

/// Encode a short UTF-8 string into WinAnsi-ish single bytes for the base-14
/// fonts, replacing anything non-Latin-1 with `?`.
fn encode_winansi(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| {
            let code = c as u32;
            if code <= 0xFF {
                code as u8
            } else {
                b'?'
            }
        })
        .collect()
}
