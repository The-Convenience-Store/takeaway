//! The art slots on Takeaway's welcome, empty and About screens. The owner chooses the art. Until
//! a slot holds a bundled file, its screen shows no art and keeps its flat layout. Art is always
//! bundled at the size it is shown (never loaded from the web), with its metadata stripped, and
//! credited in About and THIRD_PARTY_NOTICES.md. Screens where people read or work stay flat.

use gpui::{Img, ObjectFit, Styled, StyledImage, img};

pub struct Art {
    /// An asset path registered in `product::assets`.
    pub path: &'static str,
    pub credit: &'static str,
}

/// Welcome and every onboarding step, including sign-in: a full-height panel on the left.
pub static ONBOARDING: Option<Art> = None;
/// The launcher when no note is open: a band across the top of the main area.
pub static EMPTY: Option<Art> = None;
/// The About window: a band across the top.
pub static ABOUT: Option<Art> = None;

pub fn credits() -> impl Iterator<Item = &'static str> {
    [&ONBOARDING, &EMPTY, &ABOUT]
        .into_iter()
        .flatten()
        .map(|art| art.credit)
}

/// A painting that fills its panel and crops to fit, with nothing laid over it.
pub fn panel(art: &Art) -> Img {
    img(art.path).size_full().object_fit(ObjectFit::Cover)
}
