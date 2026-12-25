use anyhow::Result;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SvelaConfig {
    #[serde(default)]
    pub window: WindowConfig,
    #[serde(default)]
    pub theme: ThemeConfig,
    #[serde(default)]
    pub font: FontConfig,
    #[serde(default)]
    pub sv_panel: SvPanelConfig,
    #[serde(default)]
    pub kitty: KittyConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    pub show_titlebar: bool,
    pub title: String,
    pub opacity: f32,
    pub blur_radius: u32,
    pub padding: u32,
    pub border_radius: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub preset: ThemePreset,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ThemePreset {
    TokyoNight,
    CatppuccinMocha,
    GruvboxDark,
    Nord,
    Kanagawa,
    PaperLight,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FontConfig {
    pub family: String,
    pub size: f32,
    pub line_height: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SvPanelConfig {
    pub default_width_pct: f32,
    pub dim_backdrop: bool,
    pub dismiss_on_esc: bool,
    pub word_wrap: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KittyConfig {
    pub direct_transmission: bool,
    pub max_inline_height_px: u32,
    pub chunk_size: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg: [u8; 3],
    pub fg: [u8; 3],
    pub muted: [u8; 3],
    pub accent: [u8; 3],
    pub cursor: [u8; 3],
    pub panel_bg: [u8; 3],
    pub border: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

impl ThemePreset {
    pub fn palette(self) -> ThemePalette {
        match self {
            Self::TokyoNight => ThemePalette {
                bg: [26, 27, 38],
                fg: [192, 202, 245],
                muted: [107, 115, 148],
                accent: [122, 162, 247],
                cursor: [192, 202, 245],
                panel_bg: [22, 22, 30],
                border: [56, 62, 88],
                ansi: [
                    [65, 72, 104], [247, 118, 142], [158, 206, 106], [224, 175, 104],
                    [122, 162, 247], [187, 154, 247], [125, 207, 255], [192, 202, 245],
                    [86, 95, 137], [247, 118, 142], [158, 206, 106], [224, 175, 104],
                    [122, 162, 247], [187, 154, 247], [125, 207, 255], [220, 228, 255],
                ],
            },
            Self::CatppuccinMocha => ThemePalette {
                bg: [30, 30, 46],
                fg: [205, 214, 244],
                muted: [127, 132, 156],
                accent: [137, 180, 250],
                cursor: [245, 224, 220],
                panel_bg: [24, 24, 37],
                border: [69, 71, 90],
                ansi: [
                    [69, 71, 90], [243, 139, 168], [166, 227, 161], [249, 226, 175],
                    [137, 180, 250], [203, 166, 247], [148, 226, 213], [205, 214, 244],
                    [88, 91, 112], [243, 139, 168], [166, 227, 161], [249, 226, 175],
                    [137, 180, 250], [203, 166, 247], [148, 226, 213], [235, 240, 255],
                ],
            },
            Self::GruvboxDark => ThemePalette {
                bg: [40, 40, 40],
                fg: [235, 219, 178],
                muted: [146, 131, 116],
                accent: [254, 128, 25],
                cursor: [235, 219, 178],
                panel_bg: [29, 32, 33],
                border: [80, 73, 69],
                ansi: [
                    [80, 73, 69], [251, 73, 52], [184, 187, 38], [250, 189, 47],
                    [131, 165, 152], [211, 134, 155], [142, 192, 124], [235, 219, 178],
                    [124, 111, 100], [251, 73, 52], [184, 187, 38], [250, 189, 47],
                    [131, 165, 152], [211, 134, 155], [142, 192, 124], [251, 241, 199],
                ],
            },
            Self::Nord => ThemePalette {
                bg: [46, 52, 64],
                fg: [236, 239, 244],
                muted: [129, 144, 165],
                accent: [136, 192, 208],
                cursor: [216, 222, 233],
                panel_bg: [36, 41, 51],
                border: [76, 86, 106],
                ansi: [
                    [76, 86, 106], [191, 97, 106], [163, 190, 140], [235, 203, 139],
                    [129, 161, 193], [180, 142, 173], [136, 192, 208], [236, 239, 244],
                    [94, 107, 130], [191, 97, 106], [163, 190, 140], [235, 203, 139],
                    [129, 161, 193], [180, 142, 173], [143, 188, 187], [248, 250, 252],
                ],
            },
            Self::Kanagawa => ThemePalette {
                bg: [31, 31, 40],
                fg: [220, 215, 186],
                muted: [114, 113, 105],
                accent: [126, 156, 216],
                cursor: [200, 192, 147],
                panel_bg: [22, 22, 29],
                border: [62, 62, 82],
                ansi: [
                    [84, 84, 109], [232, 36, 36], [152, 187, 108], [230, 195, 132],
                    [126, 156, 216], [149, 127, 184], [122, 168, 159], [220, 215, 186],
                    [114, 113, 105], [255, 93, 98], [152, 187, 108], [230, 195, 132],
                    [126, 156, 216], [149, 127, 184], [122, 168, 159], [242, 238, 212],
                ],
            },
            Self::PaperLight => ThemePalette {
                bg: [247, 246, 242],
                fg: [28, 30, 38],
                muted: [100, 106, 120],
                accent: [29, 78, 216],
                cursor: [28, 30, 38],
                panel_bg: [239, 236, 230],
                border: [205, 201, 192],
                ansi: [
                    [58, 63, 75], [200, 40, 41], [46, 125, 50], [180, 83, 9],
                    [29, 78, 216], [124, 58, 237], [14, 116, 144], [28, 30, 38],
                    [100, 106, 120], [200, 40, 41], [46, 125, 50], [180, 83, 9],
                    [29, 78, 216], [124, 58, 237], [14, 116, 144], [12, 14, 18],
                ],
            },
        }
    }
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            show_titlebar: true,
            title: "svela — zsh".into(),
            opacity: 0.84,
            blur_radius: 16,
            padding: 16,
            border_radius: 10,
        }
    }
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self { preset: ThemePreset::TokyoNight }
    }
}

impl Default for FontConfig {
    fn default() -> Self {
        Self { family: "JetBrains Mono".into(), size: 13.5, line_height: 1.55 }
    }
}

impl Default for SvPanelConfig {
    fn default() -> Self {
        Self {
            default_width_pct: 48.0,
            dim_backdrop: true,
            dismiss_on_esc: true,
            word_wrap: false,
        }
    }
}

impl Default for KittyConfig {
    fn default() -> Self {
        Self { direct_transmission: true, max_inline_height_px: 260, chunk_size: 4096 }
    }
}

const DEFAULT_CONFIG_TOML: &str = include_str!("../config/svela.toml");

impl SvelaConfig {
    pub fn config_path() -> Option<PathBuf> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed).join("svela").join("config.toml"));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return Some(
                    PathBuf::from(trimmed)
                        .join(".config")
                        .join("svela")
                        .join("config.toml"),
                );
            }
        }
        ProjectDirs::from("io", "svela", "svela")
            .map(|dirs| dirs.config_dir().join("config.toml"))
    }

    pub fn load_or_default() -> Result<Self> {
        if let Some(path) = Self::config_path() {
            if path.exists() {
                let raw = fs::read_to_string(&path)?;
                let parsed: SvelaConfig = toml::from_str(&raw)?;
                return Ok(parsed);
            }
            // Auto-create ~/.config/svela/config.toml on first launch (including PKGBUILD installs)
            if let Some(parent) = path.parent() {
                if let Err(err) = fs::create_dir_all(parent) {
                    eprintln!("svela: could not create config dir {}: {err}", parent.display());
                } else if let Err(err) = fs::write(&path, DEFAULT_CONFIG_TOML) {
                    eprintln!("svela: could not write default config {}: {err}", path.display());
                }
            }
        }
        Ok(toml::from_str(DEFAULT_CONFIG_TOML).unwrap_or_default())
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn embedded_default_config_parses() {
        let parsed: SvelaConfig =
            toml::from_str(DEFAULT_CONFIG_TOML).expect("embedded config/svela.toml must parse");
        assert!(parsed.font.size > 0.0);
    }

    #[test]
    fn partial_config_uses_field_defaults() {
        let partial = r#"
[window]
opacity = 0.92

[font]
size = 15.0
"#;
        let parsed: SvelaConfig = toml::from_str(partial).expect("partial config must parse");
        assert!((parsed.window.opacity - 0.92).abs() < 1e-5);
        assert!(parsed.window.show_titlebar);
        assert_eq!(parsed.window.border_radius, 10);
        assert_eq!(parsed.window.blur_radius, 16);
        assert!((parsed.font.size - 15.0).abs() < 1e-5);
        assert_eq!(parsed.font.family, "JetBrains Mono");
        assert!(parsed.kitty.direct_transmission);
        assert_eq!(parsed.kitty.chunk_size, 4096);
    }
}
