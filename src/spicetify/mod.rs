//! Spicetify compatibility layer (see issue #6 and `docs/spicetify.md`).
//!
//! Spicetify customizes the official client by patching its XPUI bundle:
//! themes provide `color.ini` schemes + `user.css`, extensions and custom
//! apps are JavaScript injected into the CEF renderer. A native egui host
//! has no DOM, so JavaScript surfaces cannot be honored here. What can be
//! honored — identically, from the same on-disk layout — is the
//! declarative surface: `config.ini` discovery/parsing and theme colors.

use std::{collections::HashMap, path::PathBuf};

/// One parsed `color.ini` scheme: Spicetify variable name → RGB.
pub type ColorScheme = HashMap<String, (u8, u8, u8)>;

/// The parts of `~/.config/spicetify/config.ini` the Rusfty reads.
/// Unknown keys/sections are ignored, matching the CLI's tolerance.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpicetifyConfig {
    pub current_theme: String,
    pub color_scheme: String,
    pub inject_css: bool,
    pub replace_colors: bool,
    pub spotify_path: String,
    pub extensions: Vec<String>,
    pub custom_apps: Vec<String>,
}

/// Locate the Spicetify config directory, honouring `SPICETIFY_DIR`
/// (also useful for tests/fixtures) and the platform defaults the CLI uses.
pub fn spicetify_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("SPICETIFY_DIR")
        && !dir.trim().is_empty()
    {
        return Some(PathBuf::from(dir));
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("spicetify"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return Some(PathBuf::from(xdg).join("spicetify"));
        }
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("spicetify"))
    }
}

fn parse_ini(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    sections.insert(current.clone(), HashMap::new());
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name.trim().to_string();
            sections.entry(current.clone()).or_default();
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            sections
                .entry(current.clone())
                .or_default()
                .insert(key.trim().to_string(), value.trim().to_string());
        }
    }
    sections
}

fn parse_bool(value: Option<&String>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

fn parse_list(value: Option<&String>) -> Vec<String> {
    // Spicetify encodes lists as `key =|=|=item1|item2`: the leading
    // `=|=` sentinel segments split into empty/"=" fragments, dropped here.
    match value {
        None => Vec::new(),
        Some(v) => v
            .split(['|', ','])
            .map(|item| item.trim().trim_start_matches('=').trim().to_string())
            .filter(|item| !item.is_empty())
            .collect(),
    }
}

/// Parse `config.ini` text. Section names are case-sensitive in the CLI
/// output (`[Setting]`, `[AdditionalOptions]`); lookups also try the
/// lower-cased spelling so hand-edited files still work.
pub fn parse_config(text: &str) -> SpicetifyConfig {
    let sections = parse_ini(text);
    let setting = sections
        .get("Setting")
        .or_else(|| sections.get("setting"))
        .cloned()
        .unwrap_or_default();
    let additional = sections
        .get("AdditionalOptions")
        .or_else(|| sections.get("additionaloptions"))
        .cloned()
        .unwrap_or_default();
    let get = |section: &HashMap<String, String>, key: &str| {
        section.get(key).cloned().filter(|v| !v.is_empty())
    };
    SpicetifyConfig {
        current_theme: get(&setting, "current_theme").unwrap_or_default(),
        color_scheme: get(&setting, "color_scheme").unwrap_or_default(),
        inject_css: parse_bool(setting.get("inject_css")),
        replace_colors: parse_bool(setting.get("replace_colors")),
        spotify_path: get(&setting, "spotify_path").unwrap_or_default(),
        extensions: parse_list(additional.get("extensions")),
        custom_apps: parse_list(additional.get("custom_apps")),
    }
}

/// Parse one hex color as written in Spicetify themes (`RRGGBB` or
/// `#RRGGBB`; an alpha suffix is accepted and ignored).
pub fn parse_hex_color(value: &str) -> Option<(u8, u8, u8)> {
    let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
    if hex.len() < 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Parse a theme `color.ini`, selecting `scheme` (falling back to the
/// first scheme in the file when the requested one is absent).
pub fn parse_color_ini(text: &str, scheme: &str) -> ColorScheme {
    let sections = parse_ini(text);
    let selected = sections.get(scheme).or_else(|| sections.values().next());
    let Some(entries) = selected else {
        return ColorScheme::new();
    };
    entries
        .iter()
        .filter_map(|(key, value)| parse_hex_color(value).map(|rgb| (key.clone(), rgb)))
        .collect()
}

/// Map Spicetify theme variables onto egui visuals. Only the variables
/// with a native egui equivalent are applied; the rest stays documented
/// in the scheme for other hosts.
pub fn apply_theme(visuals: &egui::Visuals, scheme: &ColorScheme) -> egui::Visuals {
    let mut visuals = visuals.clone();
    let color = |name: &str| {
        scheme
            .get(name)
            .map(|&(r, g, b)| egui::Color32::from_rgb(r, g, b))
    };
    if let Some(c) = color("main") {
        visuals.panel_fill = c;
        visuals.extreme_bg_color = c;
    }
    if let Some(c) = color("text") {
        visuals.override_text_color = Some(c);
    }
    if let Some(c) = color("subtext") {
        visuals.weak_text_color = Some(c);
    }
    if let Some(c) = color("sidebar") {
        visuals.faint_bg_color = c;
    }
    if let Some(c) = color("button") {
        visuals.selection.bg_fill = c;
    }
    if let Some(c) = color("button-active") {
        visuals.selection.stroke.color = c;
    }
    if let Some(c) = color("card") {
        visuals.code_bg_color = c;
    }
    if let Some(c) = color("shadow") {
        visuals.window_shadow.color = c;
    }
    if let Some(c) = color("notification-error") {
        visuals.error_fg_color = c;
    }
    visuals
}

/// What an existing Spicetify install contains, as seen by a native host.
/// JavaScript extensions/custom apps are inventoried, never executed:
/// there is no DOM/CEF here to run them against (see issue #6).
#[derive(Debug, Default, PartialEq)]
pub struct Inventory {
    pub themes: Vec<String>,
    pub extensions: Vec<String>,
    pub custom_apps: Vec<String>,
}

pub fn inventory(dir: &std::path::Path) -> Inventory {
    fn names(path: &std::path::Path, extension: Option<&str>) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(path) else {
            return Vec::new();
        };
        let mut out: Vec<String> = entries
            .flatten()
            .filter(|entry| {
                let entry_path = entry.path();
                match extension {
                    Some(ext) => entry_path.extension().is_some_and(|e| e == ext),
                    None => entry_path.is_dir(),
                }
            })
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        out.sort();
        out
    }
    Inventory {
        themes: names(&dir.join("Themes"), None),
        extensions: names(&dir.join("Extensions"), Some("js")),
        custom_apps: names(&dir.join("CustomApps"), None),
    }
}

/// Load config + active theme from `dir` if present and `replace_colors`
/// is on. Returns `None` when there is nothing to apply — absence of a
/// Spicetify install is a normal state, never an error.
pub fn load_theme(dir: &std::path::Path) -> Option<(SpicetifyConfig, ColorScheme)> {
    let config_text = std::fs::read_to_string(dir.join("config.ini")).ok()?;
    let config = parse_config(&config_text);
    if !config.replace_colors || config.current_theme.is_empty() {
        return Some((config, ColorScheme::new()));
    }
    let theme_path = dir
        .join("Themes")
        .join(&config.current_theme)
        .join("color.ini");
    let scheme = std::fs::read_to_string(theme_path)
        .map(|text| parse_color_ini(&text, &config.color_scheme))
        .unwrap_or_default();
    Some((config, scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "\
[Setting]\n\
spotify_path = /opt/spotify\n\
current_theme = Sleek\n\
color_scheme = base\n\
inject_css = 1\n\
replace_colors = 1\n\
overwrite_assets = 0\n\
\n\
[AdditionalOptions]\n\
extensions =|=|=playlist-queue.js|powerbar.js\n\
custom_apps =|=|=lyrics-plus\n";

    const COLORS: &str = "\
[base]\n\
text = FFFFFF\n\
subtext = #b3b3b3\n\
main = 121212\n\
sidebar = 000000\n\
button = 1ED760\n\
broken = zzzzzz\n\
\n\
[light]\n\
text = 000000\n\
main = FFFFFF\n";

    #[test]
    fn parses_config_ini() {
        let config = parse_config(CONFIG);
        assert_eq!(config.current_theme, "Sleek");
        assert_eq!(config.color_scheme, "base");
        assert!(config.inject_css && config.replace_colors);
        assert_eq!(config.spotify_path, "/opt/spotify");
        assert_eq!(
            config.extensions,
            vec!["playlist-queue.js".to_string(), "powerbar.js".to_string()]
        );
        assert_eq!(config.custom_apps, vec!["lyrics-plus".to_string()]);
    }

    #[test]
    fn parses_color_ini_scheme_and_skips_garbage() {
        let scheme = parse_color_ini(COLORS, "base");
        assert_eq!(scheme.get("text"), Some(&(255, 255, 255)));
        assert_eq!(scheme.get("subtext"), Some(&(179, 179, 179)));
        assert_eq!(scheme.get("button"), Some(&(30, 215, 96)));
        assert!(!scheme.contains_key("broken"));
        let light = parse_color_ini(COLORS, "light");
        assert_eq!(light.get("main"), Some(&(255, 255, 255)));
        assert_eq!(parse_hex_color("1ed760ff"), Some((30, 215, 96)));
        assert_eq!(parse_hex_color("#xyz"), None);
    }

    #[test]
    fn applies_theme_to_visuals() {
        let scheme = parse_color_ini(COLORS, "base");
        let visuals = apply_theme(&egui::Visuals::dark(), &scheme);
        assert_eq!(visuals.panel_fill, egui::Color32::from_rgb(18, 18, 18));
        assert_eq!(
            visuals.selection.bg_fill,
            egui::Color32::from_rgb(30, 215, 96)
        );
        assert_eq!(
            visuals.override_text_color,
            Some(egui::Color32::from_rgb(255, 255, 255))
        );
    }

    #[test]
    fn inventories_install_layout_and_loads_theme() {
        let dir =
            std::env::temp_dir().join(format!("rusfty-spicetify-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Themes/Sleek")).unwrap();
        std::fs::create_dir_all(dir.join("Extensions")).unwrap();
        std::fs::create_dir_all(dir.join("CustomApps/lyrics-plus")).unwrap();
        std::fs::write(dir.join("Extensions/powerbar.js"), "// sintético").unwrap();
        std::fs::write(dir.join("config.ini"), CONFIG).unwrap();
        std::fs::write(dir.join("Themes/Sleek/color.ini"), COLORS).unwrap();

        let inventory = inventory(&dir);
        assert_eq!(inventory.themes, vec!["Sleek".to_string()]);
        assert_eq!(inventory.extensions, vec!["powerbar.js".to_string()]);
        assert_eq!(inventory.custom_apps, vec!["lyrics-plus".to_string()]);

        let (config, scheme) = load_theme(&dir).expect("theme loads");
        assert_eq!(config.current_theme, "Sleek");
        assert_eq!(scheme.get("main"), Some(&(18, 18, 18)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
