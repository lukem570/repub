//! Font loading, metrics, and the [`FontProvider`] trait.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use fontdue::{Font, FontSettings};

use crate::error::{FontError, FontResult};

/// The bundled regular face (Selawik), the same file the canvas renders with.
const BUNDLED_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/selawk.ttf");
/// The bundled bold face (Selawik Bold).
const BUNDLED_BOLD: &[u8] = include_bytes!("../../../assets/fonts/selawkb.ttf");

/// Weights from this up use the bold face, as the canvas does.
const BOLD_WEIGHT: u16 = 600;

/// Font metrics for a specific font and size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontMetrics {
    /// Distance from baseline to top of tallest character
    pub ascent: f64,
    /// Distance from baseline to bottom of lowest descender (positive value)
    pub descent: f64,
    /// Recommended line height
    pub line_height: f64,
    /// Height of lowercase 'x'
    pub x_height: f64,
    /// Height of capital letters
    pub cap_height: f64,
    /// Width of space character
    pub space_width: f64,
    /// Underline position (from baseline, positive = below)
    pub underline_position: f64,
    /// Underline thickness
    pub underline_thickness: f64,
}

impl FontMetrics {
    /// Calculate metrics for a font at a given size.
    pub fn from_font(font: &Font, size: f64) -> Self {
        let metrics = font
            .horizontal_line_metrics(size as f32)
            .unwrap_or(fontdue::LineMetrics {
                ascent: size as f32 * 0.8,
                descent: size as f32 * -0.2,
                line_gap: 0.0,
                new_line_size: size as f32,
            });

        // Get space width
        let space_metrics = font.metrics(' ', size as f32);
        let space_width = space_metrics.advance_width as f64;

        // Approximate x-height and cap-height
        let x_metrics = font.metrics('x', size as f32);
        let cap_metrics = font.metrics('H', size as f32);

        Self {
            ascent: metrics.ascent as f64,
            descent: -metrics.descent as f64, // fontdue returns negative
            line_height: metrics.new_line_size as f64,
            x_height: x_metrics.height as f64,
            cap_height: cap_metrics.height as f64,
            space_width,
            underline_position: metrics.descent as f64 * 0.5,
            underline_thickness: (size / 12.0).max(1.0),
        }
    }

    /// Total height from ascent to descent.
    pub fn total_height(&self) -> f64 {
        self.ascent + self.descent
    }
}

/// Character metrics for layout.
#[derive(Debug, Clone, Copy)]
pub struct CharMetrics {
    /// Advance width (how far to move for next character)
    pub advance: f64,
    /// Left side bearing
    pub lsb: f64,
    /// Glyph width
    pub width: f64,
    /// Glyph height
    pub height: f64,
}

/// Font provider trait for abstracting font access.
pub trait FontProvider: Send + Sync {
    /// Get a font by family name and style.
    fn get_font(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Font>>;

    /// Get the default font.
    fn default_font(&self) -> Arc<Font>;

    /// Get the fallback font chain.
    fn fallback_fonts(&self) -> &[String] {
        &[]
    }

    /// Get a font with fallback support.
    /// Tries the requested font first, then each fallback in order,
    /// finally returning the default font.
    fn get_font_with_fallback(&self, family: &str, weight: u16, italic: bool) -> Arc<Font> {
        // Try exact match first
        if let Some(font) = self.get_font(family, weight, italic) {
            return font;
        }

        // Try each fallback font
        for fallback in self.fallback_fonts() {
            if let Some(font) = self.get_font(fallback, weight, italic) {
                return font;
            }
        }

        // Last resort: default font
        self.default_font()
    }

    /// Measure text with a given font and size, including kerning.
    fn measure_text(&self, text: &str, font: &Font, size: f64) -> f64 {
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            return 0.0;
        }

        let mut width = 0.0;
        for i in 0..chars.len() {
            width += font.metrics(chars[i], size as f32).advance_width as f64;

            // Add kerning if there's a next character
            if i + 1 < chars.len() {
                width += self.get_kerning(font, chars[i], chars[i + 1], size);
            }
        }
        width
    }

    /// Measure text without kerning (faster for single characters or when kerning isn't needed).
    fn measure_text_no_kerning(&self, text: &str, font: &Font, size: f64) -> f64 {
        text.chars()
            .map(|c| font.metrics(c, size as f32).advance_width as f64)
            .sum()
    }

    /// Measure a single character.
    fn measure_char(&self, c: char, font: &Font, size: f64) -> CharMetrics {
        let m = font.metrics(c, size as f32);
        CharMetrics {
            advance: m.advance_width as f64,
            lsb: m.bounds.xmin as f64,
            width: m.bounds.width as f64,
            height: m.bounds.height as f64,
        }
    }

    /// Get font metrics for a font at a given size.
    fn get_metrics(&self, font: &Font, size: f64) -> FontMetrics {
        FontMetrics::from_font(font, size)
    }

    /// Kerning between two characters, from the font's own kern table — the
    /// same source the canvas renderer uses, so measured and drawn text agree.
    fn get_kerning(&self, font: &Font, left: char, right: char, size: f64) -> f64 {
        font.horizontal_kern(left, right, size as f32)
            .map(f64::from)
            .unwrap_or(0.0)
    }

    /// The raw bytes of the font file that [`get_font_with_fallback`] would
    /// resolve for this request, so exporters can embed the same face the
    /// layout was measured with. `None` when the provider cannot supply an
    /// embeddable file (the exporter then falls back to a standard font).
    ///
    /// [`get_font_with_fallback`]: FontProvider::get_font_with_fallback
    fn font_file(&self, _family: &str, _weight: u16, _italic: bool) -> Option<Arc<Vec<u8>>> {
        None
    }
}

/// A font with its identifying information.
#[derive(Clone)]
pub struct LoadedFont {
    /// The font family name
    pub family: String,
    /// Font weight (100-900)
    pub weight: u16,
    /// Whether the font is italic
    pub italic: bool,
    /// The loaded font
    pub font: Arc<Font>,
}

/// Standard font weights for matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FontWeight {
    /// Thin (100)
    Thin = 100,
    /// Extra Light (200)
    ExtraLight = 200,
    /// Light (300)
    Light = 300,
    /// Normal/Regular (400)
    Normal = 400,
    /// Medium (500)
    Medium = 500,
    /// Semi Bold (600)
    SemiBold = 600,
    /// Bold (700)
    Bold = 700,
    /// Extra Bold (800)
    ExtraBold = 800,
    /// Black (900)
    Black = 900,
}

impl FontWeight {
    /// Convert a numeric weight to the nearest standard weight.
    pub fn from_numeric(weight: u16) -> Self {
        match weight {
            0..=149 => FontWeight::Thin,
            150..=249 => FontWeight::ExtraLight,
            250..=349 => FontWeight::Light,
            350..=449 => FontWeight::Normal,
            450..=549 => FontWeight::Medium,
            550..=649 => FontWeight::SemiBold,
            650..=749 => FontWeight::Bold,
            750..=849 => FontWeight::ExtraBold,
            _ => FontWeight::Black,
        }
    }

    /// Get the numeric value of this weight.
    pub fn as_numeric(self) -> u16 {
        self as u16
    }
}

/// Default fallback font chain for common font families.
pub const DEFAULT_FALLBACK_FONTS: &[&str] = &[
    "Arial",
    "Helvetica",
    "Helvetica Neue",
    "Liberation Sans",
    "DejaVu Sans",
    "sans-serif",
];

/// System font provider that loads fonts from the system.
pub struct SystemFontProvider {
    /// Loaded fonts by cache key
    fonts: HashMap<String, Arc<Font>>,
    /// Raw font-file bytes by the same cache key, for export embedding
    data: HashMap<String, Arc<Vec<u8>>>,
    /// Font family to weights/styles mapping for smart matching
    font_families: HashMap<String, Vec<(u16, bool)>>,
    /// Installed faces resolved through the registry, by (family, bold,
    /// italic) — the same key the canvas atlas caches faces under. `None`
    /// remembers a failed lookup.
    #[allow(clippy::type_complexity)]
    installed: RwLock<HashMap<(String, bool, bool), Option<(Arc<Font>, Arc<Vec<u8>>)>>>,
    /// The bundled regular face (Selawik), the final fallback
    default: Arc<Font>,
    /// Raw bytes behind the bundled regular face
    default_data: Arc<Vec<u8>>,
    /// The bundled bold face (Selawik Bold)
    bold: Arc<Font>,
    /// Raw bytes behind the bundled bold face
    bold_data: Arc<Vec<u8>>,
    /// Fallback font chain (consulted for explicitly loaded fonts)
    fallback_fonts: Vec<String>,
}

impl SystemFontProvider {
    /// Create a new system font provider.
    pub fn new() -> FontResult<Self> {
        let (default, default_data) = Self::bundled_face(BUNDLED_REGULAR)?;
        let (bold, bold_data) = Self::bundled_face(BUNDLED_BOLD)?;

        Ok(Self {
            fonts: HashMap::new(),
            data: HashMap::new(),
            font_families: HashMap::new(),
            installed: RwLock::new(HashMap::new()),
            default,
            default_data,
            bold,
            bold_data,
            fallback_fonts: DEFAULT_FALLBACK_FONTS
                .iter()
                .map(|s| s.to_string())
                .collect(),
        })
    }

    /// Create a new system font provider with custom fallbacks.
    pub fn with_fallbacks(fallbacks: Vec<String>) -> FontResult<Self> {
        let mut provider = Self::new()?;
        provider.fallback_fonts = fallbacks;
        Ok(provider)
    }

    /// Set the fallback font chain.
    pub fn set_fallback_fonts(&mut self, fallbacks: Vec<String>) {
        self.fallback_fonts = fallbacks;
    }

    /// Parse a bundled face, keeping its bytes for export embedding.
    fn bundled_face(bytes: &'static [u8]) -> FontResult<(Arc<Font>, Arc<Vec<u8>>)> {
        let font = Font::from_bytes(bytes, FontSettings::default())
            .map(Arc::new)
            .map_err(|e| FontError::InvalidFont(e.to_string()))?;
        Ok((font, Arc::new(bytes.to_vec())))
    }

    /// The installed face for a request, resolved through the font registry
    /// exactly as the canvas does: the closest face of the requested family,
    /// or nothing — never a different family.
    fn installed(
        &self,
        family: &str,
        weight: u16,
        italic: bool,
    ) -> Option<(Arc<Font>, Arc<Vec<u8>>)> {
        let key = (family.trim().to_lowercase(), weight >= BOLD_WEIGHT, italic);
        if let Some(cached) = self.installed.read().ok()?.get(&key) {
            return cached.clone();
        }
        let loaded = (|| {
            let file = crate::registry::registry().find(&key.0, key.1, key.2)?;
            let data = std::fs::read(&file.path).ok()?;
            let settings = FontSettings {
                collection_index: file.index,
                ..FontSettings::default()
            };
            let font = Font::from_bytes(data.as_slice(), settings).ok()?;
            Some((Arc::new(font), Arc::new(data)))
        })();
        if let Ok(mut cache) = self.installed.write() {
            cache.insert(key, loaded.clone());
        }
        loaded
    }

    /// The bundled face for a weight: Selawik, bold from `BOLD_WEIGHT` up —
    /// the same fallback the canvas atlas uses for families it can't find.
    fn bundled_for(&self, weight: u16) -> (&Arc<Font>, &Arc<Vec<u8>>) {
        if weight >= BOLD_WEIGHT {
            (&self.bold, &self.bold_data)
        } else {
            (&self.default, &self.default_data)
        }
    }

    /// Load a font from bytes.
    pub fn load_font(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        data: Vec<u8>,
    ) -> FontResult<()> {
        let font = Font::from_bytes(data.as_slice(), FontSettings::default())
            .map_err(|e| FontError::InvalidFont(e.to_string()))?;

        let key = Self::font_key(family, weight, italic);
        self.fonts.insert(key.clone(), Arc::new(font));
        self.data.insert(key, Arc::new(data));

        // Track font family variants for smart matching
        let family_lower = family.to_lowercase();
        self.font_families
            .entry(family_lower)
            .or_default()
            .push((weight, italic));

        Ok(())
    }

    /// Generate a cache key for a font.
    fn font_key(family: &str, weight: u16, italic: bool) -> String {
        format!("{}:{}:{}", family.to_lowercase(), weight, italic)
    }

    /// Find the closest matching font variant for a family.
    /// Returns the best match based on weight and italic preferences.
    fn find_closest_match(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Font>> {
        let key = self.find_closest_key(family, weight, italic)?;
        self.fonts.get(&key).cloned()
    }

    /// The cache key of the closest matching variant for a family.
    fn find_closest_key(&self, family: &str, weight: u16, italic: bool) -> Option<String> {
        let family_lower = family.to_lowercase();
        let variants = self.font_families.get(&family_lower)?;

        if variants.is_empty() {
            return None;
        }

        // First, try to find variants with matching italic
        let matching_italic: Vec<_> = variants.iter().filter(|(_, i)| *i == italic).collect();

        let candidates = if matching_italic.is_empty() {
            // No italic match, use all variants (will fall back to non-italic)
            variants.iter().collect::<Vec<_>>()
        } else {
            matching_italic
        };

        // Find the closest weight
        let closest = candidates
            .iter()
            .min_by_key(|(w, _)| ((*w as i32) - (weight as i32)).abs())?;

        Some(Self::font_key(family, closest.0, closest.1))
    }
}

impl Default for SystemFontProvider {
    fn default() -> Self {
        Self::new().expect("the bundled fonts parse")
    }
}

impl FontProvider for SystemFontProvider {
    fn get_font(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Font>> {
        // Explicitly loaded fonts first: exact match, then closest variant
        let key = Self::font_key(family, weight, italic);
        if let Some(font) = self.fonts.get(&key) {
            return Some(font.clone());
        }
        if let Some(font) = self.find_closest_match(family, weight, italic) {
            return Some(font);
        }

        // Then the installed fonts, as the canvas resolves them
        self.installed(family, weight, italic).map(|(font, _)| font)
    }

    /// The same resolution the canvas atlas uses: the requested family
    /// (loaded or installed), else the bundled face for the weight. The
    /// fallback chain only consults explicitly loaded fonts, so a family the
    /// canvas shows in the bundled face never measures as something else.
    fn get_font_with_fallback(&self, family: &str, weight: u16, italic: bool) -> Arc<Font> {
        if let Some(font) = self.get_font(family, weight, italic) {
            return font;
        }
        for fam in &self.fallback_fonts {
            let key = Self::font_key(fam, weight, italic);
            if let Some(font) = self.fonts.get(&key) {
                return font.clone();
            }
            if let Some(font) = self.find_closest_match(fam, weight, italic) {
                return font;
            }
        }
        self.bundled_for(weight).0.clone()
    }

    fn default_font(&self) -> Arc<Font> {
        self.default.clone()
    }

    fn fallback_fonts(&self) -> &[String] {
        &self.fallback_fonts
    }

    fn font_file(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Vec<u8>>> {
        // Mirror get_font_with_fallback exactly, so the embedded file is
        // always the face the layout was measured with.
        let key = Self::font_key(family, weight, italic);
        if let Some(data) = self.data.get(&key) {
            return Some(data.clone());
        }
        if let Some(close) = self.find_closest_key(family, weight, italic) {
            if let Some(data) = self.data.get(&close) {
                return Some(data.clone());
            }
        }
        if let Some((_, data)) = self.installed(family, weight, italic) {
            // A face inside a .ttc collection can't be embedded as a single
            // font file; the layout still measures it, so no other file may
            // stand in for it.
            return ttf_parser::fonts_in_collection(&data)
                .is_none()
                .then_some(data);
        }
        for fam in &self.fallback_fonts {
            let key = Self::font_key(fam, weight, italic);
            if let Some(data) = self.data.get(&key) {
                return Some(data.clone());
            }
            if let Some(close) = self.find_closest_key(fam, weight, italic) {
                if let Some(data) = self.data.get(&close) {
                    return Some(data.clone());
                }
            }
        }
        Some(self.bundled_for(weight).1.clone())
    }
}

/// Embedded font provider for fonts bundled with documents.
pub struct EmbeddedFontProvider {
    fonts: HashMap<String, Arc<Font>>,
    data: HashMap<String, Arc<Vec<u8>>>,
    fallback: Arc<dyn FontProvider>,
}

impl EmbeddedFontProvider {
    /// Create a new embedded font provider with a fallback.
    pub fn new(fallback: Arc<dyn FontProvider>) -> Self {
        Self {
            fonts: HashMap::new(),
            data: HashMap::new(),
            fallback,
        }
    }

    /// Add an embedded font.
    pub fn add_font(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        data: Vec<u8>,
    ) -> FontResult<()> {
        let font = Font::from_bytes(data.as_slice(), FontSettings::default())
            .map_err(|e| FontError::InvalidFont(e.to_string()))?;

        let key = format!("{}:{}:{}", family.to_lowercase(), weight, italic);
        self.fonts.insert(key.clone(), Arc::new(font));
        self.data.insert(key, Arc::new(data));
        Ok(())
    }
}

impl FontProvider for EmbeddedFontProvider {
    fn get_font(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Font>> {
        let key = format!("{}:{}:{}", family.to_lowercase(), weight, italic);
        self.fonts
            .get(&key)
            .cloned()
            .or_else(|| self.fallback.get_font(family, weight, italic))
    }

    fn default_font(&self) -> Arc<Font> {
        self.fallback.default_font()
    }

    fn fallback_fonts(&self) -> &[String] {
        self.fallback.fallback_fonts()
    }

    fn font_file(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Vec<u8>>> {
        let key = format!("{}:{}:{}", family.to_lowercase(), weight, italic);
        self.data
            .get(&key)
            .cloned()
            .or_else(|| self.fallback.font_file(family, weight, italic))
    }
}

/// Web font provider for WASM targets.
/// Uses browser APIs to access system fonts and load web fonts.
#[cfg(target_arch = "wasm32")]
pub struct WebFontProvider {
    /// Cached fonts loaded from the browser
    fonts: HashMap<String, Arc<Font>>,
    /// Raw font-file bytes by cache key, for export embedding
    data: HashMap<String, Arc<Vec<u8>>>,
    /// Fallback font chain
    fallback_fonts: Vec<String>,
    /// Default font (must be loaded)
    default: Option<Arc<Font>>,
    /// Raw bytes behind the default font
    default_data: Option<Arc<Vec<u8>>>,
}

#[cfg(target_arch = "wasm32")]
impl WebFontProvider {
    /// Create a new web font provider.
    ///
    /// Note: The default font must be set via `set_default_font` before use,
    /// typically by loading a font from a URL or embedded data.
    pub fn new() -> Self {
        Self {
            fonts: HashMap::new(),
            data: HashMap::new(),
            fallback_fonts: vec![
                "Arial".to_string(),
                "Helvetica".to_string(),
                "sans-serif".to_string(),
            ],
            default: None,
            default_data: None,
        }
    }

    /// Set the default font from bytes.
    pub fn set_default_font(&mut self, data: Vec<u8>) -> FontResult<()> {
        let font = Font::from_bytes(data.as_slice(), FontSettings::default())
            .map_err(|e| FontError::InvalidFont(e.to_string()))?;
        self.default = Some(Arc::new(font));
        self.default_data = Some(Arc::new(data));
        Ok(())
    }

    /// Add a font from bytes.
    pub fn add_font(
        &mut self,
        family: &str,
        weight: u16,
        italic: bool,
        data: Vec<u8>,
    ) -> FontResult<()> {
        let font = Font::from_bytes(data.as_slice(), FontSettings::default())
            .map_err(|e| FontError::InvalidFont(e.to_string()))?;

        let key = Self::font_key(family, weight, italic);
        self.fonts.insert(key.clone(), Arc::new(font));
        self.data.insert(key, Arc::new(data));
        Ok(())
    }

    /// Generate a cache key for a font.
    fn font_key(family: &str, weight: u16, italic: bool) -> String {
        format!("{}:{}:{}", family.to_lowercase(), weight, italic)
    }

    /// Load a font from a URL.
    ///
    /// TODO: Implement using web_sys and js_sys to fetch font data.
    /// This would use the Fetch API to download the font file,
    /// then parse it with fontdue.
    pub async fn load_font_from_url(
        &mut self,
        _family: &str,
        _weight: u16,
        _italic: bool,
        _url: &str,
    ) -> FontResult<()> {
        Err(FontError::Internal(
            "Web font loading not yet implemented".to_string(),
        ))
    }

    /// Query available system fonts via the browser.
    ///
    /// TODO: Implement using the Local Font Access API (where available)
    /// or fall back to testing common font families via canvas measurement.
    pub async fn query_system_fonts(&self) -> Vec<String> {
        vec![]
    }
}

#[cfg(target_arch = "wasm32")]
impl Default for WebFontProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_arch = "wasm32")]
impl FontProvider for WebFontProvider {
    fn get_font(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Font>> {
        let key = Self::font_key(family, weight, italic);
        self.fonts.get(&key).cloned()
    }

    fn default_font(&self) -> Arc<Font> {
        self.default
            .clone()
            .expect("WebFontProvider: default font not set - call set_default_font first")
    }

    fn fallback_fonts(&self) -> &[String] {
        &self.fallback_fonts
    }

    fn font_file(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<Vec<u8>>> {
        let key = Self::font_key(family, weight, italic);
        self.data
            .get(&key)
            .cloned()
            .or_else(|| self.default_data.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_font_exists_without_any_system_fonts() {
        // The bundled fonts keep exports working on a machine (or browser) with none
        let (font, data) = SystemFontProvider::bundled_face(BUNDLED_REGULAR).expect("regular");
        assert!(font.horizontal_line_metrics(12.0).is_some());
        assert!(!data.is_empty(), "the bundled font has embeddable bytes");
        let (bold, _) = SystemFontProvider::bundled_face(BUNDLED_BOLD).expect("bold");
        assert!(bold.horizontal_line_metrics(12.0).is_some());
    }

    #[test]
    fn font_file_resolves_like_the_font_lookup() {
        let mut provider = SystemFontProvider::default();

        let real = include_bytes!("../../../assets/fonts/selawk.ttf").to_vec();
        provider
            .load_font("TestFont", 700, false, real.clone())
            .expect("font loads");

        // Exact and closest-weight requests both find the loaded file
        let exact = provider.font_file("TestFont", 700, false).unwrap();
        assert_eq!(exact.as_slice(), real.as_slice());
        let close = provider.font_file("TestFont", 500, false).unwrap();
        assert_eq!(close.as_slice(), real.as_slice());
    }

    #[test]
    fn unknown_families_fall_back_to_the_bundled_face_by_weight() {
        let provider = SystemFontProvider::default();

        // The same fallback the canvas uses: Selawik, bold from 600 up
        let regular = provider.get_font_with_fallback("No Such Font 123", 400, false);
        let bold = provider.get_font_with_fallback("No Such Font 123", 700, false);
        let m_regular = regular.metrics('M', 100.0).advance_width;
        let m_bold = bold.metrics('M', 100.0).advance_width;
        assert!(
            m_bold > m_regular,
            "bold requests get the bold face ({m_bold} vs {m_regular})"
        );

        // And the embedded file is the same face the layout measured
        let file = provider.font_file("No Such Font 123", 700, false).unwrap();
        let parsed = Font::from_bytes(file.as_slice(), FontSettings::default()).unwrap();
        assert_eq!(parsed.metrics('M', 100.0).advance_width, m_bold);
    }

    #[test]
    fn kerning_comes_from_the_font_itself() {
        let provider = SystemFontProvider::default();
        let font = provider.default_font();
        // Whatever the font's kern table says is what measurement applies —
        // the same value the canvas renderer draws with.
        let expected = font
            .horizontal_kern('A', 'V', 12.0)
            .map(f64::from)
            .unwrap_or(0.0);
        assert_eq!(provider.get_kerning(&font, 'A', 'V', 12.0), expected);
        let width = provider.measure_text("AV", &font, 12.0);
        let no_kern = provider.measure_text_no_kerning("AV", &font, 12.0);
        assert!((width - (no_kern + expected)).abs() < 1e-9);
    }

    #[test]
    fn test_font_metrics() {
        let metrics = FontMetrics {
            ascent: 10.0,
            descent: 2.0,
            line_height: 14.0,
            x_height: 5.0,
            cap_height: 8.0,
            space_width: 3.0,
            underline_position: 1.0,
            underline_thickness: 0.5,
        };

        assert!((metrics.total_height() - 12.0).abs() < 0.01);
    }

    #[test]
    fn test_font_weight_from_numeric() {
        assert_eq!(FontWeight::from_numeric(100), FontWeight::Thin);
        assert_eq!(FontWeight::from_numeric(200), FontWeight::ExtraLight);
        assert_eq!(FontWeight::from_numeric(300), FontWeight::Light);
        assert_eq!(FontWeight::from_numeric(400), FontWeight::Normal);
        assert_eq!(FontWeight::from_numeric(500), FontWeight::Medium);
        assert_eq!(FontWeight::from_numeric(600), FontWeight::SemiBold);
        assert_eq!(FontWeight::from_numeric(700), FontWeight::Bold);
        assert_eq!(FontWeight::from_numeric(800), FontWeight::ExtraBold);
        assert_eq!(FontWeight::from_numeric(900), FontWeight::Black);
    }

    #[test]
    fn test_font_weight_boundaries() {
        assert_eq!(FontWeight::from_numeric(149), FontWeight::Thin);
        assert_eq!(FontWeight::from_numeric(150), FontWeight::ExtraLight);
        assert_eq!(FontWeight::from_numeric(449), FontWeight::Normal);
        assert_eq!(FontWeight::from_numeric(450), FontWeight::Medium);
    }

    #[test]
    fn test_font_weight_as_numeric() {
        assert_eq!(FontWeight::Thin.as_numeric(), 100);
        assert_eq!(FontWeight::Normal.as_numeric(), 400);
        assert_eq!(FontWeight::Bold.as_numeric(), 700);
        assert_eq!(FontWeight::Black.as_numeric(), 900);
    }

    #[test]
    fn test_default_fallback_fonts() {
        assert!(!DEFAULT_FALLBACK_FONTS.is_empty());
        assert!(DEFAULT_FALLBACK_FONTS.contains(&"Arial"));
        assert!(DEFAULT_FALLBACK_FONTS.contains(&"Helvetica"));
        assert!(DEFAULT_FALLBACK_FONTS.contains(&"sans-serif"));
    }

    #[test]
    fn test_system_provider_fallback_fonts() {
        let provider = SystemFontProvider::default();
        let fallbacks = provider.fallback_fonts();

        assert!(!fallbacks.is_empty());
        assert!(fallbacks.iter().any(|f| f == "Arial"));
    }

    #[test]
    fn test_custom_fallback_fonts() {
        let custom_fallbacks = vec!["CustomFont".to_string(), "FallbackFont".to_string()];

        let provider = SystemFontProvider::with_fallbacks(custom_fallbacks.clone())
            .expect("Failed to create provider");

        assert_eq!(provider.fallback_fonts(), custom_fallbacks.as_slice());
    }

    #[test]
    fn test_set_fallback_fonts() {
        let mut provider = SystemFontProvider::default();

        let new_fallbacks = vec!["NewFont".to_string()];
        provider.set_fallback_fonts(new_fallbacks.clone());

        assert_eq!(provider.fallback_fonts(), new_fallbacks.as_slice());
    }

    #[test]
    fn test_get_font_with_fallback_returns_default() {
        let provider = SystemFontProvider::default();

        let font = provider.get_font_with_fallback("NonExistentFont", 400, false);

        let default = provider.default_font();
        assert!(Arc::ptr_eq(&font, &default));
    }

    #[test]
    fn test_closest_weight_matching() {
        let mut provider = SystemFontProvider::default();

        let font_data = include_bytes!("../../../assets/fonts/selawk.ttf").to_vec();

        provider
            .load_font("TestFont", 400, false, font_data.clone())
            .expect("Failed to load font");
        provider
            .load_font("TestFont", 700, false, font_data.clone())
            .expect("Failed to load font");

        let font = provider.get_font("TestFont", 500, false);
        assert!(font.is_some(), "Should find closest weight match");

        let font = provider.get_font("TestFont", 600, false);
        assert!(font.is_some(), "Should find closest weight match");
    }

    #[test]
    fn test_italic_fallback() {
        let mut provider = SystemFontProvider::default();

        let font_data = include_bytes!("../../../assets/fonts/selawk.ttf").to_vec();

        provider
            .load_font("TestFont", 400, false, font_data)
            .expect("Failed to load font");

        let font = provider.get_font("TestFont", 400, true);
        assert!(
            font.is_some(),
            "Should fall back to non-italic when italic not available"
        );
    }

    #[test]
    fn test_measure_text_with_kerning() {
        let provider = SystemFontProvider::default();
        let font = provider.default_font();
        let size = 12.0;

        let with_kerning = provider.measure_text("AV", &font, size);
        let without_kerning = provider.measure_text_no_kerning("AV", &font, size);

        assert!(
            with_kerning <= without_kerning,
            "Text with kerning should be same or narrower"
        );
    }

    #[test]
    fn test_measure_empty_text() {
        let provider = SystemFontProvider::default();
        let font = provider.default_font();

        let width = provider.measure_text("", &font, 12.0);
        assert!((width - 0.0).abs() < 0.001);
    }

    #[test]
    fn test_measure_single_char() {
        let provider = SystemFontProvider::default();
        let font = provider.default_font();

        let with_kerning = provider.measure_text("A", &font, 12.0);
        let without_kerning = provider.measure_text_no_kerning("A", &font, 12.0);

        assert!((with_kerning - without_kerning).abs() < 0.001);
    }

    #[test]
    fn test_embedded_provider_uses_fallback() {
        let system_provider = Arc::new(SystemFontProvider::default());
        let embedded = EmbeddedFontProvider::new(system_provider.clone());

        let font = embedded.get_font("Arial", 400, false);
        let _ = font;
    }

    #[test]
    fn test_embedded_provider_fallback_fonts() {
        let system_provider = Arc::new(SystemFontProvider::default());
        let embedded = EmbeddedFontProvider::new(system_provider.clone());

        assert_eq!(embedded.fallback_fonts(), system_provider.fallback_fonts());
    }

    #[test]
    fn test_char_metrics() {
        let provider = SystemFontProvider::default();
        let font = provider.default_font();

        let metrics = provider.measure_char('M', &font, 12.0);

        assert!(metrics.advance > 0.0);
        assert!(metrics.width >= 0.0);
        assert!(metrics.height >= 0.0);
    }
}
