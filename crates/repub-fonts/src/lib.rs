//! # Repub Fonts
//!
//! Font loading, metrics, measurement and the installed-font registry for the
//! Repub desktop publishing system.
//!
//! This is a low-level layer that knows nothing about the document model. It
//! provides:
//!
//! - [`FontProvider`] — a trait abstracting font lookup and measurement, with
//!   the [`SystemFontProvider`] and [`EmbeddedFontProvider`] implementations.
//!   Resolution matches the canvas renderer: the requested family among the
//!   installed fonts, else the bundled Selawik faces; kerning comes from the
//!   font's own kern table.
//! - [`FontMetrics`] / [`CharMetrics`] — font and glyph metrics computed from
//!   a [`fontdue::Font`].
//! - [`registry`] — a scanner for the installed system fonts (ttf-parser).

#![warn(missing_docs)]

pub mod error;
pub mod provider;
pub mod registry;

pub use error::{FontError, FontResult};
// The parsed font type the whole FontProvider API speaks in
pub use fontdue::Font;
pub use provider::{
    CharMetrics, EmbeddedFontProvider, FontMetrics, FontProvider, FontWeight, LoadedFont,
    SystemFontProvider, DEFAULT_FALLBACK_FONTS,
};

#[cfg(target_arch = "wasm32")]
pub use provider::WebFontProvider;
