/// The Settings copy uses the saved system language. Legacy preference values
/// stay independent of their on-screen names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Locale {
    English,
    Japanese,
}

impl Locale {
    pub const AVAILABLE: [Self; 2] = [Self::English, Self::Japanese];

    pub fn from_preference(value: &str) -> Self {
        let value = value.trim();
        let primary = value.split(['-', '_']).next().unwrap_or_default();
        if value.eq_ignore_ascii_case("Japanese") || primary.eq_ignore_ascii_case("ja") {
            Self::Japanese
        } else {
            Self::English
        }
    }

    pub const fn text(self, english: &'static str, japanese: &'static str) -> &'static str {
        match self {
            Self::English => english,
            Self::Japanese => japanese,
        }
    }

    pub const fn preference_value(self) -> &'static str {
        self.text("English", "Japanese")
    }

    pub const fn own_name(self) -> &'static str {
        self.text("English", "日本語")
    }

    pub fn region_name(self, value: &str) -> &str {
        match value {
            "Japan" => self.text("Japan", "日本"),
            "United States" => self.text("United States", "アメリカ合衆国"),
            other => other,
        }
    }

    pub const fn save_failure_prefix(self) -> &'static str {
        self.text("Unable to save settings:", "設定を保存できませんでした。")
    }
}

#[cfg(test)]
mod tests {
    use super::Locale;

    #[test]
    fn saved_language_values_and_tags_resolve_without_localized_storage_keys() {
        for value in ["Japanese", " japanese ", "ja", "ja-JP", "JA_jp"] {
            assert_eq!(Locale::from_preference(value), Locale::Japanese);
        }
        for value in ["English", "en-US", "", "es-MX", "japanese-unknown"] {
            assert_eq!(Locale::from_preference(value), Locale::English);
        }
        assert_eq!(Locale::Japanese.preference_value(), "Japanese");
        assert_eq!(Locale::Japanese.own_name(), "日本語");
        assert_eq!(Locale::Japanese.region_name("Japan"), "日本");
        assert_eq!(Locale::Japanese.region_name("Canada"), "Canada");
    }
}
