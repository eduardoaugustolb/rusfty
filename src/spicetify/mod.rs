//! Spicetify compatibility layer (see issue #6 and `docs/spicetify.md`).
//!
//! Spicetify customizes the official client by patching its XPUI bundle:
//! themes provide `color.ini` schemes + `user.css`, extensions and custom
//! apps are JavaScript injected into the CEF renderer. A native egui host
//! has no DOM, so JavaScript surfaces cannot be honored here. What can be
//! honored — identically, from the same on-disk layout — is the
//! declarative surface: `config.ini` discovery/parsing and theme colors.

use std::{collections::HashMap, path::PathBuf};

pub mod extensions;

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

/// Parse one CSS color value from a theme variable declaration:
/// `#rgb`, `#rrggbb` (alpha suffix ignored), or `rgb(r, g, b)` /
/// `rgba(r, g, b, a)`. A trailing `!important` is accepted.
fn parse_css_color(value: &str) -> Option<(u8, u8, u8)> {
    let value = value
        .trim()
        .strip_suffix("!important")
        .unwrap_or(value.trim())
        .trim();
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            // Expand each nibble: #abc -> aa, bb, cc.
            let expanded: Option<Vec<u8>> = (0..3)
                .map(|i| {
                    let digit = u8::from_str_radix(&hex[i..i + 1], 16).ok()?;
                    Some(digit * 17)
                })
                .collect();
            return expanded
                .and_then(|v| v.try_into().ok())
                .map(|v: [u8; 3]| (v[0], v[1], v[2]));
        }
        return parse_hex_color(value);
    }
    let inner = value
        .strip_prefix("rgba(")
        .or_else(|| value.strip_prefix("rgb("))
        .and_then(|rest| rest.strip_suffix(')'))?;
    let mut parts = inner.split(',');
    let r: u8 = parts.next()?.trim().parse().ok()?;
    let g: u8 = parts.next()?.trim().parse().ok()?;
    let b: u8 = parts.next()?.trim().parse().ok()?;
    Some((r, g, b))
}

fn strip_css_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = '\0';
            for next in chars.by_ref() {
                if prev == '*' && next == '/' {
                    break;
                }
                prev = next;
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Extract `--spice-*` variable colors from a theme `user.css`.
///
/// Spicetify themes declare their palette as CSS custom properties
/// (`--spice-text: #ffffff;`), often alongside the `--spice-rgb-text:
/// 255, 255, 255` triplet form used inside `rgba(var(--spice-rgb-text),
/// .5)`. Both forms are returned under the bare variable name; a direct
/// color declaration wins over the triplet for the same name. Rules
/// that merely *use* the variables contribute nothing (no DOM here).
pub fn parse_user_css_vars(text: &str) -> ColorScheme {
    let text = strip_css_comments(text);
    let mut declarations: Vec<(String, String)> = Vec::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("--spice-") {
        let after = &rest[start + "--spice-".len()..];
        let name_end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(after.len());
        let name = &after[..name_end];
        let tail = after[name_end..].trim_start();
        if let Some(value_and_rest) = tail.strip_prefix(':') {
            let value_end = value_and_rest
                .find([';', '}'])
                .unwrap_or(value_and_rest.len());
            declarations.push((
                name.to_string(),
                value_and_rest[..value_end].trim().to_string(),
            ));
            rest = &value_and_rest[value_end..];
        } else {
            rest = after;
        }
    }

    let mut scheme = ColorScheme::new();
    // Direct colors first, so rgb-triplets only fill gaps.
    for (name, value) in &declarations {
        if let Some(base) = name.strip_prefix("rgb-") {
            let _ = base;
            continue;
        }
        if let Some(rgb) = parse_css_color(value) {
            scheme.insert(name.clone(), rgb);
        }
    }
    for (name, value) in &declarations {
        let Some(base) = name.strip_prefix("rgb-") else {
            continue;
        };
        if scheme.contains_key(base) {
            continue;
        }
        let parts: Vec<u8> = value
            .split(',')
            .filter_map(|part| part.trim().parse().ok())
            .collect();
        if parts.len() == 3 {
            scheme.insert(base.to_string(), (parts[0], parts[1], parts[2]));
        }
    }
    scheme
}

/// Merge `overlay` over `base` (overlay wins per variable). Used so
/// `user.css` declarations override the `color.ini` scheme, matching
/// the order Spicetify injects them (theme CSS last).
pub fn merge_schemes(mut base: ColorScheme, overlay: &ColorScheme) -> ColorScheme {
    for (key, value) in overlay {
        base.insert(key.clone(), *value);
    }
    base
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

/// Pure diagnostic derived from `config.ini` + the on-disk inventory:
/// what theme is configured, which JavaScript surfaces were detected
/// (never executed — there is no DOM/CEF host here), and which entries
/// listed in `config.ini` are missing on disk. No I/O: the caller owns
/// discovery (`load_theme`/`inventory`) and presentation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diagnostics {
    pub has_config: bool,
    pub theme: Option<String>,
    pub color_scheme: String,
    pub replace_colors: bool,
    pub inject_css: bool,
    pub themes_on_disk: Vec<String>,
    pub extensions_on_disk: Vec<String>,
    pub custom_apps_on_disk: Vec<String>,
    pub configured_extensions_missing: Vec<String>,
    pub configured_custom_apps_missing: Vec<String>,
}

impl Diagnostics {
    pub fn extension_count(&self) -> usize {
        self.extensions_on_disk.len()
    }

    pub fn custom_app_count(&self) -> usize {
        self.custom_apps_on_disk.len()
    }

    pub fn missing_count(&self) -> usize {
        self.configured_extensions_missing.len() + self.configured_custom_apps_missing.len()
    }

    /// Lines ready for the sidebar. JS surfaces are always labelled
    /// detected-but-not-run — never silent, never pretending support.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match &self.theme {
            Some(theme) if !self.color_scheme.is_empty() => {
                lines.push(format!("Tema Spicetify: {theme} ({})", self.color_scheme));
            }
            Some(theme) => lines.push(format!("Tema Spicetify: {theme}")),
            None => lines.push("Tema Spicetify: nenhum tema ativo".to_string()),
        }
        if self.has_config {
            let state = |on: bool| if on { "ligado" } else { "desligado" };
            lines.push(format!(
                "replace_colors: {} · inject_css: {}",
                state(self.replace_colors),
                state(self.inject_css)
            ));
        }
        lines.push(format!(
            "Extensões JS: {} detectada(s) — JS não executado (hospedeiro nativo)",
            self.extension_count()
        ));
        lines.push(format!(
            "Custom apps JS: {} detectado(s) — JS não executado (hospedeiro nativo)",
            self.custom_app_count()
        ));
        for name in &self.configured_extensions_missing {
            lines.push(format!("Extensão configurada ausente: {name}"));
        }
        for name in &self.configured_custom_apps_missing {
            lines.push(format!("Custom app configurado ausente: {name}"));
        }
        lines
    }
}

fn on_disk_name(value: &str) -> String {
    // Config entries are normally bare names (`powerbar.js`,
    // `lyrics-plus`); tolerate a path prefix / trailing slash and a
    // missing `.js` suffix when comparing against the inventory.
    let trimmed = value.trim();
    let base = std::path::Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(trimmed);
    base.strip_suffix(".js").unwrap_or(base).to_string()
}

fn configured_missing(configured: &[String], on_disk: &[String]) -> Vec<String> {
    let on_disk: Vec<String> = on_disk.iter().map(|name| on_disk_name(name)).collect();
    let mut missing: Vec<String> = Vec::new();
    for entry in configured {
        if entry.trim().is_empty() {
            continue;
        }
        if !on_disk.contains(&on_disk_name(entry)) && !missing.contains(entry) {
            missing.push(entry.clone());
        }
    }
    missing
}

pub fn diagnostics(config: Option<&SpicetifyConfig>, inventory: &Inventory) -> Diagnostics {
    let empty = SpicetifyConfig::default();
    let has_config = config.is_some();
    let config = config.unwrap_or(&empty);
    Diagnostics {
        has_config,
        theme: (!config.current_theme.is_empty()).then(|| config.current_theme.clone()),
        color_scheme: config.color_scheme.clone(),
        replace_colors: config.replace_colors,
        inject_css: config.inject_css,
        themes_on_disk: inventory.themes.clone(),
        extensions_on_disk: inventory.extensions.clone(),
        custom_apps_on_disk: inventory.custom_apps.clone(),
        configured_extensions_missing: configured_missing(
            &config.extensions,
            &inventory.extensions,
        ),
        configured_custom_apps_missing: configured_missing(
            &config.custom_apps,
            &inventory.custom_apps,
        ),
    }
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
    let theme_dir = dir.join("Themes").join(&config.current_theme);
    let scheme = std::fs::read_to_string(theme_dir.join("color.ini"))
        .map(|text| parse_color_ini(&text, &config.color_scheme))
        .unwrap_or_default();
    // user.css variables are the theme's last word, but only when the
    // config actually injects CSS (inject_css=0 keeps them inert, as in
    // the official client).
    let mut scheme = scheme;
    if config.inject_css
        && let Ok(text) = std::fs::read_to_string(theme_dir.join("user.css"))
    {
        scheme = merge_schemes(scheme, &parse_user_css_vars(&text));
    }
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

    const USER_CSS: &str = "\
/* comentário com --spice-text: #000000; que deve ser ignorado */\n\
:root {\n\
  --spice-text: #ffffff;\n\
  --spice-subtext: #b3b3b3;\n\
  --spice-main: rgb(32, 32, 32);\n\
  --spice-sidebar: #000;\n\
  --spice-button: #1ed760 !important;\n\
  --spice-rgb-card: 24, 24, 24;\n\
  --spice-tab-active: var(--spice-text);\n\
}\n\
.main-topBar-background { background-color: var(--spice-main); }\n";

    #[test]
    fn parses_user_css_vars_in_all_forms() {
        let scheme = parse_user_css_vars(USER_CSS);
        assert_eq!(scheme.get("text"), Some(&(255, 255, 255)));
        assert_eq!(scheme.get("subtext"), Some(&(179, 179, 179)));
        assert_eq!(scheme.get("main"), Some(&(32, 32, 32)));
        assert_eq!(scheme.get("sidebar"), Some(&(0, 0, 0)));
        assert_eq!(scheme.get("button"), Some(&(30, 215, 96)));
        // Triplet form surfaces under the bare name.
        assert_eq!(scheme.get("card"), Some(&(24, 24, 24)));
        // var() references and usages contribute nothing.
        assert!(!scheme.contains_key("tab-active"));
        assert_eq!(scheme.len(), 6);
    }

    #[test]
    fn user_css_overrides_color_ini_only_when_injected() {
        let dir =
            std::env::temp_dir().join(format!("rusfty-spicetify-css-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Themes/Sleek")).unwrap();
        std::fs::write(dir.join("Themes/Sleek/color.ini"), COLORS).unwrap();
        std::fs::write(dir.join("Themes/Sleek/user.css"), USER_CSS).unwrap();

        // inject_css = 1 (CONFIG): user.css main overrides color.ini,
        // and text stays white from the CSS declaration.
        std::fs::write(dir.join("config.ini"), CONFIG).unwrap();
        let (_, scheme) = load_theme(&dir).expect("theme loads");
        // user.css (32) vence color.ini (18); card só existe no CSS.
        assert_eq!(scheme.get("main"), Some(&(32, 32, 32)));
        assert_eq!(scheme.get("card"), Some(&(24, 24, 24)));

        // inject_css = 0: CSS inert, color.ini alone (card ausente).
        std::fs::write(
            dir.join("config.ini"),
            CONFIG.replace("inject_css = 1", "inject_css = 0"),
        )
        .unwrap();
        let (_, scheme) = load_theme(&dir).expect("theme loads");
        assert_eq!(scheme.get("main"), Some(&(18, 18, 18)));
        assert!(!scheme.contains_key("card"));
        let _ = std::fs::remove_dir_all(&dir);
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

    fn synthetic_inventory() -> Inventory {
        Inventory {
            themes: vec!["Sleek".to_string()],
            extensions: vec!["extra.js".to_string(), "powerbar.js".to_string()],
            custom_apps: vec!["other-app".to_string()],
        }
    }

    #[test]
    fn diagnostics_reports_active_theme_and_configured_but_missing() {
        // CONFIG: Sleek/base, replace/inject on, extensions
        // playlist-queue.js + powerbar.js, custom app lyrics-plus.
        // Disk: powerbar.js present, playlist-queue.js and lyrics-plus absent.
        let config = parse_config(CONFIG);
        let diag = diagnostics(Some(&config), &synthetic_inventory());
        assert!(diag.has_config);
        assert_eq!(diag.theme.as_deref(), Some("Sleek"));
        assert_eq!(diag.color_scheme, "base");
        assert!(diag.replace_colors && diag.inject_css);
        assert_eq!(diag.extensions_on_disk, ["extra.js", "powerbar.js"]);
        assert_eq!(diag.custom_apps_on_disk, ["other-app"]);
        assert_eq!(diag.extension_count(), 2);
        assert_eq!(diag.custom_app_count(), 1);
        assert_eq!(diag.configured_extensions_missing, ["playlist-queue.js"]);
        assert_eq!(diag.configured_custom_apps_missing, ["lyrics-plus"]);
        assert_eq!(diag.missing_count(), 2);

        let lines = diag.lines();
        assert!(lines.iter().any(|l| l == "Tema Spicetify: Sleek (base)"));
        assert!(lines.iter().any(|l| l.contains("replace_colors: ligado")));
        assert!(lines.iter().any(|l| {
            l.contains("Extensões JS: 2") && l.contains("JS não executado (hospedeiro nativo)")
        }));
        assert!(lines.iter().any(|l| {
            l.contains("Custom apps JS: 1") && l.contains("JS não executado (hospedeiro nativo)")
        }));
        assert!(
            lines
                .iter()
                .any(|l| l == "Extensão configurada ausente: playlist-queue.js")
        );
        assert!(
            lines
                .iter()
                .any(|l| l == "Custom app configurado ausente: lyrics-plus")
        );
    }

    #[test]
    fn diagnostics_without_theme_keeps_js_seal_and_zero_missing() {
        let config = SpicetifyConfig {
            extensions: vec!["powerbar.js".to_string()],
            ..Default::default()
        };
        let diag = diagnostics(Some(&config), &synthetic_inventory());
        assert_eq!(diag.theme, None);
        assert!(diag.configured_extensions_missing.is_empty());
        assert!(diag.configured_custom_apps_missing.is_empty());
        let lines = diag.lines();
        assert!(
            lines
                .iter()
                .any(|l| l == "Tema Spicetify: nenhum tema ativo")
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("JS não executado (hospedeiro nativo)"))
        );
    }

    #[test]
    fn diagnostics_absent_everything_is_empty_not_silent() {
        let diag = diagnostics(None, &Inventory::default());
        assert!(!diag.has_config);
        assert_eq!(diag.theme, None);
        assert!(!diag.replace_colors && !diag.inject_css);
        assert_eq!(diag.extension_count(), 0);
        assert_eq!(diag.custom_app_count(), 0);
        assert_eq!(diag.missing_count(), 0);
        let lines = diag.lines();
        assert!(
            lines
                .iter()
                .any(|l| l == "Tema Spicetify: nenhum tema ativo")
        );
        assert!(lines.iter().any(|l| l.contains("Extensões JS: 0")));
        assert!(lines.iter().any(|l| l.contains("Custom apps JS: 0")));
        assert!(
            lines
                .iter()
                .all(|l| !l.contains("replace_colors:") && !l.contains("ausente:"))
        );
    }

    #[test]
    fn diagnostics_happy_path_lines_have_no_missing() {
        let mut config = parse_config(CONFIG);
        config.extensions[1] = "powerbar".to_string();
        let inventory = Inventory {
            themes: vec!["Sleek".to_string()],
            extensions: vec!["playlist-queue.js".to_string(), "powerbar.js".to_string()],
            custom_apps: vec!["lyrics-plus".to_string()],
        };
        // Configured `powerbar` (no suffix) matches the on-disk `.js` file.
        let diag = diagnostics(Some(&config), &inventory);
        assert_eq!(diag.missing_count(), 0);
        let lines = diag.lines();
        assert!(lines.iter().any(|l| l == "Tema Spicetify: Sleek (base)"));
        assert!(lines.iter().any(|l| l.contains("Extensões JS: 2")));
        assert!(lines.iter().any(|l| l.contains("Custom apps JS: 1")));
        assert!(lines.iter().all(|l| !l.contains("ausente:")));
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
