use std::sync::Arc;

use gpui::Transformation;
use gpui::{App, IntoElement, Rems, RenderOnce, Size, Styled, Window, svg};
use serde::{Deserialize, Serialize};
use strum::{EnumIter, EnumString, IntoStaticStr};

use crate::prelude::*;
use crate::traits::transformable::Transformable;

#[derive(
    Debug, PartialEq, Eq, Copy, Clone, EnumIter, EnumString, IntoStaticStr, Serialize, Deserialize,
)]
#[strum(serialize_all = "snake_case")]
pub enum VectorName {
    MoonLogo,
    MoonLogoLockup,
    MoonWordmark,
    MoonLogoMono,
    MoonPhases,
}

impl VectorName {
    /// Returns the path to this vector image.
    pub fn path(&self) -> Arc<str> {
        let file_stem: &'static str = self.into();
        format!("images/{file_stem}.svg").into()
    }
}

/// A vector image, such as an SVG.
///
/// A [`Vector`] is different from an [`crate::Icon`] in that it is intended
/// to be displayed at a specific size, or series of sizes, rather
/// than conforming to the standard size of an icon.
#[derive(IntoElement, RegisterComponent)]
pub struct Vector {
    path: Arc<str>,
    color: Color,
    size: Size<Rems>,
    transformation: Transformation,
}

impl Vector {
    /// Creates a new [`Vector`] image with the given [`VectorName`] and size.
    pub fn new(vector: VectorName, width: Rems, height: Rems) -> Self {
        Self {
            path: vector.path(),
            color: Color::default(),
            size: Size { width, height },
            transformation: Transformation::default(),
        }
    }

    /// Creates a new [`Vector`] image where the width and height are the same.
    pub fn square(vector: VectorName, size: Rems) -> Self {
        Self::new(vector, size, size)
    }

    /// Sets the vector color.
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    /// Sets the vector size.
    pub fn size(mut self, size: impl Into<Size<Rems>>) -> Self {
        let size = size.into();
        self.size = size;
        self
    }
}

impl Transformable for Vector {
    fn transform(mut self, transformation: Transformation) -> Self {
        self.transformation = transformation;
        self
    }
}

impl RenderOnce for Vector {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let width = self.size.width;
        let height = self.size.height;

        svg()
            // By default, prevent the SVG from stretching
            // to fill its container.
            .flex_none()
            .w(width)
            .h(height)
            .path(self.path)
            .text_color(self.color.color(cx))
            .with_transformation(self.transformation)
    }
}

impl Component for Vector {
    fn scope() -> ComponentScope {
        ComponentScope::Images
    }

    fn name() -> &'static str {
        "Vector"
    }

    fn description() -> &'static str {
        "A vector image component that can be displayed at specific sizes."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        let size = rems_from_px(60_f32);

        v_flex()
            .gap_6()
            .children(vec![
                example_group_with_title(
                    "Basic Usage",
                    vec![
                        single_example(
                            "Default",
                            Vector::square(VectorName::MoonLogo, size).into_any_element(),
                        ),
                        single_example(
                            "Custom Size",
                            h_flex()
                                .h(rems_from_px(120_f32))
                                .justify_center()
                                .child(Vector::new(
                                    VectorName::MoonLogo,
                                    rems_from_px(120_f32),
                                    rems_from_px(200_f32),
                                ))
                                .into_any_element(),
                        ),
                    ],
                ),
                example_group_with_title(
                    "Colored",
                    vec![
                        single_example(
                            "Accent Color",
                            Vector::square(VectorName::MoonLogo, size)
                                .color(Color::Accent)
                                .into_any_element(),
                        ),
                        single_example(
                            "Error Color",
                            Vector::square(VectorName::MoonLogo, size)
                                .color(Color::Error)
                                .into_any_element(),
                        ),
                    ],
                ),
            ])
            .into_any_element()
    }
}

/// Which theme-specific artwork [`MoonMark`] draws.
#[derive(Debug, PartialEq, Eq, Copy, Clone, EnumIter)]
pub enum MoonMarkVariant {
    /// Light crescent for dark themes (Nocturne).
    Nocturne,
    /// Dark ink crescent for light themes (Daymoon).
    Daymoon,
    /// Outlined crescent for high-contrast themes (Eclipse).
    Eclipse,
}

impl MoonMarkVariant {
    pub fn for_theme(cx: &App) -> Self {
        let theme = cx.theme();
        if theme.moon_tokens().high_contrast {
            Self::Eclipse
        } else if theme.appearance.is_light() {
            Self::Daymoon
        } else {
            Self::Nocturne
        }
    }

    pub fn small_path(self) -> &'static str {
        match self {
            Self::Nocturne => "images/moon_mark_small_nocturne.svg",
            Self::Daymoon => "images/moon_mark_small_daymoon.svg",
            Self::Eclipse => "images/moon_mark_small_eclipse.svg",
        }
    }
}

/// The Moon mark drawn at 32px or below (title bar, empty panes, toasts).
///
/// Use this instead of the PNG app icon anywhere in the UI (07 §17.3).
/// The artwork follows the active theme unless a variant is set.
#[derive(IntoElement)]
pub struct MoonMark {
    size: Pixels,
    variant: Option<MoonMarkVariant>,
}

impl MoonMark {
    pub const SMALL_SIZE: Pixels = px(16.);
    pub const MAX_SMALL_SIZE: Pixels = px(32.);

    /// The 16px mark used in the title bar.
    pub fn small() -> Self {
        Self {
            size: Self::SMALL_SIZE,
            variant: None,
        }
    }

    /// Sets the rendered size, capped at 32px where the small artwork stops being legible.
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size.min(Self::MAX_SMALL_SIZE);
        self
    }

    pub fn variant(mut self, variant: MoonMarkVariant) -> Self {
        self.variant = Some(variant);
        self
    }
}

impl RenderOnce for MoonMark {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let variant = self
            .variant
            .unwrap_or_else(|| MoonMarkVariant::for_theme(cx));
        gpui::img(variant.small_path()).size(self.size).flex_none()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use strum::IntoEnumIterator as _;

    use super::*;

    #[test]
    fn vector_path() {
        assert_eq!(VectorName::MoonLogo.path().as_ref(), "images/moon_logo.svg");
        assert_eq!(
            VectorName::MoonLogoLockup.path().as_ref(),
            "images/moon_logo_lockup.svg"
        );
        assert_eq!(
            VectorName::MoonWordmark.path().as_ref(),
            "images/moon_wordmark.svg"
        );
        assert_eq!(
            VectorName::MoonLogoMono.path().as_ref(),
            "images/moon_logo_mono.svg"
        );
        assert_eq!(
            VectorName::MoonPhases.path().as_ref(),
            "images/moon_phases.svg"
        );
    }

    #[test]
    fn all_vector_assets_exist() {
        let asset_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for vector in VectorName::iter() {
            let path = asset_path.join(&*vector.path());
            assert!(
                path.exists(),
                "Vector {vector:?} does not exist at {path:?}"
            );
        }
    }

    #[test]
    fn all_moon_mark_assets_exist() {
        let asset_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        for variant in MoonMarkVariant::iter() {
            let path = asset_path.join(variant.small_path());
            assert!(
                path.exists(),
                "MoonMark {variant:?} does not exist at {path:?}"
            );
        }
    }

    #[test]
    fn moon_mark_size_is_capped_at_small_range() {
        assert_eq!(MoonMark::small().size, px(16.));
        assert_eq!(MoonMark::small().size(px(22.)).size, px(22.));
        assert_eq!(MoonMark::small().size(px(64.)).size, px(32.));
    }
}
