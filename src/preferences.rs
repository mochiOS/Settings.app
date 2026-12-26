use std::fs;
use std::io;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use viewkit::prelude::{DesignSystem, SymbolSet};

static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(1);

use viewkit::appearance::{AccessibilityPreset, FONT_SIZE_RANGE, UI_SCALE_RANGE};

pub(crate) const DEFAULT_FONT_SIZE: f32 = AccessibilityPreset::STANDARD.font_size;

const SYMBOL_SETS: [Option<SymbolSet>; 3] = [
    None,
    Some(SymbolSet::MaterialSymbols),
    Some(SymbolSet::VkSymbols),
];

#[cfg(target_os = "mochios")]
const CONFIG_ROOT: &str = "/var/config";

#[cfg(not(target_os = "mochios"))]
const CONFIG_ROOT: &str = "/tmp/mochios-settings/config";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Preferences {
    pub device_name: String,
    pub language: String,
    pub region: String,
    pub timezone: String,
    pub automatic_time: bool,
    pub appearance: usize,
    pub accent: usize,
    pub design_system: DesignSystem,
    pub symbols: usize,
    pub reduced_motion: bool,
    pub prominent_window_controls: bool,
    pub show_button_boundaries: bool,
    pub large_targets: bool,
    pub high_contrast: bool,
    pub dock_always_visible: bool,
    pub show_focus_feedback: bool,
    pub wallpaper: String,
    pub ui_scale: f32,
    pub font_size: f32,
    pub keyboard_layout: usize,
    pub repeat_delay: f32,
    pub repeat_rate: f32,
    pub mouse_speed: f32,
    pub natural_scrolling: bool,
    pub touchpad_tap: bool,
    pub ethernet_enabled: bool,
    pub wifi_enabled: bool,
    pub network_mode: usize,
    pub ip_address: String,
    pub dns_server: String,
    pub proxy: String,
    pub proxy_enabled: bool,
    pub auto_login: bool,
    pub auto_login_user: String,
    pub unsigned_policy: usize,
    pub diagnostics_enabled: bool,
    pub diagnostics_consent: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            device_name: String::from("mochiOS"),
            language: String::from("Japanese"),
            region: String::from("Japan"),
            timezone: String::from("Asia/Tokyo"),
            automatic_time: true,
            appearance: 2,
            accent: 6,
            design_system: DesignSystem::default(),
            symbols: 1,
            reduced_motion: false,
            prominent_window_controls: false,
            show_button_boundaries: false,
            large_targets: false,
            high_contrast: false,
            dock_always_visible: true,
            show_focus_feedback: false,
            wallpaper: String::from("/system/libraries/wallpapers/default.png"),
            ui_scale: AccessibilityPreset::STANDARD.ui_scale,
            font_size: DEFAULT_FONT_SIZE,
            keyboard_layout: 1,
            repeat_delay: 0.5,
            repeat_rate: 30.0,
            mouse_speed: 1.0,
            natural_scrolling: true,
            touchpad_tap: true,
            ethernet_enabled: true,
            wifi_enabled: false,
            network_mode: 0,
            ip_address: String::new(),
            dns_server: String::new(),
            proxy: String::new(),
            proxy_enabled: false,
            auto_login: false,
            auto_login_user: String::new(),
            unsigned_policy: 0,
            diagnostics_enabled: mochios_device_consent::REPORTING_ENABLED,
            diagnostics_consent: false,
        }
    }
}

impl Preferences {
    pub(crate) fn load() -> Self {
        let mut settings = Self::default();
        for category in [
            "general",
            "appearance",
            "input",
            "network",
            "account",
            "security",
            "diagnostics",
        ] {
            let _ = recover_config(&config_root(), category);
            let path = config_path(category);
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            settings.apply(&text);
        }
        settings
    }

    fn apply(&mut self, text: &str) {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "device_name" => self.device_name = clean(value),
                "language" => self.language = clean(value),
                "region" => self.region = clean(value),
                "timezone" => self.timezone = clean(value),
                "automatic_time" => self.automatic_time = parse_bool(value, true),
                "appearance" => self.appearance = parse_usize(value, 2, 2),
                "accent" => self.accent = parse_usize(value, 6, 6),
                "design_system" => {
                    self.design_system = DesignSystem::from_config_value(value).unwrap_or_default();
                }
                "symbols" => {
                    self.symbols = SYMBOL_SETS
                        .iter()
                        .position(|symbols| symbols.map_or("default", SymbolSet::config_value) == value.trim())
                        .unwrap_or_default();
                }
                "reduced_motion" => self.reduced_motion = parse_bool(value, false),
                "prominent_window_controls" => {
                    self.prominent_window_controls = parse_bool(value, false);
                }
                "high_contrast" => self.high_contrast = parse_bool(value, false),
                "large_targets" => self.large_targets = parse_bool(value, false),
                "show_button_boundaries" => {
                    self.show_button_boundaries = parse_bool(value, false);
                }
                "dock_always_visible" => self.dock_always_visible = value.trim() != "false",
                "show_focus_feedback" => self.show_focus_feedback = parse_bool(value, false),
                "wallpaper" => self.wallpaper = clean(value),
                "ui_scale" => self.ui_scale = parse_f32(value, AccessibilityPreset::STANDARD.ui_scale, *UI_SCALE_RANGE.start(), *UI_SCALE_RANGE.end()),
                "font_size" => self.font_size = parse_f32(value, DEFAULT_FONT_SIZE, *FONT_SIZE_RANGE.start(), *FONT_SIZE_RANGE.end()),
                "keyboard_layout" => self.keyboard_layout = parse_usize(value, 1, 2),
                "repeat_delay" => self.repeat_delay = parse_f32(value, 0.5, 0.2, 1.5),
                "repeat_rate" => self.repeat_rate = parse_f32(value, 30.0, 5.0, 60.0),
                "mouse_speed" => self.mouse_speed = parse_f32(value, 1.0, 0.25, 3.0),
                "natural_scrolling" => self.natural_scrolling = parse_bool(value, true),
                "touchpad_tap" => self.touchpad_tap = parse_bool(value, true),
                "ethernet_enabled" => self.ethernet_enabled = parse_bool(value, true),
                "wifi_enabled" => self.wifi_enabled = parse_bool(value, false),
                "network_mode" => self.network_mode = parse_usize(value, 0, 1),
                "ip_address" => self.ip_address = clean(value),
                "dns_server" => self.dns_server = clean(value),
                "proxy" => self.proxy = clean(value),
                "proxy_enabled" => self.proxy_enabled = parse_bool(value, false),
                "auto_login" => self.auto_login = parse_bool(value, false),
                "auto_login_user" => self.auto_login_user = clean(value),
                "unsigned_policy" => self.unsigned_policy = parse_usize(value, 0, 1),
                "diagnostics_enabled" => self.diagnostics_enabled = mochios_device_consent::REPORTING_ENABLED && parse_bool(value, true),
                "diagnostics_consent" => self.diagnostics_consent = mochios_device_consent::REPORTING_ENABLED && parse_bool(value, false),
                _ => {}
            }
        }
    }

    pub(crate) fn save_changed(&self, previous: &Self) -> io::Result<()> {
        if self.device_name != previous.device_name
            || self.language != previous.language
            || self.region != previous.region
            || self.timezone != previous.timezone
            || self.automatic_time != previous.automatic_time
        {
            write_config(
                "general",
                format!(
                    "device_name={}\nlanguage={}\nregion={}\ntimezone={}\nautomatic_time={}\n",
                    single_line(&self.device_name),
                    single_line(&self.language),
                    single_line(&self.region),
                    single_line(&self.timezone),
                    self.automatic_time,
                ),
            )?;
        }
        if self.appearance != previous.appearance
            || self.accent != previous.accent
            || self.design_system != previous.design_system
            || self.symbols != previous.symbols
            || self.reduced_motion != previous.reduced_motion
            || self.prominent_window_controls != previous.prominent_window_controls
            || self.show_button_boundaries != previous.show_button_boundaries
            || self.large_targets != previous.large_targets
            || self.high_contrast != previous.high_contrast
            || self.dock_always_visible != previous.dock_always_visible
            || self.show_focus_feedback != previous.show_focus_feedback
            || self.wallpaper != previous.wallpaper
            || self.ui_scale != previous.ui_scale
            || self.font_size != previous.font_size
        {
            write_config("appearance", self.appearance_config())?;
        }
        if self.keyboard_layout != previous.keyboard_layout
            || self.repeat_delay != previous.repeat_delay
            || self.repeat_rate != previous.repeat_rate
            || self.mouse_speed != previous.mouse_speed
            || self.natural_scrolling != previous.natural_scrolling
            || self.touchpad_tap != previous.touchpad_tap
        {
            write_config(
                "input",
                format!(
                    "keyboard_layout={}\nrepeat_delay={}\nrepeat_rate={}\nmouse_speed={}\nnatural_scrolling={}\ntouchpad_tap={}\n",
                    self.keyboard_layout,
                    self.repeat_delay,
                    self.repeat_rate,
                    self.mouse_speed,
                    self.natural_scrolling,
                    self.touchpad_tap,
                ),
            )?;
        }
        if self.ethernet_enabled != previous.ethernet_enabled
            || self.wifi_enabled != previous.wifi_enabled
            || self.network_mode != previous.network_mode
            || self.ip_address != previous.ip_address
            || self.dns_server != previous.dns_server
            || self.proxy != previous.proxy
            || self.proxy_enabled != previous.proxy_enabled
        {
            write_config(
                "network",
                format!(
                    "ethernet_enabled={}\nwifi_enabled={}\nnetwork_mode={}\nip_address={}\ndns_server={}\nproxy={}\nproxy_enabled={}\n",
                    self.ethernet_enabled,
                    self.wifi_enabled,
                    self.network_mode,
                    single_line(&self.ip_address),
                    single_line(&self.dns_server),
                    single_line(&self.proxy),
                    self.proxy_enabled,
                ),
            )?;
        }
        if self.auto_login != previous.auto_login
            || self.auto_login_user != previous.auto_login_user
        {
            crate::accounts::set_auto_login(self.auto_login, &self.auto_login_user)?;
        }
        if self.unsigned_policy != previous.unsigned_policy {
            write_config(
                "security",
                format!("unsigned_policy={}\n", self.unsigned_policy,),
            )?;
        }
        if self.diagnostics_enabled != previous.diagnostics_enabled
            || self.diagnostics_consent != previous.diagnostics_consent
        {
            write_config(
                "diagnostics",
                format!(
                    "diagnostics_enabled={}\ndiagnostics_consent={}\n",
                    self.diagnostics_enabled,
                    self.diagnostics_enabled && self.diagnostics_consent,
                ),
            )?;
        }
        Ok(())
    }

    fn appearance_config(&self) -> String {
        let symbols = SYMBOL_SETS.get(self.symbols).copied().flatten()
            .map_or("default", SymbolSet::config_value);
        format!(
            "appearance={}\naccent={}\nwallpaper={}\nui_scale={}\nfont_size={}\ndesign_system={}\nsymbols={}\nreduced_motion={}\nprominent_window_controls={}\nshow_button_boundaries={}\nlarge_targets={}\nhigh_contrast={}\ndock_always_visible={}\nshow_focus_feedback={}\n",
            self.appearance,
            self.accent,
            single_line(&self.wallpaper),
            self.ui_scale,
            self.font_size,
            self.design_system.config_value(),
            symbols,
            self.reduced_motion,
            self.prominent_window_controls,
            self.show_button_boundaries,
            self.large_targets,
            self.high_contrast,
            self.dock_always_visible,
            self.show_focus_feedback,
        )
    }
}

fn config_root() -> std::path::PathBuf {
    #[cfg(not(target_os = "mochios"))]
    if let Some(root) = std::env::var_os("MOCHIOS_PREVIEW_CONFIG_ROOT") {
        return root.into();
    }
    CONFIG_ROOT.into()
}

fn config_path(category: &str) -> String {
    config_root()
        .join(category)
        .join("settings.conf")
        .to_string_lossy()
        .into_owned()
}

fn write_config(category: &str, contents: String) -> io::Result<()> {
    write_config_to(&config_root(), category, contents.as_bytes())
}

fn write_config_to(root: &Path, category: &str, contents: &[u8]) -> io::Result<()> {
    let parent = root.join(category);
    if !parent.is_dir() {
        fs::create_dir_all(&parent)?;
    }
    recover_config(root, category)?;
    let path = parent.join("settings.conf");
    let backup = parent.join(".settings.conf.backup");
    let temp = parent.join(format!(
        ".settings.conf-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed),
    ));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(contents)?;
        drop(file);
        let mut mode = fs::metadata(&path)
            .map(|metadata| metadata.permissions().mode() & 0o777)
            .unwrap_or(0o644);
        if category == "account" {
            mode |= 0o444;
        }
        fs::set_permissions(&temp, fs::Permissions::from_mode(mode))?;
        let had_original = path.exists();
        if had_original {
            fs::rename(&path, &backup)?;
        }
        if let Err(error) = fs::rename(&temp, &path) {
            if had_original {
                let _ = fs::rename(&backup, &path);
            }
            return Err(error);
        }
        if had_original {
            let _ = fs::remove_file(&backup);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn recover_config(root: &Path, category: &str) -> io::Result<()> {
    let parent = root.join(category);
    let path = parent.join("settings.conf");
    let backup = parent.join(".settings.conf.backup");
    if backup.exists() {
        if path.exists() {
            fs::remove_file(backup)?;
        } else {
            fs::rename(backup, path)?;
        }
    }
    Ok(())
}

fn clean(value: &str) -> String {
    value.trim().chars().take(256).collect()
}

fn single_line(value: &str) -> String {
    value
        .chars()
        .filter(|character| !matches!(character, '\n' | '\r' | '='))
        .take(256)
        .collect()
}

fn parse_bool(value: &str, fallback: bool) -> bool {
    match value.trim() {
        "true" => true,
        "false" => false,
        _ => fallback,
    }
}

fn parse_usize(value: &str, fallback: usize, maximum: usize) -> usize {
    value
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|value| *value <= maximum)
        .unwrap_or(fallback)
}

fn parse_f32(value: &str, fallback: f32, minimum: f32, maximum: f32) -> f32 {
    value
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(minimum, maximum))
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_removes_config_delimiters() {
        assert_eq!(single_line("mochi=OS\nnext"), "mochiOSnext");
    }

    #[test]
    fn numeric_values_are_bounded() {
        assert_eq!(parse_usize("9", 1, 2), 1);
        assert_eq!(parse_f32("99", 1.0, 0.5, 2.0), 2.0);
    }

    #[test]
    fn diagnostics_is_offline_until_explicit_consent() {
        let defaults = Preferences::default();
        assert!(!defaults.diagnostics_enabled);
        let mut legacy = Preferences::default();
        legacy.apply("diagnostics_enabled=true\ndiagnostics_consent=true\n");
        assert!(!legacy.diagnostics_enabled && !legacy.diagnostics_consent);
        assert!(!defaults.diagnostics_consent);
    }

    #[test]
    fn replaces_read_only_config_file_without_truncating_it() {
        let root = std::env::temp_dir().join(format!(
            "mochios-settings-test-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed),
        ));
        let category = root.join("diagnostics");
        fs::create_dir_all(&category).unwrap();
        let path = category.join("settings.conf");
        fs::write(&path, b"diagnostics_consent=false\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        write_config_to(&root, "diagnostics", b"diagnostics_consent=true\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"diagnostics_consent=true\n");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o444
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovers_config_interrupted_between_backup_and_replace() {
        let root = std::env::temp_dir().join(format!(
            "mochios-settings-test-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed),
        ));
        let category = root.join("general");
        fs::create_dir_all(&category).unwrap();
        fs::write(
            category.join(".settings.conf.backup"),
            b"device_name=mochiOS\n",
        )
        .unwrap();
        recover_config(&root, "general").unwrap();
        assert_eq!(
            fs::read(category.join("settings.conf")).unwrap(),
            b"device_name=mochiOS\n"
        );
        assert!(!category.join(".settings.conf.backup").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writes_to_existing_category_without_creating_its_parent() {
        let root = std::env::temp_dir().join(format!(
            "mochios-settings-test-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed),
        ));
        let category = root.join("general");
        fs::create_dir_all(&category).unwrap();
        fs::set_permissions(&category, fs::Permissions::from_mode(0o777)).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
        let result = write_config_to(&root, "general", b"device_name=mochiOS\n");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert_eq!(
            fs::read(category.join("settings.conf")).unwrap(),
            b"device_name=mochiOS\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn new_profiles_default_to_omochi_but_existing_choices_round_trip() {
        let mut settings = Preferences::default();
        assert_eq!(settings.design_system, DesignSystem::Omochi);
        assert!(settings.appearance_config().contains("design_system=omochi\nsymbols=material\n"));
        settings.apply("design_system=unknown\n");
        assert_eq!(settings.design_system, DesignSystem::Omochi);

        for symbols in ["default", "material", "vk"] {
            let saved = format!("design_system=material3-expressive\nsymbols={symbols}\n");
            settings.apply(&saved);
            assert_eq!(settings.design_system, DesignSystem::Material3Expressive);
            assert!(settings.appearance_config().contains(&saved));
        }
    }

    #[test]
    fn saving_theme_also_preserves_selected_providers() {
        let mut settings = Preferences::default();
        settings.apply("appearance=1\ndesign_system=omochi\nsymbols=material\nreduced_motion=true\nprominent_window_controls=true\nshow_button_boundaries=true\n");
        settings.appearance = 0;

        let mut reloaded = Preferences::default();
        reloaded.apply(&settings.appearance_config());

        assert_eq!(reloaded.appearance, 0);
        assert_eq!(reloaded.design_system, DesignSystem::Omochi);
        assert_eq!(reloaded.symbols, 1);
        assert!(reloaded.reduced_motion);
        assert!(reloaded.prominent_window_controls);
        assert!(reloaded.show_button_boundaries);
    }
}


#[cfg(test)]
mod focus_feedback_tests {
    use super::*;

    #[test]
    fn dock_defaults_to_visible_and_round_trips() {
        let mut prefs = Preferences::default();
        assert!(prefs.dock_always_visible);
        prefs.apply("dock_always_visible=false");
        let mut restored = Preferences::default();
        restored.apply(&prefs.appearance_config());
        assert!(!restored.dock_always_visible);
    }

    #[test]
    fn focus_feedback_is_explicit_opt_in_and_round_trips_in_appearance_settings() {
        let mut preferences = Preferences::default();
        assert!(!preferences.show_focus_feedback);
        preferences.apply("show_focus_feedback=true");
        let mut reloaded = Preferences::default();
        reloaded.apply(&preferences.appearance_config());
        assert!(reloaded.show_focus_feedback);
        reloaded.apply("show_focus_feedback=unavailable");
        assert!(!reloaded.show_focus_feedback);
    }

    #[test]
    fn contrast_and_target_size_round_trip_independently() {
        for high_contrast in [false, true] {
            for large_targets in [false, true] {
                let prefs = Preferences { high_contrast, large_targets, ..Preferences::default() };
                let mut restored = Preferences::default();
                restored.apply(&prefs.appearance_config());
                assert_eq!(restored.high_contrast, high_contrast);
                assert_eq!(restored.large_targets, large_targets);
            }
        }
    }
}
