// This crate was essentially pulled out verbatim from main `zed` crate to avoid having to run RustEmbed macro whenever zed has to be rebuilt. It saves a second or two on an incremental build.

use anyhow::Context as _;
use gpui::{App, AssetSource, Result, SharedString};

// Release builds embed the assets; dev builds read them from the checkout at
// runtime so edits show up on the next launch without a rebuild and no
// build-time path is baked in (which corgi's sandbox rejects). See
// `util::fs_embed!`.
util::fs_embed! {
    pub struct Assets,
    crate_relative = "../../assets",
    root_relative = "assets",
    include = [
        "fonts/**/*",
        "icons/**/*",
        "icon_themes/**/*",
        "images/**/*",
        "sounds/**/*",
        "themes/**/*",
        "*.md",
    ],
    exclude = ["themes/src/*", "*.DS_Store"],
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        Self::get(path)
            .map(|f| Some(f.data))
            .with_context(|| format!("loading asset at path {path:?}"))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Self::iter()
            .filter_map(|p| {
                if p.starts_with(path) {
                    Some(p.into())
                } else {
                    None
                }
            })
            .collect())
    }
}

impl Assets {
    /// Populate the [`TextSystem`] of the given [`AppContext`] with all `.ttf` fonts in the `fonts` directory.
    pub fn load_fonts(&self, cx: &App) -> anyhow::Result<()> {
        let font_paths = self.list("fonts")?;
        let mut embedded_fonts = Vec::new();
        for font_path in font_paths {
            if font_path.ends_with(".ttf") {
                let font_bytes = cx
                    .asset_source()
                    .load(&font_path)?
                    .expect("Assets should never return None");
                embedded_fonts.push(font_bytes);
            }
        }

        cx.text_system().add_fonts(embedded_fonts)
    }

    pub fn load_test_fonts(&self, cx: &App) {
        cx.text_system()
            .add_fonts(vec![
                self.load("fonts/jetbrains-mono/JetBrainsMono-Regular.ttf")
                    .unwrap()
                    .unwrap(),
            ])
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The family name (name table, ID 1, Windows Unicode) a font registers under.
    fn family_name(font: &[u8]) -> Option<String> {
        let read_u16 = |at: usize| -> Option<u16> {
            Some(u16::from_be_bytes([*font.get(at)?, *font.get(at + 1)?]))
        };
        let read_u32 = |at: usize| -> Option<u32> {
            Some(u32::from_be_bytes([
                *font.get(at)?,
                *font.get(at + 1)?,
                *font.get(at + 2)?,
                *font.get(at + 3)?,
            ]))
        };
        let tables = usize::from(read_u16(4)?);
        let name_table = (0..tables).find_map(|index| {
            let record = 12 + 16 * index;
            (font.get(record..record + 4)? == b"name").then(|| read_u32(record + 8))?
        })? as usize;
        let count = usize::from(read_u16(name_table + 2)?);
        let strings = name_table + usize::from(read_u16(name_table + 4)?);
        (0..count).find_map(|index| {
            let record = name_table + 6 + 12 * index;
            let (platform, encoding, name_id) =
                (read_u16(record)?, read_u16(record + 2)?, read_u16(record + 6)?);
            // Windows platform, Unicode BMP or full repertoire: both are UTF-16BE.
            if platform != 3 || !matches!(encoding, 1 | 10) || name_id != 1 {
                return None;
            }
            let length = usize::from(read_u16(record + 8)?);
            let start = strings.checked_add(usize::from(read_u16(record + 10)?))?;
            let units: Vec<u16> = font
                .get(start..start.checked_add(length)?)?
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect();
            String::from_utf16(&units).ok()
        })
    }

    /// `load_fonts` registers every bundled `.ttf` under its family name, and the text system
    /// silently falls back when a family is missing, so the default font names must match a
    /// bundled family exactly.
    #[test]
    fn default_font_families_are_bundled() -> anyhow::Result<()> {
        let families: Vec<String> = Assets
            .list("fonts")?
            .iter()
            .filter(|path| path.ends_with(".ttf"))
            .map(|path| {
                let font = Assets.load(path)?.context("font listed but not loadable")?;
                family_name(&font).with_context(|| format!("{path} has no family name"))
            })
            .collect::<anyhow::Result<_>>()?;
        for family in ["Geist", "Geist Mono", "Instrument Serif"] {
            assert!(
                families.iter().any(|bundled| bundled == family),
                "{family} is not bundled; found {families:?}"
            );
        }
        Ok(())
    }
}
