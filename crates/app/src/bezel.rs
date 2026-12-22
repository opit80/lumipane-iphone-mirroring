//! Phone window margins shared by both platforms.
use crate::{models::{self, Margin}, state::View};

/// Local patch: the window's margin around the screen. An iPhone's is its
/// body (models.rs: real proportions, so it scales with the window); an
/// iPad's is BEZEL logical px.
pub fn margin(v: &View, scale: f64) -> Margin {
    match models::device(v.screen) {
        Some(d) => Margin::for_spec(d.spec),
        None => Margin::Fixed(crate::BEZEL * scale),
    }
}

/// Bring `v.bezel` up to date with the window, picture and model.
pub fn sync_bezel(v: &mut View, scale: f64) {
    v.bezel = margin(v, scale).bezel(v.window, v.content());
}

