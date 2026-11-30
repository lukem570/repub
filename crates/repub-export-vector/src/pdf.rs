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
//! - [`Primitive::Glyphs`](repub_scene::Primitive::Glyphs) becomes PDF text.
//!   The face the layout was measured with is embedded (via
//!   [`FontProvider::font_file`]) as a Type0/Identity-H font showing glyph
//!   ids, so exported spacing matches the canvas exactly and any character
//!   the font covers renders. When the provider has no embeddable file for a
//!   face, the run falls back to a standard base-14 font (Helvetica family by
//!   weight/italic) in WinAnsi encoding.
//! - [`Primitive::Image`](repub_scene::Primitive::Image) becomes an image
//!   XObject: JPEG bytes are embedded as-is (`DCTDecode`), everything else is
//!   decoded and embedded as Flate-compressed RGB with an alpha soft mask when
//!   the image isn't fully opaque. URL and placeholder sources (no network
//!   access, matching the raster backend) draw a gray placeholder rectangle.
//!
//! The result is a valid, viewable single- or multi-page PDF. A simple page
//! (filled rectangle + text) renders correctly in standard PDF viewers.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use base64::Engine as _;
use pdf_writer::types::{CidFontType, FontFlags, SystemInfo, UnicodeCmap};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect as PdfRect, Ref, Str, TextStr};
use repub_geometry::{Path as GeomPath, PathSegment, Point, Transform2D};
use repub_scene::{FillRule, FontRef, ImageRef, Paint, Primitive, Scene};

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
    write_pdf(&scenes, options, fonts)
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
    write_pdf(&scenes, options, fonts)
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
fn write_pdf(
    scenes: &[Scene],
    options: &PdfOptions,
    fonts: &dyn FontProvider,
) -> VectorResult<Vec<u8>> {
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

    // Standard fonts (shared across pages), for glyph runs whose face the
    // provider cannot hand over for embedding.
    for i in 0..4 {
        pdf.type1_font(font_refs[i])
            .base_font(Name(font_base[i]))
            .encoding_predefined(Name(b"WinAnsiEncoding"));
    }

    // Embed each face used by glyph runs that the provider has a font file
    // for, so the PDF draws the same font the layout was measured with.
    let mut used_fonts: Vec<(FontRef, BTreeSet<char>)> = Vec::new();
    for prim in scenes.iter().flat_map(|s| &s.primitives) {
        let Primitive::Glyphs { font, glyphs, .. } = prim else {
            continue;
        };
        let chars = match used_fonts.iter_mut().find(|(f, _)| f == font) {
            Some((_, chars)) => chars,
            None => {
                used_fonts.push((font.clone(), BTreeSet::new()));
                &mut used_fonts.last_mut().unwrap().1
            }
        };
        chars.extend(glyphs.iter().map(|g| g.ch));
    }
    let mut embedded_fonts: Vec<EmbeddedFont> = Vec::new();
    for (font, chars) in &used_fonts {
        let Some(data) = fonts.font_file(&font.family, font.weight, font.italic) else {
            continue;
        };
        let name = format!("E{}", embedded_fonts.len()).into_bytes();
        if let Some(embedded) = embed_font(&mut pdf, &mut alloc, font, chars, &data, name) {
            embedded_fonts.push(embedded);
        }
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
                for e in &embedded_fonts {
                    font_dict.pair(Name(&e.name), e.id);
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

        let content = build_content(scene, &font_names, &embedded_fonts, &images, &alphas);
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
    embedded_fonts: &[EmbeddedFont],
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
        emit_primitive(
            &mut content,
            prim,
            font_names,
            embedded_fonts,
            images,
            alphas,
        );
    }
    content
}

fn emit_primitive(
    content: &mut Content,
    prim: &Primitive,
    font_names: &[&[u8]; 4],
    embedded_fonts: &[EmbeddedFont],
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
            let embedded = embedded_fonts.iter().find(|e| e.source == *font);
            content.save_state();
            content.begin_text();
            content.set_fill_rgb(c.r as f32, c.g as f32, c.b as f32);
            match embedded {
                Some(e) => content.set_font(Name(&e.name), *size as f32),
                None => {
                    let index = font_index(font.weight, font.italic);
                    content.set_font(Name(font_names[index]), *size as f32)
                }
            };
            // Each glyph is placed by an absolute text matrix, so spacing on
            // the page is exactly the layout's spacing. The content stream's
            // CTM is y-flipped for the scene's top-down coordinates, so the
            // text matrix flips vertically too: the two cancel and the glyphs
            // come out upright at the scene position.
            for g in glyphs {
                let p = transform.transform_point(Point::new(g.x, g.y));
                content.set_text_matrix([1.0, 0.0, 0.0, -1.0, p.x as f32, p.y as f32]);
                match embedded {
                    Some(e) => {
                        let gid = e.glyphs.get(&g.ch).copied().unwrap_or(0);
                        content.show(Str(&gid.to_be_bytes()));
                    }
                    None => {
                        content.show(Str(&[winansi_byte(g.ch)]));
                    }
                }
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

/// A font embedded as a Type0/Identity-H font, matched back to glyph runs by
/// the scene's [`FontRef`].
struct EmbeddedFont {
    source: FontRef,
    /// Page resource name (`E0`, `E1`, ...).
    name: Vec<u8>,
    /// The Type0 font dictionary.
    id: Ref,
    /// Glyph id for each character used with this font (0 when uncovered).
    glyphs: HashMap<char, u16>,
}

/// Embed a font file as a Type0 font with an Identity-H CID font behind it,
/// covering `chars`. Returns `None` when the bytes aren't an embeddable
/// TrueType font (a collection, or unparsable), in which case glyph runs fall
/// back to the base-14 fonts.
fn embed_font(
    pdf: &mut Pdf,
    alloc: &mut dyn FnMut() -> Ref,
    source: &FontRef,
    chars: &BTreeSet<char>,
    data: &[u8],
    name: Vec<u8>,
) -> Option<EmbeddedFont> {
    // A .ttc collection is not a valid FontFile2 payload.
    if ttf_parser::fonts_in_collection(data).is_some() {
        return None;
    }
    let face = ttf_parser::Face::parse(data, 0).ok()?;
    let units = face.units_per_em();
    if units == 0 {
        return None;
    }
    // Glyph-space units to PDF's per-mille text space.
    let em = 1000.0 / units as f32;

    let mut glyphs: HashMap<char, u16> = HashMap::new();
    let mut widths: BTreeMap<u16, f32> = BTreeMap::new();
    for &ch in chars {
        let gid = face.glyph_index(ch).map(|g| g.0).unwrap_or(0);
        glyphs.insert(ch, gid);
        let advance = face
            .glyph_hor_advance(ttf_parser::GlyphId(gid))
            .unwrap_or(0);
        widths.insert(gid, advance as f32 * em);
    }

    let ps_name = postscript_name(&face)
        .unwrap_or_else(|| format!("Repub{}", String::from_utf8_lossy(&name)));

    let type0 = alloc();
    let cid = alloc();
    let descriptor = alloc();
    let font_file = alloc();
    let to_unicode = alloc();

    pdf.type0_font(type0)
        .base_font(Name(ps_name.as_bytes()))
        .encoding_predefined(Name(b"Identity-H"))
        .descendant_font(cid)
        .to_unicode(to_unicode);

    {
        let mut cid_font = pdf.cid_font(cid);
        cid_font.subtype(CidFontType::Type2);
        cid_font.base_font(Name(ps_name.as_bytes()));
        cid_font.system_info(SystemInfo {
            registry: Str(b"Adobe"),
            ordering: Str(b"Identity"),
            supplement: 0,
        });
        cid_font.font_descriptor(descriptor);
        cid_font.default_width(0.0);
        {
            let mut w = cid_font.widths();
            for (gid, width) in &widths {
                w.consecutive(*gid, [*width]);
            }
        }
        cid_font.cid_to_gid_map_predefined(Name(b"Identity"));
    }

    {
        let mut desc = pdf.font_descriptor(descriptor);
        desc.name(Name(ps_name.as_bytes()));
        let mut flags = FontFlags::SYMBOLIC;
        if source.italic {
            flags |= FontFlags::ITALIC;
        }
        desc.flags(flags);
        let bbox = face.global_bounding_box();
        desc.bbox(PdfRect::new(
            bbox.x_min as f32 * em,
            bbox.y_min as f32 * em,
            bbox.x_max as f32 * em,
            bbox.y_max as f32 * em,
        ));
        desc.italic_angle(face.italic_angle());
        desc.ascent(face.ascender() as f32 * em);
        desc.descent(face.descender() as f32 * em);
        desc.cap_height(face.capital_height().unwrap_or(face.ascender()) as f32 * em);
        // The spec wants the dominant vertical stem width, which TrueType
        // fonts don't record; this is the common weight-based estimate.
        desc.stem_v(10.0 + 0.244 * (source.weight as f32 - 50.0));
        desc.font_file2(font_file);
    }

    {
        let compressed = flate(data);
        let mut stream = pdf.stream(font_file, &compressed);
        stream.filter(Filter::FlateDecode);
        stream.pair(Name(b"Length1"), data.len() as i32);
    }

    {
        let mut cmap = UnicodeCmap::new(
            Name(b"Custom"),
            SystemInfo {
                registry: Str(b"Adobe"),
                ordering: Str(b"UCS"),
                supplement: 0,
            },
        );
        // One entry per glyph; the first character wins when two share one.
        let mut by_gid: BTreeMap<u16, char> = BTreeMap::new();
        for &ch in chars {
            let gid = glyphs[&ch];
            if gid != 0 {
                by_gid.entry(gid).or_insert(ch);
            }
        }
        for (gid, ch) in by_gid {
            cmap.pair(gid, ch);
        }
        let bytes = flate(&cmap.finish());
        pdf.stream(to_unicode, &bytes).filter(Filter::FlateDecode);
    }

    Some(EmbeddedFont {
        source: source.clone(),
        name,
        id: type0,
        glyphs,
    })
}

/// A face's PostScript name, whitespace stripped for use as a PDF name.
fn postscript_name(face: &ttf_parser::Face) -> Option<String> {
    face.names().into_iter().find_map(|n| {
        if n.name_id != ttf_parser::name_id::POST_SCRIPT_NAME {
            return None;
        }
        let name: String = n
            .to_string()?
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        (!name.is_empty()).then_some(name)
    })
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

/// A character's WinAnsi (CP-1252) code for the base-14 fonts, `?` when the
/// encoding has no slot for it.
fn winansi_byte(c: char) -> u8 {
    match c as u32 {
        // ASCII and the Latin-1 upper range match WinAnsi directly; the
        // 0x80..0x9F slots hold typographic characters instead of controls.
        code @ (0x00..=0x7F | 0xA0..=0xFF) => code as u8,
        _ => match c {
            '\u{20AC}' => 0x80, // €
            '\u{201A}' => 0x82, // ‚
            '\u{0192}' => 0x83, // ƒ
            '\u{201E}' => 0x84, // „
            '\u{2026}' => 0x85, // …
            '\u{2020}' => 0x86, // †
            '\u{2021}' => 0x87, // ‡
            '\u{02C6}' => 0x88, // ˆ
            '\u{2030}' => 0x89, // ‰
            '\u{0160}' => 0x8A, // Š
            '\u{2039}' => 0x8B, // ‹
            '\u{0152}' => 0x8C, // Œ
            '\u{017D}' => 0x8E, // Ž
            '\u{2018}' => 0x91, // '
            '\u{2019}' => 0x92, // '
            '\u{201C}' => 0x93, // "
            '\u{201D}' => 0x94, // "
            '\u{2022}' => 0x95, // •
            '\u{2013}' => 0x96, // –
            '\u{2014}' => 0x97, // —
            '\u{02DC}' => 0x98, // ˜
            '\u{2122}' => 0x99, // ™
            '\u{0161}' => 0x9A, // š
            '\u{203A}' => 0x9B, // ›
            '\u{0153}' => 0x9C, // œ
            '\u{017E}' => 0x9E, // ž
            '\u{0178}' => 0x9F, // Ÿ
            _ => b'?',
        },
    }
}
