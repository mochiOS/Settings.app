use std::io::Write as _;
use viewkit::theme::component_metrics::navigation as ui_size;
mod accounts;
mod diagnostics;
mod locale;
mod preferences;
mod privacy;
mod security_status;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::sync::mpsc;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use appcore::localization::{TimeZone, civil_date};
use appcore::document::{AssociationRoles, DocumentIconFormat, DocumentIconResolver};
use locale::Locale;
use mochi_user_platform::mboot_wifi as wifi;
use mochios_user_database::UserRecord;
use preferences::{DEFAULT_FONT_SIZE, Preferences};
use security_status::SecurityStatus;
use viewkit::{
    components::{TextFieldInteractionState, TextTone},
    dispatch::UiSubscription,
    event::{EventContext, EventResult, ViewEvent},
    prelude::*,
    view::{Constraints, MeasureContext, PaintContext},
};

const AUTOSAVE_DELAY: Duration = Duration::from_millis(450);

fn navigation_preferred_width(theme: &Theme, font_size: f32) -> f32 {
    let base = theme.layout.navigation_sidebar_width;
    // Only reserve more room for labels and search text. Icons, spacing and
    // scrollbar dimensions remain governed by the interface scale.
    let fixed = Scroll::vertical_scrollbar_space(theme.scrollbar) + 3.0 * theme.spacing.medium
        + 2.0 * theme.list.row_padding + theme.layout.list_leading_size;
    let text_extra = (font_size / DEFAULT_FONT_SIZE - 1.0).max(0.0);
    (base + (base - fixed).max(0.0) * text_extra).max(fixed + ui_size::LABEL_COLUMNS * font_size)
}

struct AutosaveState {
    persisted: Preferences,
    pending: Option<(Preferences, Instant)>,
    failed: Option<Preferences>,
}

impl AutosaveState {
    fn save(
        &mut self,
        snapshot: &Preferences,
        status: &State<String>,
        consent: &State<bool>,
        write: impl FnOnce(&Preferences, &Preferences) -> std::io::Result<()>,
    ) -> bool {
        self.pending = None;
        if snapshot == &self.persisted {
            return true;
        }
        match write(snapshot, &self.persisted) {
            Ok(()) => {
                self.persisted = snapshot.clone();
                self.failed = None;
                if !snapshot.diagnostics_enabled {
                    consent.set_if_changed(false);
                }
                let message = status.get();
                if Locale::AVAILABLE.iter().any(|locale| message.starts_with(locale.save_failure_prefix())) {
                    status.set(String::new());
                }
                let _ = viewkit::appearance::notify_changed();
                true
            }
            Err(error) => {
                self.failed = Some(snapshot.clone());
                let locale = Locale::from_preference(&snapshot.language);
                status.set(format!("{} {error}", locale.save_failure_prefix()));
                false
            }
        }
    }
}

struct SettingsLayer<C> {
    content: C,
    snapshot: Preferences,
    state: Rc<RefCell<AutosaveState>>,
    status: State<String>,
    consent: State<bool>,
    security: Option<SecurityStatus>,
}

struct AutoLoginSwitch {
    control: Switch,
    enabled: State<bool>,
    user: State<String>,
    selected_name: Option<String>,
}

enum NotificationSwitchTarget {
    Focus,
    Application {
        bundle_id: String,
        disabled_bundle_ids: State<Vec<String>>,
    },
}

struct NotificationPreferenceSwitch {
    control: Switch,
    enabled: State<bool>,
    target: NotificationSwitchTarget,
    status: State<String>,
    locale: Locale,
}

impl View for NotificationPreferenceSwitch {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.control.measure(constraints, context)
    }

    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        self.control.paint(bounds, context);
    }

    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        let previous = self.enabled.get();
        let result = self.control.handle_event(bounds, event, context);
        let enabled = self.enabled.get();
        if enabled == previous {
            return result;
        }
        let outcome = match &self.target {
            NotificationSwitchTarget::Focus => {
                mochi_user_platform::workspace::set_notification_focus_enabled(enabled)
            }
            NotificationSwitchTarget::Application { bundle_id, .. } => {
                mochi_user_platform::workspace::set_application_notifications_enabled(
                    bundle_id, enabled,
                )
            }
        };
        match outcome {
            Ok(()) => {
                if let NotificationSwitchTarget::Application {
                    bundle_id,
                    disabled_bundle_ids,
                } = &self.target
                {
                    let mut disabled = disabled_bundle_ids.get();
                    disabled.retain(|item| item != bundle_id);
                    if !enabled {
                        disabled.push(bundle_id.clone());
                        disabled.sort();
                        disabled.dedup();
                    }
                    disabled_bundle_ids.set(disabled);
                }
                self.status.set(String::new());
            }
            Err(error) => {
                self.enabled.set(previous);
                let message = self.locale.text("Unable to change notification settings:", "通知設定を変更できませんでした。");
                self.status.set(format!("{message} {error:?}"));
            }
        }
        result
    }
}

impl View for AutoLoginSwitch {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.control.measure(constraints, context)
    }

    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        self.control.paint(bounds, context);
    }

    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        let was_enabled = self.enabled.get();
        let result = self.control.handle_event(bounds, event, context);
        if self.enabled.get() != was_enabled {
            self.user.set(if self.enabled.get() {
                self.selected_name.clone().unwrap_or_default()
            } else {
                String::new()
            });
        }
        result
    }
}

impl<C: View> View for SettingsLayer<C> {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.content.measure(constraints, context)
    }

    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        if self.security.as_ref().is_some_and(SecurityStatus::poll) {
            context.request_redraw_in_at(bounds, Instant::now() + Duration::from_millis(120));
        }
        self.content.paint(bounds, context);
        let now = Instant::now();
        let mut state = self.state.borrow_mut();
        if self.snapshot == state.persisted || state.failed.as_ref() == Some(&self.snapshot) {
            return;
        }
        if state
            .pending
            .as_ref()
            .is_none_or(|(pending, _)| pending != &self.snapshot)
        {
            state.pending = Some((self.snapshot.clone(), now + AUTOSAVE_DELAY));
        }
        let deadline = state
            .pending
            .as_ref()
            .map(|(_, deadline)| *deadline)
            .unwrap_or(now);
        if now < deadline {
            context.request_redraw_in_at(bounds, deadline);
            return;
        }
        state.save(&self.snapshot, &self.status, &self.consent, Preferences::save_changed);
    }

    fn handle_event(
        &self,
        bounds: Rect,
        event: &ViewEvent,
        context: &mut EventContext<'_>,
    ) -> EventResult {
        self.content.handle_event(bounds, event, context)
    }
}

const GRANTS_PATH: &str = "/var/lib/security/capability-grants.db";

const BUILD_METADATA: &str = concat!(
    env!("MOCHIOS_VERSION"),
    "\n",
    env!("MNU_VERSION"),
    "\n",
    env!("MBOOT_VERSION"),
    "\n",
    env!("MOCHIOS_BUILD_NUMBER"),
);

fn build_metadata(index: usize) -> &'static str {
    BUILD_METADATA
        .split('\n')
        .nth(index)
        .unwrap_or("unavailable")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Account,
    General,
    Appearance,
    Accessibility,
    Input,
    Notifications,
    Network,
    Security,
    DefaultApps,
    Applications,
}

impl Section {
    const PRIMARY: [Self; 7] = [
        Self::Account,
        Self::General,
        Self::Appearance,
        Self::Accessibility,
        Self::Input,
        Self::Notifications,
        Self::Network,
    ];
    const SYSTEM: [Self; 3] = [Self::Security, Self::DefaultApps, Self::Applications];

    const fn index(self) -> usize {
        match self {
            Self::Account => 0,
            Self::General => 1,
            Self::Appearance => 2,
            Self::Input => 3,
            Self::Notifications => 4,
            Self::Network => 5,
            Self::Security => 6,
            Self::DefaultApps => 7,
            Self::Applications => 8,
            Self::Accessibility => 9,
        }
    }

    const fn from_index(index: usize) -> Self {
        match index {
            0 => Self::Account,
            1 => Self::General,
            2 => Self::Appearance,
            3 => Self::Input,
            4 => Self::Notifications,
            5 => Self::Network,
            6 => Self::Security,
            7 => Self::DefaultApps,
            8 => Self::Applications,
            9 => Self::Accessibility,
            _ => Self::General,
        }
    }

    const fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Account => locale.text("Account", "アカウント"),
            Self::General => locale.text("General", "一般"),
            Self::Appearance => locale.text("Appearance", "外観"),
            Self::Accessibility => locale.text("Accessibility", "アクセシビリティ"),
            Self::Input => locale.text("Input", "入力"),
            Self::Notifications => locale.text("Notifications", "通知"),
            Self::Network => locale.text("Network", "ネットワーク"),
            Self::Security => locale.text("Security", "セキュリティ"),
            Self::DefaultApps => locale.text("Default Apps", "既定のアプリ"),
            Self::Applications => locale.text("Applications", "アプリケーション"),
        }
    }

    const fn description(self, locale: Locale) -> &'static str {
        match self {
            Self::Account => locale.text("Users, passwords, and sign-in options", "ユーザー、パスワード、ログイン設定"),
            Self::General => locale.text("Device, language, region, date, and system information", "デバイス、言語と地域、日付と時刻、システム情報"),
            Self::Appearance => locale.text("Theme, design system, symbols, accent color, and wallpaper", "テーマ、デザインシステム、アイコン、アクセントカラー、壁紙"),
            Self::Accessibility => locale.text(
                "Button boundaries, larger window buttons, contrast, text size, interface scale, and reduce motion",
                "ボタンの輪郭と大きさ、表示倍率、文字サイズ、動きの軽減",
            ),
            Self::Input => locale.text("Keyboard, mouse, touchpad, and shortcuts", "キーボード、マウス、タッチパッド、ショートカット"),
            Self::Notifications => locale.text("Focus mode and application notification delivery", "集中モードとアプリの通知"),
            Self::Network => locale.text("Ethernet, Wi-Fi, addressing, DNS, and proxy", "Ethernet、Wi-Fi、アドレス、DNS、プロキシ"),
            Self::Security => locale.text("Certificates, trust, execution policy, and events", "証明書、信頼、実行ポリシー、イベント"),
            Self::DefaultApps => locale.text("Choose which application opens each file type", "ファイルの種類ごとに使用するアプリを選択"),
            Self::Applications => locale.text("Review and revoke application capabilities", "アプリの権限を確認・取り消し"),
        }
    }

    const fn symbol(self) -> Option<SymbolName> {
        match self {
            Self::General => Some(SymbolName::Info),
            Self::Appearance => Some(SymbolName::Paintbrush),
            Self::Accessibility => Some(SymbolName::Accessibility),
            Self::Input => Some(SymbolName::Keyboard),
            Self::Notifications => Some(SymbolName::Bell),
            Self::Network => Some(SymbolName::Network),
            Self::Applications => Some(SymbolName::Grid),
            Self::Account => None,
            Self::Security => Some(SymbolName::Lock),
            Self::DefaultApps => Some(SymbolName::File),
        }
    }
}

fn section_matches_search(section: Section, query: &str) -> bool {
    let query = query.trim().to_ascii_lowercase();
    query.is_empty()
        || Locale::AVAILABLE.into_iter().any(|locale| {
            section.label(locale).to_ascii_lowercase().contains(&query)
                || section.description(locale).to_ascii_lowercase().contains(&query)
        })
}

struct CatalogRead<T> {
    result: State<Option<Result<T, ()>>>,
    subscription: RefCell<Option<UiSubscription>>,
}

impl<T: Clone + Send + 'static> CatalogRead<T> {
    fn new() -> Self {
        Self {
            result: State::new(None),
            subscription: RefCell::new(None),
        }
    }

    fn get(&self, load: impl FnOnce() -> Result<T, ()> + Send + 'static) -> Option<Result<T, ()>> {
        let result = self.result.get();
        if result.is_some() || self.subscription.borrow().is_some() {
            return result;
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let result_state = self.result.clone();
        let Ok(subscription) = UiSubscription::new(move || {
            if let Ok(result) = receiver.try_recv() {
                result_state.set(Some(result));
            }
        }) else {
            self.result.set(Some(Err(())));
            return Some(Err(()));
        };
        let wake = subscription.notifier();
        let started = std::thread::Builder::new()
            .name("settings-application-catalog".into())
            .spawn(move || {
                if sender.send(load()).is_ok() {
                    wake.notify();
                }
            });
        if started.is_err() {
            self.result.set(Some(Err(())));
            return Some(Err(()));
        }
        self.subscription.replace(Some(subscription));
        None
    }
}

#[derive(Clone)]
struct ApplicationInfo {
    name: String,
    bundle_id: String,
    developer: Option<String>,
    executable: String,
    view_extensions: Vec<String>,
}

// A missing entry means the lookup failed; a present None means no default is set.
type FileDefaults = BTreeMap<String, Option<String>>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct AssociationApplication {
    name: String,
    bundle_id: String,
}

struct SettingsApp {
    diagnostics: diagnostics::Controller,
    privacy: privacy::Controller,
    security_status: SecurityStatus,
    security_visible: Cell<bool>,
    switch_interactions: RefCell<BTreeMap<String, SwitchInteractionState>>,
    slider_interactions: RefCell<BTreeMap<String, SliderInteractionState>>,
    segment_interactions: RefCell<BTreeMap<String, SegmentedControlInteractionState>>,
    autosave: Rc<RefCell<AutosaveState>>,
    users_loaded: Cell<bool>,
    network_loaded: Cell<bool>,
    notifications_loaded: Cell<bool>,
    section: State<usize>,
    section_interactions: [ButtonInteractionState; Section::PRIMARY.len() + Section::SYSTEM.len()],
    search: State<String>,
    search_interaction: TextFieldInteractionState,
    status: State<String>,
    status_action: ButtonInteractionState,
    users: State<Vec<UserRecord>>,
    selected_user: State<usize>,
    new_name: State<String>,
    new_display_name: State<String>,
    new_user_password: State<String>,
    password: TextFieldInteractionState,
    current_password: TextFieldInteractionState,
    own_uid: State<Option<u32>>,
    auto_login: State<bool>,
    auto_login_user: State<String>,
    device_name: State<String>,
    language: State<String>,
    region: State<String>,
    timezone: State<String>,
    automatic_time: State<bool>,
    appearance: State<usize>,
    design_system: State<DesignSystem>,
    symbols: State<usize>,
    reduced_motion: State<bool>,
    prominent_window_controls: State<bool>,
    show_button_boundaries: State<bool>,
    large_targets: State<bool>,
    high_contrast: State<bool>,
    preset_buttons: [ButtonInteractionState; 3],
    dock_always_visible: State<bool>,
    show_focus_feedback: State<bool>,
    accent: State<usize>,
    wallpaper: State<String>,
    ui_scale: State<f32>,
    font_size: State<f32>,
    keyboard_layout: State<usize>,
    repeat_delay: State<f32>,
    repeat_rate: State<f32>,
    mouse_speed: State<f32>,
    natural_scrolling: State<bool>,
    touchpad_tap: State<bool>,
    ethernet_enabled: State<bool>,
    wifi_enabled: State<bool>,
    wifi_status: State<wifi::WifiStatus>,
    wifi_networks: State<Vec<wifi::WifiNetwork>>,
    wifi_selected: State<usize>,
    wifi_password: State<String>,
    network_mode: State<usize>,
    ip_address: State<String>,
    dns_server: State<String>,
    proxy_enabled: State<bool>,
    proxy: State<String>,
    unsigned_policy: State<usize>,
    diagnostics_enabled: State<bool>,
    diagnostics_consent: State<bool>,
    notification_focus_enabled: State<bool>,
    notification_disabled_bundle_ids: State<Vec<String>>,
    applications: CatalogRead<Vec<ApplicationInfo>>,
    application_icons: CatalogRead<BTreeMap<String, ImageData>>,
    selected_application: State<usize>,
    application_detail_open: State<bool>,
    application_search: State<String>,
    application_search_interaction: TextFieldInteractionState,
    applications_with_grants: State<bool>,
    application_filter_interaction: ButtonInteractionState,
    file_defaults: CatalogRead<FileDefaults>,
    page_scroll: ScrollState,
    sidebar_scroll: ScrollState,
}

impl SettingsApp {
    fn locale(&self) -> Locale {
        Locale::from_preference(&self.language.get())
    }

    fn switch(&self, key: impl Into<String>, value: Binding<bool>) -> Switch {
        let interaction = self
            .switch_interactions
            .borrow_mut()
            .entry(key.into())
            .or_default()
            .clone();
        Switch::with_interaction(value, interaction)
    }
    fn slider(&self, key: &str, value: Binding<f32>) -> Slider {
        let interaction = self
            .slider_interactions
            .borrow_mut()
            .entry(key.to_owned())
            .or_default()
            .clone();
        Slider::with_interaction(value, interaction)
    }
    fn segments(&self, key: &str, value: Binding<usize>) -> SegmentedControl {
        let interaction = self
            .segment_interactions
            .borrow_mut()
            .entry(key.to_owned())
            .or_default()
            .clone();
        SegmentedControl::with_interaction(value, interaction)
    }

    fn secondary(text: impl Into<String>) -> Text {
        Text::styled(text.into(), TextRole::Caption).color(Theme::current().colors.text_secondary)
    }

    fn setting_row<C>(
        title: impl Into<String>,
        description: impl Into<String>,
        control: C,
    ) -> StackChild
    where
        C: IntoStackChild,
    {
        SettingsRow::new(title, control)
            .description(description)
            .compact()
            .into_stack_child()
            .flex_shrink(0.0)
    }

    fn value_row(
        title: impl Into<String>,
        description: impl Into<String>,
        value: impl Into<String>,
    ) -> StackChild {
        settings_value(title, description, value)
            .compact()
            .into_stack_child()
            .flex_shrink(0.0)
    }

    fn group(title: impl Into<String>, rows: Vec<StackChild>) -> StackChild {
        SettingsSection::new(title)
            .grouped()
            .rows(rows)
            .into_stack_child()
            .flex_shrink(0.0)
    }

    fn page(groups: Vec<StackChild>) -> Box<dyn View + 'static> {
        let sections = groups
            .into_iter()
            .fold(FormSections::new(), |sections, group| {
                sections.section(group)
            });
        Box::new(sections)
    }

    fn field(value: State<String>, placeholder: &'static str) -> StackChild {
        TextField::new(value.binding())
            .placeholder(placeholder)
            .size(TextFieldSize::Medium)
            .radius(CornerRadius::Small)
            .frame(
                Theme::current().layout.form_control_width,
                Theme::current().controls.height,
            )
    }

    fn secure_field(value: State<String>, placeholder: &'static str) -> StackChild {
        TextField::new(value.binding())
            .placeholder(placeholder)
            .size(TextFieldSize::Medium)
            .radius(CornerRadius::Small)
            .secure(true)
            .frame(
                Theme::current().layout.compact_form_control_width,
                Theme::current().controls.height,
            )
    }

    fn navigation_group(&self, title: &'static str, sections: &[Section]) -> StackChild {
        let locale = self.locale();
        let mut rows = SidebarSection::new(title);
        for section in sections.iter().copied() {
            let selected = Section::from_index(self.section.get()) == section;
            let section_state = self.section.clone();
            let search_state = self.search.clone();
            let application_detail = self.application_detail_open.clone();
            let page_scroll = self.page_scroll.clone();
            let mut item = SidebarItem::with_interaction(
                self.section_interactions[section.index()].clone(),
                section.label(locale),
            )
                .reserve_symbol_space()
                .wrap_label()
                .selected(selected);
            if let Some(symbol) = section.symbol() {
                item = item.symbol(symbol);
            }
            rows = rows.item(item.on_select(move || {
                application_detail.set(false);
                section_state.set(section.index());
                search_state.set(String::new());
                page_scroll.reset();
            }));
        }
        rows.into_stack_child()
    }

    fn sidebar(&self) -> StackChild {
        let locale = self.locale();
        let query = self.search.get();
        let query = query.trim();
        let primary: Vec<_> = Section::PRIMARY
            .into_iter()
            .filter(|section| section_matches_search(*section, query))
            .collect();
        let system: Vec<_> = Section::SYSTEM
            .into_iter()
            .filter(|section| section_matches_search(*section, query))
            .collect();
        let mut content = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::ExtraLarge)
            .child(
                Padding::only(0.0, 0.0, 0.0, Theme::current().spacing.small)
                    .content(Text::styled(locale.text("Settings", "設定"), TextRole::TitleSmall)),
            )
            .child(
                TextField::with_interaction(self.search_interaction.clone())
                    .with_binding(self.search.binding())
                    .notify_binding_changes()
                    .placeholder(locale.text("Search Settings", "設定を検索"))
                    .size(TextFieldSize::Small)
                    .leading_symbol(SymbolName::Search),
            );
        if !primary.is_empty() {
            content = content.child(self.navigation_group(locale.text("Personal", "個人設定"), &primary));
        }
        if !system.is_empty() {
            content = content.child(self.navigation_group(locale.text("System", "システム"), &system));
        }
        if primary.is_empty() && system.is_empty() {
            content = content.child(Self::secondary(locale.text("No matching settings", "該当する設定はありません")));
        }
        content.into_stack_child()
    }

    fn detail_header(&self) -> StackChild {
        let locale = self.locale();
        let section = Section::from_index(self.section.get());
        Padding::symmetric(Theme::current().spacing.large, 0.0)
            .content(
                VStack::new()
                    .alignment(StackAlignment::Stretch)
                    .gap(StackGap::ExtraSmall)
                    .child(Text::styled(section.label(locale), TextRole::TitleSmall))
                    .child(Self::secondary(section.description(locale))),
            )
            .into_stack_child()
            .flex_shrink(0.0)
    }

    fn status_bar(&self) -> StackChild {
        let status = self.status.clone();
        let spacing = Theme::current().spacing;
        let dismiss = self.locale().text("Dismiss", "閉じる");
        Padding::symmetric(spacing.medium, spacing.small)
            .content(HStack::new().distribution(StackDistribution::Center).child(
                Snackbar::new(self.status.get()).action(
                    Button::with_interaction_and_label(self.status_action.clone(), dismiss)
                        .on_click(move || status.set(String::new())),
                ),
            ))
            .into_stack_child()
            .flex_shrink(0.0)
    }

    fn account_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let can_manage = accounts::can_request_administration();
        if !self.users_loaded.replace(true) {
            self.own_uid.set(accounts::current().ok().map(|user| user.uid));
            match accounts::load() {
                Ok(database) => {
                    let users = database.users().to_vec();
                    if let Some(index) = users
                        .iter()
                        .position(|user| Some(user.uid) == self.own_uid.get())
                    {
                        self.selected_user.set(index);
                    }
                    self.users.set(users);
                }
                Err(error) => self.status.set(locale.problem("Unable to load users:", "ユーザーを読み込めませんでした。", error)),
            }
        }
        let users = self.users.get();
        let selected = self.selected_user.get().min(users.len().saturating_sub(1));
        let selected_name = users.get(selected).map(|user| user.name.clone());
        let is_own = users.get(selected).is_some_and(|user| Some(user.uid) == self.own_uid.get());
        let mut user_rows = Vec::new();
        for (index, user) in users.iter().enumerate() {
            let selection = self.selected_user.clone();
            let new_password = self.password.clone();
            let current_password = self.current_password.clone();
            user_rows.push(
                Button::new(user.display_name.clone())
                    .content(
                        Padding::symmetric(0.0, Theme::current().spacing.small).content(
                            HStack::new()
                                .alignment(StackAlignment::Center)
                                .gap(StackGap::Medium)
                                .child(
                                    Icon::new(SymbolName::House)
                                        .size(Theme::current().layout.stepper_icon_size)
                                        .frame(
                                            Theme::current().layout.icon_button_size,
                                            Theme::current().layout.icon_button_size,
                                        ),
                                )
                                .child(
                                    VStack::new()
                                        .alignment(StackAlignment::Stretch)
                                        .gap(StackGap::None)
                                        .child(
                                            Text::styled(
                                                user.display_name.clone(),
                                                TextRole::Label,
                                            )
                                            .weight(600),
                                        )
                                        .child(Self::secondary(format!(
                                            "{} · {}",
                                            user.name,
                                            if user.uid == 0 {
                                                locale.text("Administrator", "管理者")
                                            } else {
                                                locale.text("User", "ユーザー")
                                            }
                                        ))),
                                ),
                        ),
                    )
                    .style(if index == selected {
                        ButtonStyle::Standard
                    } else {
                        ButtonStyle::Ghost
                    })
                    .alignment(ZStackAlignment::Leading)
                    .on_click(move || { new_password.clear(); current_password.clear(); selection.set(index); })
                    .height(Theme::current().layout.top_bar_height),
            );
        }
        if user_rows.is_empty() {
            user_rows.push(Self::value_row(locale.text("Users", "ユーザー"), "", locale.text("No users available", "表示できるユーザーはいません")));
        }

        let change_name = selected_name.clone();
        let change_password = self.password.clone();
        let current_password = self.current_password.clone();
        let change_status = self.status.clone();
        let change_button = Button::new(locale.text("Change", "変更"))
            .size(ButtonSize::Small)
            .style(ButtonStyle::Standard)
            .enabled((is_own || can_manage) && change_name.is_some())
            .on_click(move || {
                let Some(name) = change_name.as_deref() else {
                    return;
                };
                let password = zeroize::Zeroizing::new(change_password.value());
                let current = zeroize::Zeroizing::new(current_password.value());
                change_password.clear(); current_password.clear();
                let result = if is_own { accounts::change_own_password(current.as_bytes(), password.as_bytes()) }
                    else { accounts::set_password(name, password.as_bytes()) };
                change_status.set(match result {
                    Ok(()) => String::from(locale.text("Password changed.", "パスワードを変更しました。")),
                    Err(error) => locale.problem("Unable to change password:", "パスワードを変更できませんでした。", error),
                });
            });

        let remove_name = selected_name.clone();
        let remove_users = self.users.clone();
        let remove_status = self.status.clone();
        let remove_button = Button::new(locale.text("Delete User", "ユーザーを削除"))
            .size(ButtonSize::Small)
            .style(ButtonStyle::Danger)
            .enabled(can_manage && remove_name.as_deref().is_some_and(|name| name != "root"))
            .on_click(move || {
                let Some(name) = remove_name.as_deref() else {
                    return;
                };
                match accounts::remove(name) {
                    Ok(()) => {
                        remove_users.set(
                            accounts::load()
                                .map(|database| database.users().to_vec())
                                .unwrap_or_default(),
                        );
                        remove_status.set(String::from(locale.text("User deleted. Home data was kept.", "ユーザーを削除しました。ホームフォルダーのデータは残っています。")));
                    }
                    Err(error) => remove_status.set(locale.problem("Unable to delete user:", "ユーザーを削除できませんでした。", error)),
                }
            });

        let add_users = self.users.clone();
        let add_name = self.new_name.clone();
        let add_display = self.new_display_name.clone();
        let add_password = self.new_user_password.clone();
        let add_status = self.status.clone();
        let add_button = Button::new(locale.text("Add User", "ユーザーを追加"))
            .size(ButtonSize::Small)
            .style(ButtonStyle::Standard)
            .enabled(can_manage)
            .on_click(move || {
                let name = add_name.get();
                let display = add_display.get();
                let mut password = add_password.get();
                let result = accounts::add(&name, &display, password.as_bytes());
                password.clear();
                add_password.set(String::new());
                if let Ok(database) = accounts::load() {
                    add_users.set(database.users().to_vec());
                }
                match result {
                    Ok(()) => {
                        add_users.set(
                            accounts::load()
                                .map(|database| database.users().to_vec())
                                .unwrap_or_default(),
                        );
                        add_name.set(String::new());
                        add_display.set(String::new());
                        add_status.set(String::from(locale.text("User added.", "ユーザーを追加しました。")));
                    }
                    Err(error) => add_status.set(locale.problem("Unable to add user:", "ユーザーを追加できませんでした。", error)),
                }
            });

        let mut password_controls = HStack::new().alignment(StackAlignment::Center).gap(StackGap::Small);
        if is_own { password_controls = password_controls.child(TextField::with_interaction(self.current_password.clone()).secure(true).placeholder(locale.text("Current password", "現在のパスワード"))); }
        password_controls = password_controls.child(TextField::with_interaction(self.password.clone()).secure(true).placeholder(locale.text("New password", "新しいパスワード"))).child(change_button);
        Self::page(vec![
            Self::group(locale.text("Users", "ユーザー"), user_rows),
            Self::group(
                locale.text("Selected User", "選択中のユーザー"),
                vec![
                    Self::setting_row(
                        locale.text("Password", "パスワード"),
                        if is_own { locale.text("Confirm your current password to change your own password", "変更するには現在のパスワードを入力してください") } else { locale.text("Change the selected user's password", "選択中のユーザーのパスワードを変更") },
                        password_controls,
                    ),
                    Self::setting_row(
                        locale.text("Automatic Login", "自動ログイン"),
                        locale.text("Sign in to this account when the device starts", "起動時にこのアカウントでログイン"),
                        AutoLoginSwitch {
                            control: self
                                .switch("auto_login", self.auto_login.binding())
                                .enabled(can_manage && selected_name.is_some()),
                            enabled: self.auto_login.clone(),
                            user: self.auto_login_user.clone(),
                            selected_name: selected_name.clone(),
                        },
                    ),
                    Self::setting_row(
                        locale.text("Delete User", "ユーザーを削除"),
                        locale.text("Remove the account while keeping its home data", "ホームフォルダーのデータを残してアカウントを削除"),
                        remove_button,
                    ),
                ],
            ),
            Self::group(
                locale.text("Add User", "ユーザーを追加"),
                vec![
                    Self::setting_row(
                        locale.text("Account Name", "アカウント名"),
                        locale.text("Used for the home directory and sign-in", "ホームフォルダーとログインに使用する名前"),
                        Self::field(self.new_name.clone(), "account"),
                    ),
                    Self::setting_row(
                        locale.text("Display Name", "表示名"),
                        locale.text("Name shown in the interface", "画面に表示する名前"),
                        Self::field(self.new_display_name.clone(), locale.text("Display name", "表示名")),
                    ),
                    Self::setting_row(
                        locale.text("Password", "パスワード"),
                        locale.text("Initial password; an empty password is allowed", "初期パスワードは空欄でもかまいません"),
                        Self::secure_field(self.new_user_password.clone(), locale.text("Password", "パスワード")),
                    ),
                    Self::setting_row(locale.text("Create User", "ユーザーを作成"), "", add_button),
                ],
            ),
            Self::group(
                "mochiOS ID",
                vec![Self::value_row(
                    locale.text("Account Linking", "アカウントの連携"),
                    locale.text("Connect this local user to a mochiOS ID", "このユーザーを mochiOS ID に連携"),
                    locale.text("Coming later", "今後対応予定"),
                )],
            ),
        ])
    }

    fn general_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let language_japanese = self.language.clone();
        let language_english = self.language.clone();
        let region_japan = self.region.clone();
        let region_united_states = self.region.clone();
        let timezone_tokyo = self.timezone.clone();
        let timezone_utc = self.timezone.clone();
        let timezone_los_angeles = self.timezone.clone();
        let region = self.region.get();
        Self::page(vec![
            Self::group(
                locale.text("Device", "デバイス"),
                vec![Self::setting_row(
                    locale.text("Device Name", "デバイス名"),
                    locale.text("Name shown to nearby devices", "近くのデバイスに表示される名前"),
                    Self::field(self.device_name.clone(), locale.text("Device name", "デバイス名")),
                )],
            ),
            Self::group(
                locale.text("Language & Region", "言語と地域"),
                vec![
                    Self::setting_row(
                        locale.text("Language", "言語"),
                        locale.text("Primary system language", "システムで優先する言語"),
                        Picker::new(locale.own_name())
                            .option(Locale::Japanese.own_name(), move || {
                                language_japanese.set(Locale::Japanese.preference_value().into());
                            })
                            .option(Locale::English.own_name(), move || {
                                language_english.set(Locale::English.preference_value().into());
                            })
                            .radius(CornerRadius::Small)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Region", "地域"),
                        locale.text("Date, number, and measurement formats", "日付、数値、単位の表示形式"),
                        Picker::new(locale.region_name(&region))
                            .option(locale.region_name("Japan"), move || {
                                region_japan.set(String::from("Japan"));
                            })
                            .option(locale.region_name("United States"), move || {
                                region_united_states.set(String::from("United States"));
                            })
                            .radius(CornerRadius::Small)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                ],
            ),
            Self::group(
                locale.text("Date & Time", "日付と時刻"),
                vec![
                    Self::setting_row(
                        locale.text("Set Automatically", "自動設定"),
                        locale.text("Synchronize date and time over the network", "ネットワーク経由で日付と時刻を同期"),
                        self.switch("automatic_time", self.automatic_time.binding()),
                    ),
                    Self::setting_row(
                        locale.text("Time Zone", "タイムゾーン"),
                        locale.text("Current system time zone", "システムのタイムゾーン"),
                        Picker::new(self.timezone.get())
                            .option("Asia/Tokyo", move || {
                                timezone_tokyo.set(String::from("Asia/Tokyo"));
                            })
                            .option("UTC", move || {
                                timezone_utc.set(String::from("UTC"));
                            })
                            .option("America/Los_Angeles", move || {
                                timezone_los_angeles.set(String::from("America/Los_Angeles"));
                            })
                            .radius(CornerRadius::Small)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Date & Time", "日付と時刻"),
                        locale.text("Current value", "現在の表示"),
                        ClockValue { locale, zone: TimeZone::from_preference(&self.timezone.get()) },
                    ),
                ],
            ),
            Self::group(
                locale.text("About", "システム情報"),
                vec![
                    Self::value_row(locale.text("mochiOS Version", "mochiOS のバージョン"), "", build_metadata(0)),
                    Self::value_row(locale.text("Kernel Version", "カーネルのバージョン"), "", build_metadata(1)),
                    Self::value_row(locale.text("mBoot Version", "mBoot のバージョン"), "", build_metadata(2)),
                    Self::value_row(locale.text("Build Number", "ビルド番号"), "", build_metadata(3)),
                    Self::value_row(locale.text("Architecture", "アーキテクチャ"), "", std::env::consts::ARCH),
                ],
            ),
        ])
    }

    fn design_picker(&self) -> Picker {
        const EXPRESSIVE: &str = "Material 3 Expressive";
        let locale = self.locale();
        let design = self.design_system.clone();
        let omochi = design.clone();
        let label = if design.get() == DesignSystem::Material3Expressive {
            EXPRESSIVE
        } else {
            "omochi"
        };
        Picker::new(label)
            .option("omochi", move || {
                omochi.set_if_changed(DesignSystem::Omochi);
            })
            .option(EXPRESSIVE, move || {
                if design.get() == DesignSystem::Material3Expressive {
                    return;
                }
                // Only the confirmation callback may change the autosaved preference.
                let selected = design.clone();
                request_confirmation_window(
                    locale.text(
                        "Switch to Material 3 Expressive?",
                        "Material 3 Expressive に切り替えますか？",
                    ),
                    locale.text(
                        "This design is still in development. Some controls may not look or work as expected. You can switch back to omochi in Appearance.",
                        "このデザインは開発中です。一部の表示や操作が不安定な場合があります。「外観」でいつでも omochi に戻せます。",
                    ),
                    locale.text("Switch", "切り替える"),
                    locale.text("Cancel", "キャンセル"),
                    move || selected.set(DesignSystem::Material3Expressive),
                    || {},
                );
            })
    }

    fn appearance_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let dock_label = locale.text("Always show Dock", "Dockを常に表示");
        let default = locale.text("Design default", "デザインの既定値");
        let symbols = [default, "Material Symbols", "VK Symbols"];
        let accents = [
            locale.text("Blue", "青"), locale.text("Purple", "紫"), locale.text("Pink", "ピンク"),
            locale.text("Red", "赤"), locale.text("Green", "緑"), locale.text("Graphite", "グラファイト"), default,
        ];
        let symbol_picker = symbols.into_iter().enumerate().fold(
            Picker::new(symbols.get(self.symbols.get()).copied().unwrap_or(default)),
            |picker, (index, label)| {
                let value = self.symbols.clone();
                picker.option(label, move || value.set(index))
            },
        );
        let accent_picker = [6, 0, 1, 2, 3, 4, 5].into_iter().fold(
            Picker::new(accents.get(self.accent.get()).copied().unwrap_or(default)),
            |picker, index| {
                let value = self.accent.clone();
                picker.option(accents[index], move || value.set(index))
            },
        );
        Self::page(vec![
            Self::group(
                locale.text("Appearance", "外観"),
                vec![
                    Self::setting_row(
                        locale.text("Theme", "テーマ"),
                        locale.text("Choose how windows and controls are displayed", "ウィンドウや操作部品の外観を選択"),
                        self.segments("appearance", self.appearance.binding())
                            .item(0, locale.text("Light", "ライト"))
                            .item(1, locale.text("Dark", "ダーク"))
                            .item(2, locale.text("System", "システム"))
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Design System", "デザインシステム"),
                        locale.text("Choose the appearance of the desktop and ViewKit apps", "デスクトップと ViewKit アプリの外観を選択"),
                        self.design_picker()
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Symbols", "アイコン"),
                        locale.text("Choose the icon family in ViewKit apps", "ViewKit アプリで使うアイコンセットを選択"),
                        symbol_picker
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Accent Color", "アクセントカラー"),
                        locale.text("Color used for selected controls", "選択した操作部品を強調する色"),
                        accent_picker
                        .frame(
                            Theme::current().layout.form_control_width,
                            Theme::current().controls.height,
                        ),
                    ),
                ],
            ),
            Self::group(
                locale.text("Desktop", "デスクトップ"),
                vec![Self::setting_row(
                    dock_label,
                    locale.text(
                        "When off, the Dock hides behind overlapping windows. Move the pointer to the bottom edge to reveal it.",
                        "オフにするとウインドウと重なったときに隠れます。画面下端にポインタを移動すると再表示します。",
                    ),
                    self.switch("dock-always-visible", self.dock_always_visible.binding())
                        .accessibility_label(dock_label),
                ), Self::setting_row(
                    locale.text("Wallpaper", "壁紙"),
                    locale.text("Desktop background image", "デスクトップの背景画像"),
                    Self::field(self.wallpaper.clone(), locale.text("Wallpaper path", "壁紙のファイルパス")),
                )],
            ),
        ])
    }

    fn accessibility_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let controls = Theme::current();
        let slider_width = controls.layout.form_control_width;
        let slider_height = controls.controls.height;
        let larger_window_buttons = locale.text("Larger Window Buttons", "ウィンドウボタンを大きくする");
        let show_button_boundaries = locale.text("Show Button Boundaries", "ボタンの輪郭を表示");
        let interface_scale = locale.text("Interface Scale", "表示倍率");
        let text_size = locale.text("Text Size", "文字サイズ");
        let reduce_motion = locale.text("Reduce Motion", "アニメーションを減らす");
        let show_focus_feedback = locale.text("Show Keyboard Focus Information", "キーボードフォーカスの情報を表示");
        use viewkit::appearance::AccessibilityPreset;
        let preset = |index: usize, title: &'static str, values: AccessibilityPreset| {
            let size = values.font_size;
            let scale = values.ui_scale;
            let prominent = self.prominent_window_controls.clone();
            let boundaries = self.show_button_boundaries.clone();
            let focus = self.show_focus_feedback.clone();
            let contrast = self.high_contrast.clone();
            let targets = self.large_targets.clone();
            let motion = self.reduced_motion.clone();
            let ui = self.ui_scale.clone();
            let font = self.font_size.clone();
            let enhanced = values.emphasize_controls;
            let touch = values.simplify_interaction;
            let active = [prominent.get(), boundaries.get(), focus.get(), contrast.get()]
                .iter().all(|value| *value == enhanced)
                && targets.get() == touch && motion.get() == touch
                && ui.get() == scale && font.get() == size;
            Button::with_interaction_and_label(self.preset_buttons[index].clone(), title)
                .style(if active { ButtonStyle::Primary } else { ButtonStyle::Standard })
                .accessibility_selected(active)
                .on_click(move || {
                    prominent.set(enhanced);
                    boundaries.set(enhanced);
                    focus.set(enhanced);
                    contrast.set(enhanced);
                    targets.set(touch);
                    motion.set(touch);
                    ui.set(scale);
                    font.set(size);
                })
        };
        let contrast = locale.text("Increase Contrast", "コントラストを上げる");
        let targets = locale.text("Larger Targets", "操作領域を広げる");
        Self::page(vec![
            Self::group(locale.text("Presets", "プリセット"), vec![
                HStack::new().gap(StackGap::Small)
                    .child(preset(0, locale.text("Standard", "標準"), AccessibilityPreset::STANDARD))
                    .child(preset(1, locale.text("Visibility", "見やすさ"), AccessibilityPreset::VISIBILITY))
                    .child(preset(2, locale.text("Interaction", "操作しやすさ"), AccessibilityPreset::INTERACTION))
                    .into_stack_child().flex_shrink(0.0),
            ]),
            Self::group(
                locale.text("Buttons", "ボタン"),
                vec![
                    Self::setting_row(
                        larger_window_buttons,
                        locale.text("Make minimize, maximize, and close easier to see and click.", "最小化・最大化・閉じるボタンを拡大します。"),
                        self.switch(
                            "prominent-window-controls",
                            self.prominent_window_controls.binding(),
                        )
                        .accessibility_label(larger_window_buttons),
                    ),
                    Self::setting_row(
                        show_button_boundaries,
                        locale.text("Outline buttons even when the pointer is away.", "ポインタを重ねていないときも輪郭を表示します。"),
                        self.switch("show-button-boundaries", self.show_button_boundaries.binding())
                            .accessibility_label(show_button_boundaries),
                    ),
                ],
            ),
            Self::group(
                locale.text("Display", "画面表示"),
                vec![
                    Self::setting_row(contrast,
                        locale.text("Emphasize text and outlines.", "文字と境界線を強調します。"),
                        self.switch("high-contrast", self.high_contrast.binding()).accessibility_label(contrast)),
                    Self::setting_row(targets,
                        locale.text("Use larger controls for touch.", "タッチしやすい大きさにします。"),
                        self.switch("large-targets", self.large_targets.binding()).accessibility_label(targets)),
                    Self::setting_row(
                        interface_scale,
                        format!(
                            "{:.0}% · {}",
                            self.ui_scale.get() * 100.0,
                            locale.text("Resize text and controls together.", "文字と操作部品をまとめて拡大・縮小します。"),
                        ),
                        self.slider("ui_scale", self.ui_scale.binding())
                            .range(viewkit::appearance::UI_SCALE_RANGE)
                            .step(viewkit::appearance::UI_SCALE_STEP)
                            .accessibility_label(interface_scale)
                            .frame(slider_width, slider_height),
                    ),
                    Self::setting_row(
                        text_size,
                        format!("{:.0} px · {}", self.font_size.get(),
                            locale.text("Resize text in ViewKit apps.", "ViewKit アプリの文字サイズを変更します。")),
                        self.slider("font_size", self.font_size.binding())
                            .range(viewkit::appearance::FONT_SIZE_RANGE)
                            .step(viewkit::appearance::FONT_SIZE_STEP)
                            .accessibility_label(text_size)
                            .frame(slider_width, slider_height),
                    ),
                ],
            ),
            Self::group(
                locale.text("Motion", "アニメーション"),
                vec![Self::setting_row(
                    reduce_motion,
                    locale.text("Show changes immediately in ViewKit controls and menus.", "ボタンやメニューをすぐに切り替えます。"),
                    self.switch("reduce-motion", self.reduced_motion.binding())
                        .accessibility_label(reduce_motion),
                )],
            ),
            Self::group(
                locale.text("Keyboard Focus", "キーボードフォーカス"),
                vec![Self::setting_row(
                    show_focus_feedback,
                    locale.text(
                        "Show the focused control's name and state in the status bar.",
                        "フォーカスがある操作部品の名前と状態をステータスバーに表示します。",
                    ),
                    self.switch("show-focus-feedback", self.show_focus_feedback.binding())
                        .accessibility_label(show_focus_feedback),
                )],
            ),
        ])
    }

    fn input_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let shortcut_status = self.status.clone();
        Self::page(vec![
            Self::group(
                locale.text("Keyboard", "キーボード"),
                vec![
                    Self::setting_row(
                        locale.text("Keyboard Layout", "キーボード配列"),
                        locale.text("Layout used for physical keyboard input", "物理キーボードで使用するキー配列"),
                        self.segments("keyboard_layout", self.keyboard_layout.binding())
                            .item(0, locale.text("US", "米国"))
                            .item(1, locale.text("Japanese", "日本語"))
                            .item(2, locale.text("British", "英国"))
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Repeat Delay", "キーリピート開始までの時間"),
                        locale.text("Delay before a held key starts repeating", "キーを押し続けてから繰り返し入力が始まるまでの時間"),
                        self.slider("repeat_delay", self.repeat_delay.binding())
                            .range(0.2..=1.5)
                            .step(0.1)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Repeat Rate", "キーリピート速度"),
                        locale.text("Speed of repeated key input", "繰り返し入力の速さ"),
                        self.slider("repeat_rate", self.repeat_rate.binding())
                            .range(5.0..=60.0)
                            .step(1.0)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Shortcuts", "ショートカット"),
                        locale.text("Configure system keyboard shortcuts", "システムのキーボードショートカットを設定"),
                        Button::new(locale.text("Open", "開く"))
                            .size(ButtonSize::Small)
                            .style(ButtonStyle::Standard)
                            .on_click(move || {
                                shortcut_status.set(locale.text(
                                    "Shortcut editing is not available yet.", "ショートカットの変更はまだ利用できません。",
                                ).into());
                            }),
                    ),
                ],
            ),
            Self::group(
                locale.text("Pointer", "ポインタ"),
                vec![
                    Self::setting_row(
                        locale.text("Mouse Speed", "ポインタの速度"),
                        locale.text("Pointer movement speed", "マウスを動かしたときのポインタの速さ"),
                        self.slider("mouse_speed", self.mouse_speed.binding())
                            .range(0.25..=3.0)
                            .step(0.05)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("Natural Scrolling", "ナチュラルスクロール"),
                        locale.text("Move content in the same direction as your fingers", "指の動きと同じ方向に内容をスクロール"),
                        self.switch("natural_scrolling", self.natural_scrolling.binding()),
                    ),
                    Self::setting_row(
                        locale.text("Tap to Click", "タップでクリック"),
                        locale.text("Use a touchpad tap as a primary click", "タッチパッドをタップしてクリック"),
                        self.switch("touchpad_tap", self.touchpad_tap.binding()),
                    ),
                ],
            ),
        ])
    }

    fn notifications_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        if !self.notifications_loaded.replace(true) {
            match mochi_user_platform::workspace::notification_settings() {
                Ok(settings) => {
                    self.notification_focus_enabled
                        .set_if_changed(settings.focus_enabled);
                    self.notification_disabled_bundle_ids
                        .set_if_changed(settings.disabled_bundle_ids);
                }
                Err(error) => {
                    let message = locale.text("Unable to load notification settings:", "通知設定を読み込めませんでした。");
                    self.status.set(format!("{message} {error:?}"));
                }
            }
        }

        let focus_enabled = self.notification_focus_enabled.clone();
        let focus_mode = locale.text("Focus Mode", "集中モード");
        let focus_switch = NotificationPreferenceSwitch {
            control: self.switch("notification-focus", focus_enabled.binding()).accessibility_label(focus_mode),
            enabled: focus_enabled,
            target: NotificationSwitchTarget::Focus,
            status: self.status.clone(),
            locale,
        };
        let mut application_rows = Vec::new();
        let disabled = self.notification_disabled_bundle_ids.get();
        for application in self.applications.get(load_applications).and_then(Result::ok).unwrap_or_default() {
            let enabled = State::new(!disabled.contains(&application.bundle_id));
            application_rows.push(Self::setting_row(
                application.name.clone(),
                application.bundle_id.clone(),
                NotificationPreferenceSwitch {
                    control: self.switch(
                        format!("notification:{}", application.bundle_id),
                        enabled.binding(),
                    ).accessibility_label(application.name),
                    enabled,
                    target: NotificationSwitchTarget::Application {
                        bundle_id: application.bundle_id,
                        disabled_bundle_ids: self.notification_disabled_bundle_ids.clone(),
                    },
                    status: self.status.clone(),
                    locale,
                },
            ));
        }
        if application_rows.is_empty() {
            application_rows.push(Self::value_row(
                locale.text("Applications", "アプリケーション"),
                locale.text("Installed applications will appear here", "インストール済みのアプリがここに表示されます"),
                locale.text("No applications installed", "インストール済みのアプリはありません"),
            ));
        }

        Self::page(vec![
            Self::group(
                locale.text("Focus", "集中モード"),
                vec![Self::setting_row(
                    focus_mode,
                    locale.text("Keep notifications in Notification Center without showing banners", "バナーを表示せず、通知センターに通知を残します"),
                    focus_switch,
                )],
            ),
            Self::group(locale.text("Application Notifications", "アプリの通知"), application_rows),
        ])
    }

    fn network_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        if !self.network_loaded.replace(true) {
            let host = wifi::status().unwrap_or_default();
            self.wifi_enabled.set(host.enabled);
            self.wifi_status.set(host);
        }
        let service_available = network_service_available();
        let static_enabled = self.network_mode.get() == 1;
        let proxy_enabled = self.proxy_enabled.get();
        let host = self.wifi_status.get();
        let networks = self.wifi_networks.get();
        let selected = self
            .wifi_selected
            .get()
            .min(networks.len().saturating_sub(1));
        let was_enabled = host.enabled;

        let enabled_state = self.wifi_enabled.clone();
        let host_state = self.wifi_status.clone();
        let operation_status = self.status.clone();
        let enable_wifi = Button::new(if was_enabled { locale.text("Turn Off", "オフにする") } else { locale.text("Turn On", "オンにする") })
            .size(ButtonSize::Small)
            .style(ButtonStyle::Standard)
            .enabled(host.available)
            .on_click(move || {
                let enabled = !was_enabled;
                match wifi::set_enabled(enabled).and_then(|()| wifi::status()) {
                    Ok(updated) => {
                        enabled_state.set(updated.enabled);
                        host_state.set(updated);
                        operation_status.set(if enabled {
                            String::from(locale.text("Wi-Fi enabled.", "Wi-Fi をオンにしました。"))
                        } else {
                            String::from(locale.text("Wi-Fi disabled.", "Wi-Fi をオフにしました。"))
                        });
                    }
                    Err(error) => operation_status.set(locale.problem("Unable to change Wi-Fi:", "Wi-Fi を切り替えられませんでした。", error)),
                }
            });

        let networks_state = self.wifi_networks.clone();
        let refreshed_host = self.wifi_status.clone();
        let refresh_status = self.status.clone();
        let refresh = Button::new(locale.text("Scan", "検索"))
            .size(ButtonSize::Small)
            .style(ButtonStyle::Standard)
            .enabled(host.available && host.enabled)
            .on_click(move || match wifi::scan() {
                Ok(found) => {
                    let count = found.len();
                    networks_state.set(found);
                    if let Ok(status) = wifi::status() {
                        refreshed_host.set(status);
                    }
                    let amount = locale.quantity(count, ("Wi-Fi network", "Wi-Fi networks"), "件");
                    refresh_status.set(match locale {
                        Locale::English => format!("Found {amount}."),
                        Locale::Japanese => format!("Wi-Fi ネットワークが{amount}見つかりました。"),
                    });
                }
                Err(error) => refresh_status.set(locale.problem("Unable to scan Wi-Fi:", "Wi-Fi ネットワークを検索できませんでした。", error)),
            });

        let mut network_rows = Vec::new();
        if networks.is_empty() {
            network_rows.push(Self::value_row(
                locale.text("No networks", "ネットワークが見つかりません"),
                locale.text("Select Scan to search for nearby Wi-Fi networks", "「検索」で近くの Wi-Fi ネットワークを探します"),
                "",
            ));
        } else {
            for (index, network) in networks.iter().enumerate() {
                let selection = self.wifi_selected.clone();
                let password = self.wifi_password.clone();
                let detail = format!(
                    "{} · {} {} dBm",
                    if network.secured { locale.text("Secured", "保護あり") } else { locale.text("Open", "保護なし") },
                    locale.text("signal", "信号強度"),
                    network.signal
                );
                network_rows.push(
                    Button::new(network.ssid.clone())
                        .content(
                            Padding::symmetric(0.0, Theme::current().spacing.small).content(
                                HStack::new()
                                    .alignment(StackAlignment::Center)
                                    .distribution(StackDistribution::SpaceBetween)
                                    .child(
                                        VStack::new()
                                            .alignment(StackAlignment::Stretch)
                                            .gap(StackGap::None)
                                            .child(
                                                Text::styled(network.ssid.clone(), TextRole::Label)
                                                    .weight(600),
                                            )
                                            .child(Self::secondary(detail)),
                                    )
                                    .child(
                                        Text::styled(
                                            if network.secured { locale.text("Protected", "保護あり") } else { locale.text("Open", "保護なし") },
                                            TextRole::Caption,
                                        )
                                        .color(Theme::current().colors.text_secondary),
                                    ),
                            ),
                        )
                        .style(if index == selected {
                            ButtonStyle::Standard
                        } else {
                            ButtonStyle::Ghost
                        })
                        .alignment(ZStackAlignment::Leading)
                        .on_click(move || {
                            selection.set(index);
                            password.set(String::new());
                        })
                        .height(Theme::current().layout.top_bar_height),
                );
            }
        }

        let selected_network = networks.get(selected).cloned();
        let connect_networks = self.wifi_networks.clone();
        let connect_selection = self.wifi_selected.clone();
        let connect_password = self.wifi_password.clone();
        let connected_host = self.wifi_status.clone();
        let connect_status = self.status.clone();
        let connect = Button::new(locale.text("Connect", "接続"))
            .size(ButtonSize::Small)
            .style(ButtonStyle::Standard)
            .enabled(selected_network.is_some())
            .on_click(move || {
                let available = connect_networks.get();
                let index = connect_selection.get();
                let Some(network) = available.get(index) else {
                    connect_status.set(String::from(locale.text("Select a Wi-Fi network.", "Wi-Fi ネットワークを選択してください。")));
                    return;
                };
                let password = connect_password.get();
                if network.secured && !(8..=63).contains(&password.len()) {
                    connect_status.set(String::from(locale.text("Wi-Fi passwords must be 8 to 63 bytes.", "Wi-Fi のパスワードは8〜63バイトで入力してください。")));
                    return;
                }
                match wifi::connect(network, &password) {
                    Ok(()) => {
                        connect_password.set(String::new());
                        if let Ok(status) = wifi::status() {
                            connected_host.set(status);
                        }
                        connect_status.set(match locale {
                            Locale::English => format!("Connecting to {}.", network.ssid),
                            Locale::Japanese => format!("{} に接続しています。", network.ssid),
                        });
                    }
                    Err(error) => connect_status.set(locale.problem("Unable to connect:", "接続できませんでした。", error)),
                }
            });

        let disconnected_host = self.wifi_status.clone();
        let disconnect_status = self.status.clone();
        let disconnect = Button::new(locale.text("Disconnect", "切断"))
            .size(ButtonSize::Small)
            .style(ButtonStyle::Standard)
            .enabled(host.connected)
            .on_click(move || match wifi::disconnect() {
                Ok(()) => {
                    if let Ok(status) = wifi::status() {
                        disconnected_host.set(status);
                    }
                    disconnect_status.set(String::from(locale.text("Wi-Fi disconnected.", "Wi-Fi を切断しました。")));
                }
                Err(error) => disconnect_status.set(locale.problem("Unable to disconnect:", "接続を切断できませんでした。", error)),
            });

        let password_control: StackChild = if selected_network
            .as_ref()
            .is_some_and(|network| network.secured)
        {
            TextField::new(self.wifi_password.binding())
                .placeholder(locale.text("Wi-Fi password", "Wi-Fi のパスワード"))
                .secure(true)
                .frame(
                    Theme::current().layout.form_control_width,
                    Theme::current().layout.large_control_height,
                )
        } else {
            Self::secondary(locale.text("No password required", "パスワードは不要です")).into_stack_child()
        };
        Self::page(vec![
            Self::group(
                locale.text("Connections", "接続"),
                vec![
                    Self::setting_row(
                        "Ethernet",
                        locale.text("Wired network connection", "有線ネットワーク接続"),
                        self.switch("ethernet_enabled", self.ethernet_enabled.binding()),
                    ),
                    Self::setting_row(
                        "Wi-Fi",
                        if host.available {
                            locale.text("Wireless networking is managed by mBoot", "mBoot が無線ネットワークを管理します")
                        } else {
                            locale.text("No supported wireless adapter was detected", "対応する無線アダプターが見つかりません")
                        },
                        HStack::new()
                            .alignment(StackAlignment::Center)
                            .gap(StackGap::Small)
                            .child(refresh)
                            .child(enable_wifi),
                    ),
                    Self::value_row(
                        locale.text("Connection Status", "接続状況"),
                        "",
                        if host.connected {
                            match locale {
                                Locale::English => format!("Connected to {}", host.ssid),
                                Locale::Japanese => format!("{} に接続中", host.ssid),
                            }
                        } else if host.available && host.enabled {
                            String::from(locale.text("Not connected", "未接続"))
                        } else {
                            String::from(locale.text("Unavailable", "利用できません"))
                        },
                    ),
                    Self::value_row(
                        locale.text("Host Interface", "ホストのインターフェース"),
                        locale.text("mBoot wireless interface", "mBoot の無線インターフェース"),
                        if host.interface.is_empty() {
                            locale.text("Unavailable", "利用できません")
                        } else {
                            &host.interface
                        },
                    ),
                    Self::value_row(
                        locale.text("Host IP Address", "ホストの IP アドレス"),
                        locale.text("Address used by QEMU user networking", "QEMU のユーザーネットワークで使うアドレス"),
                        if host.address.is_empty() {
                            locale.text("Not assigned", "割り当てなし")
                        } else {
                            &host.address
                        },
                    ),
                ],
            ),
            Self::group(locale.text("Wi-Fi Networks", "Wi-Fi ネットワーク"), network_rows),
            Self::group(
                locale.text("Selected Network", "選択中のネットワーク"),
                vec![
                    Self::setting_row(
                        locale.text("Network", "ネットワーク"),
                        locale.text("Access point selected above", "一覧で選択したアクセスポイント"),
                        Text::styled(
                            selected_network
                                .as_ref()
                                .map(|network| network.ssid.as_str())
                                .unwrap_or(locale.text("None", "未選択")),
                            TextRole::Caption,
                        ),
                    ),
                    Self::setting_row(locale.text("Password", "パスワード"), locale.text("Stored only by mBoot", "mBoot のみに保存します"), password_control),
                    Self::setting_row(
                        locale.text("Connection", "接続操作"),
                        locale.text("Connect or disconnect the selected network", "選択したネットワークに接続・切断"),
                        HStack::new()
                            .alignment(StackAlignment::Center)
                            .gap(StackGap::Small)
                            .child(disconnect)
                            .child(connect),
                    ),
                ],
            ),
            Self::group(
                locale.text("IP & DNS", "IP と DNS"),
                vec![
                    Self::setting_row(
                        locale.text("Configuration", "設定方式"),
                        if service_available {
                            locale.text("mochiOS guest network configuration", "mochiOS のネットワーク設定")
                        } else {
                            locale.text("network.service is unavailable", "ネットワークサービスが利用できません")
                        },
                        self.segments("network_mode", self.network_mode.binding())
                            .item(0, "DHCP")
                            .item(1, locale.text("Static", "手動"))
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("IP Address", "IP アドレス"),
                        locale.text("IPv4 address for this interface", "このインターフェースの IPv4 アドレス"),
                        TextField::new(self.ip_address.binding())
                            .placeholder("0.0.0.0")
                            .enabled(static_enabled)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().layout.large_control_height,
                            ),
                    ),
                    Self::setting_row(
                        locale.text("DNS Server", "DNS サーバー"),
                        locale.text("Resolver used for domain names", "ドメイン名を解決するサーバー"),
                        TextField::new(self.dns_server.binding())
                            .placeholder("0.0.0.0")
                            .enabled(static_enabled)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().layout.large_control_height,
                            ),
                    ),
                ],
            ),
            Self::group(
                locale.text("Proxy", "プロキシ"),
                vec![
                    Self::setting_row(
                        locale.text("Use Proxy", "プロキシを使用"),
                        locale.text("Route HTTP and HTTPS traffic through a proxy", "HTTP と HTTPS の通信をプロキシ経由にする"),
                        self.switch("proxy_enabled", self.proxy_enabled.binding()),
                    ),
                    Self::setting_row(
                        locale.text("Proxy Address", "プロキシのアドレス"),
                        locale.text("Host and port", "ホスト名とポート"),
                        TextField::new(self.proxy.binding())
                            .placeholder("proxy.example:8080")
                            .enabled(proxy_enabled)
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().layout.large_control_height,
                            ),
                    ),
                ],
            ),
        ])
    }

    fn security_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let status = self.security_status.snapshot();
        let unconfirmed = if status.is_some() {
            locale.text("Unavailable", "利用できません")
        } else {
            locale.text("Checking…", "確認中…")
        };
        let summary = status.unwrap_or_default();
        Self::page(vec![
            Self::group(
                locale.text("Certificates", "証明書"),
                vec![
                    Self::value_row(
                        locale.text("Developer Certificate", "開発者証明書"),
                        locale.text("Certificate used to sign applications", "アプリの署名に使用する証明書"),
                        locale.text("Managed by Kome", "Kome で管理"),
                    ),
                    Self::value_row(
                        locale.text("Installed Certificates", "インストール済みの証明書"),
                        "",
                        match summary.trust {
                            Some(true) => locale.text("Trust database installed", "信頼データベースを導入済み"),
                            Some(false) => locale.text("No trust snapshot", "信頼情報がありません"),
                            None => unconfirmed,
                        },
                    ),
                    Self::value_row(
                        locale.text("Revocation Status", "失効情報"),
                        "",
                        match summary.revocations {
                            Some(true) => locale.text("Database available", "データベースあり"),
                            Some(false) => locale.text("Unavailable", "利用できません"),
                            None => unconfirmed,
                        },
                    ),
                    Self::value_row(
                        locale.text("Trusted Root", "信頼されたルート証明書"),
                        "",
                        match summary.trust {
                            Some(true) => "mochiOS Root",
                            Some(false) => locale.text("Not installed", "未インストール"),
                            None => unconfirmed,
                        },
                    ),
                ],
            ),
            Self::group(
                locale.text("Application Security", "アプリのセキュリティ"),
                vec![
                    Self::value_row(
                        locale.text("Persistent Capabilities", "継続して許可された権限"),
                        locale.text("User-approved application capabilities", "ユーザーが許可したアプリの権限"),
                        summary.grants.map_or_else(|| unconfirmed.into(), |grants| {
                            locale.quantity(grants, ("grant", "grants"), "件")
                        }),
                    ),
                    Self::setting_row(
                        locale.text("Unsigned Applications", "署名のないアプリ"),
                        locale.text("Choose how unsigned applications are handled", "署名のないアプリの扱いを設定"),
                        self.segments("unsigned_policy", self.unsigned_policy.binding())
                            .item(0, locale.text("Deny", "拒否"))
                            .disabled_item(1, locale.text("Ask", "確認する"))
                            .frame(
                                Theme::current().layout.form_control_width,
                                Theme::current().controls.height,
                            ),
                    ),
                ],
            ),
            Self::group(
                locale.text("Security Events", "セキュリティイベント"),
                vec![Self::value_row(
                    locale.text("Event History", "イベント履歴"),
                    locale.text("Recorded security and policy decisions", "セキュリティとポリシーの判断記録"),
                    summary.events.map_or_else(|| unconfirmed.into(), |events| {
                        locale.quantity(events, ("event", "events"), "件")
                    }),
                )],
            ),
            Self::group(
                locale.text("Diagnostics & Privacy", "診断とプライバシー"),
                std::iter::once(self.privacy.view(locale).into_stack_child())
                    .chain([
                        Self::value_row(
                            locale.text("Crash Upload", "クラッシュレポートの送信"),
                            locale.text("Automatic reporting is disabled", "自動送信は停止中です"),
                            locale.text("Not sending", "送信していません"),
                        ),
                        Self::setting_row(
                            locale.text("Local Crash Reports", "保存されたクラッシュレポート"),
                            locale.text("View details, reopen an application, or export a report", "詳細の表示、アプリの再起動、レポートの書き出し"),
                            Button::new(locale.text("View Reports…", "レポートを表示…")).on_click({
                                let diagnostics = self.diagnostics.clone();
                                move || {
                                    diagnostics.history(locale);
                                    let _ = viewkit::request_new_window();
                                }
                            }),
                        ),
                    ])
                    .collect(),
            ),
        ])
    }

    fn application_icon(name: &str, icon: Option<ImageData>, size: f32) -> StackChild {
        if let Some(icon) = icon {
            Image::new(icon)
                .content_mode(ImageContentMode::Fit)
                .radius(CornerRadius::Small)
                .frame(size, size)
        } else {
            ApplicationPlaceholder::new(name).frame(size, size)
        }
    }

    fn applications_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let applications = match self.applications.get(load_applications) {
            Some(Ok(applications)) => applications,
            Some(Err(())) => return self.catalog_status(true),
            None => return self.catalog_status(false),
        };
        let icons = self.application_icons.get(load_application_icons)
            .and_then(Result::ok)
            .unwrap_or_default();
        let grants_text = fs::read_to_string(GRANTS_PATH).unwrap_or_default();
        let selected_index = self
            .selected_application
            .get()
            .min(applications.len().saturating_sub(1));
        let query = self.application_search.get().trim().to_ascii_lowercase();
        let with_grants = self.applications_with_grants.get();
        let mut rows = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::None);
        let mut visible = 0usize;
        for (index, application) in applications.iter().enumerate() {
            let grant_count = application_grants(&grants_text, &application.executable).len();
            if !matches_application_filter(&application.name, &application.bundle_id, &query, with_grants, grant_count) {
                continue;
            }
            let selection = self.selected_application.clone();
            let detail_open = self.application_detail_open.clone();
            let page_scroll = self.page_scroll.clone();
            let labels = VStack::new()
                .alignment(StackAlignment::Stretch)
                .gap(StackGap::None)
                .child(Text::styled(application.name.clone(), TextRole::Label).weight(600))
                .child(Self::secondary(application.developer.as_deref().unwrap_or(locale.text("Unknown developer", "開発元不明"))));
            rows = rows.child(
                Button::new(application.name.clone())
                    .content_padding(false)
                    .content(
                        Padding::symmetric(
                            Theme::current().spacing.medium,
                            Theme::current().spacing.small,
                        )
                        .content(
                            HStack::new()
                                .alignment(StackAlignment::Center)
                                .gap(StackGap::Small)
                                .child(Self::application_icon(
                                    &application.name,
                                    icons.get(&application.bundle_id).cloned(),
                                    Theme::current().controls.height,
                                ))
                                .child(labels.layout().flex_grow(1.0))
                                .child(Self::secondary(locale.quantity(
                                    grant_count, ("grant", "grants"), "件の権限",
                                )))
                                .child(
                                    Icon::new(SymbolName::ChevronRight)
                                        .size(Theme::current().layout.compact_icon_size),
                                ),
                        ),
                    )
                    .style(ButtonStyle::Ghost)
                    .alignment(ZStackAlignment::Leading)
                    .on_click(move || {
                        selection.set(index);
                        detail_open.set(true);
                        page_scroll.reset();
                    })
                    .height(Theme::current().layout.settings_description_row_height)
                    .flex_shrink(0.0),
            );
            visible += 1;
        }
        if visible == 0 {
            let message = if with_grants && query.is_empty() {
                locale.text("No applications with grants", "権限が付与されたアプリはありません")
            } else {
                locale.text("No matching applications", "該当するアプリはありません")
            };
            rows = rows.child(Self::secondary(message));
        }

        let details: StackChild = if let Some(application) = applications.get(selected_index) {
            let grants = application_grants(&grants_text, &application.executable);
            let executable = application.executable.clone();
            let app_name = application.name.clone();
            let status = self.status.clone();
            let revoke = Button::new(locale.text("Revoke All", "すべて取り消す"))
                .size(ButtonSize::Small)
                .style(ButtonStyle::Standard)
                .enabled(!grants.is_empty())
                .on_click(move || {
                    status.set(match revoke_application_grants(&executable) {
                        Ok(count) => {
                            let amount = locale.quantity(count, ("grant", "grants"), "件");
                            match locale {
                                Locale::English => format!("Revoked {amount} for {app_name}."),
                                Locale::Japanese => format!("{app_name} の権限を{amount}取り消しました。"),
                            }
                        }
                        Err(error) => locale.problem("Unable to revoke capabilities:", "権限を取り消せませんでした。", error),
                    });
                });
            let mut grant_rows = Vec::new();
            if grants.is_empty() {
                grant_rows.push(Self::value_row(locale.text("Capabilities", "権限"), "", locale.text("No persistent grants", "継続して許可された権限はありません")));
            } else {
                for capability in grants {
                    grant_rows.push(Self::value_row(capability, "", locale.text("Granted", "許可済み")));
                }
            }
            grant_rows.push(Self::setting_row(
                locale.text("Revoke Capabilities", "権限を取り消す"),
                locale.text("Remove every persistent grant for this application", "このアプリに継続して許可した権限をすべて取り消す"),
                revoke,
            ));
            VStack::new()
                .alignment(StackAlignment::Stretch)
                .gap(StackGap::ExtraLarge)
                .child(
                    HStack::new()
                        .alignment(StackAlignment::Center)
                        .gap(StackGap::Medium)
                        .child(Self::application_icon(
                            &application.name,
                            icons.get(&application.bundle_id).cloned(),
                            Theme::current().spacing.triple_extra_large,
                        ))
                        .child(
                            VStack::new()
                                .alignment(StackAlignment::Stretch)
                                .gap(StackGap::None)
                                .child(Text::styled(application.name.clone(), TextRole::TitleSmall))
                                .child(Self::secondary(application.bundle_id.clone()))
                                .child(Self::secondary(application.developer.as_deref().unwrap_or(locale.text("Unknown developer", "開発元不明")))),
                        ),
                )
                .child(Self::group(locale.text("Capabilities", "権限"), grant_rows))
                .into_stack_child()
                .flex_shrink(0.0)
        } else {
            Self::secondary(locale.text("No applications installed", "インストール済みのアプリはありません")).into_stack_child()
        };

        if self.application_detail_open.get() {
            let open = self.application_detail_open.clone();
            let scroll = self.page_scroll.clone();
            return Box::new(
                VStack::new()
                    .alignment(StackAlignment::Stretch)
                    .gap(StackGap::Large)
                    .child(
                        HStack::new().child(
                            Button::new(locale.text("All Applications", "すべてのアプリ"))
                                .content(
                                    HStack::new()
                                        .gap(StackGap::Small)
                                        .child(
                                            Icon::new(SymbolName::ChevronLeft)
                                                .size(Theme::current().layout.compact_icon_size),
                                        )
                                        .child(Text::label(locale.text("All Applications", "すべてのアプリ"))),
                                )
                                .style(ButtonStyle::Ghost)
                                .size(ButtonSize::Small)
                                .on_click(move || {
                                    open.set(false);
                                    scroll.reset();
                                }),
                        ),
                    )
                    .child(details),
            );
        }
        let scroll = self.page_scroll.clone();
        Box::new(
            VStack::new()
                .alignment(StackAlignment::Stretch)
                .gap(StackGap::Large)
                .child(
                    VStack::new()
                        .alignment(StackAlignment::Stretch)
                        .gap(StackGap::ExtraSmall)
                        .child(
                            TextField::with_interaction(self.application_search_interaction.clone())
                                .with_binding(self.application_search.binding())
                                .notify_binding_changes()
                                .placeholder(locale.text("Search Applications", "アプリを検索"))
                                .leading_symbol(SymbolName::Search)
                                .height(Theme::current().controls.height),
                        )
                        .child(HStack::new().child(
                            Chip::filter(
                                locale.text("With grants only", "権限があるアプリのみ"),
                                self.applications_with_grants.binding(),
                            )
                            .with_interaction(self.application_filter_interaction.clone())
                            .on_click(move || scroll.reset()),
                        )),
                )
                .child(Self::group(
                    locale.text("Installed Applications", "インストール済みのアプリ"),
                    vec![rows.into_stack_child()],
                )),
        )
    }

    fn default_apps_page(&self) -> Box<dyn View + 'static> {
        let locale = self.locale();
        let applications = match self.applications.get(load_applications) {
            Some(Ok(applications)) => applications,
            Some(Err(())) => return self.catalog_status(true),
            None => return self.catalog_status(false),
        };
        let associations = file_association_handlers(&applications);
        let defaults = if associations.is_empty() {
            Some(Ok(FileDefaults::new()))
        } else {
            let extensions = associations.keys().cloned().collect::<Vec<_>>();
            self.file_defaults.get(move || Ok(extensions.into_iter()
                .filter_map(|extension| {
                    resolve_default_application(&extension).ok().map(|value| (extension, value))
                })
                .collect()))
        };
        let mut rows = Vec::new();
        for (extension, handlers) in associations {
            let current = match &defaults {
                None => locale.text("Checking…", "確認中…"),
                Some(Err(())) => locale.text("Unavailable", "取得できません"),
                Some(Ok(values)) => match values.get(&extension) {
                    Some(None) => locale.text("Not set", "未設定"),
                    Some(Some(bundle_id)) => handlers.iter()
                        .find(|handler| &handler.bundle_id == bundle_id)
                        .map(|handler| handler.name.as_str())
                        .unwrap_or_else(|| locale.text("Unavailable", "取得できません")),
                    None => locale.text("Unavailable", "取得できません"),
                },
            };
            let mut picker = Picker::new(current)
                .radius(CornerRadius::Small)
                .enabled(defaults.is_some());
            for handler in handlers {
                let extension = extension.clone();
                let bundle_id = handler.bundle_id;
                let defaults = self.file_defaults.result.clone();
                let status = self.status.clone();
                picker = picker.option(handler.name, move || {
                    match set_default_application(&extension, &bundle_id) {
                        Ok(()) => {
                            let mut updated = defaults.get().and_then(Result::ok).unwrap_or_default();
                            updated.insert(extension.clone(), Some(bundle_id.clone()));
                            defaults.set(Some(Ok(updated)));
                            status.set(match locale {
                                Locale::English => format!(".{extension} files will now open with the selected application."),
                                Locale::Japanese => format!("今後、.{extension} ファイルは選択したアプリで開きます。"),
                            });
                        }
                        Err(error) => {
                            status.set(locale.problem("Unable to change the default application:", "既定のアプリを変更できませんでした。", error))
                        }
                    }
                });
            }
            rows.push(Self::setting_row(
                format!(".{extension}"),
                locale.text("Default application", "既定のアプリ"),
                picker.frame(
                    Theme::current().layout.form_control_width,
                    Theme::current().controls.height,
                ),
            ));
        }
        if rows.is_empty() {
            rows.push(Self::value_row(
                locale.text("File Associations", "ファイルの関連付け"),
                locale.text("Install an application that declares supported document types", "対応するファイルの種類を宣言したアプリをインストールしてください"),
                locale.text("No supported file types", "対応するファイルの種類がありません"),
            ));
        }
        Self::page(vec![Self::group(locale.text("File Types", "ファイルの種類"), rows)])
    }

    fn catalog_status(&self, unavailable: bool) -> Box<dyn View> {
        let locale = self.locale();
        let message = if unavailable {
            locale.text("Could not read installed applications.", "インストール済みのアプリを読み込めませんでした。")
        } else {
            locale.text("Reading installed applications…", "インストール済みのアプリを読み込み中…")
        };
        Box::new(Self::secondary(message))
    }

    fn current_preferences(&self) -> Preferences {
        Preferences {
            device_name: self.device_name.get(),
            language: self.language.get(),
            region: self.region.get(),
            timezone: self.timezone.get(),
            automatic_time: self.automatic_time.get(),
            appearance: self.appearance.get(),
            design_system: self.design_system.get(),
            symbols: self.symbols.get(),
            reduced_motion: self.reduced_motion.get(),
            prominent_window_controls: self.prominent_window_controls.get(),
            show_button_boundaries: self.show_button_boundaries.get(),
            large_targets: self.large_targets.get(),
            high_contrast: self.high_contrast.get(),
            dock_always_visible: self.dock_always_visible.get(),
            show_focus_feedback: self.show_focus_feedback.get(),
            accent: self.accent.get(),
            wallpaper: self.wallpaper.get(),
            ui_scale: self.ui_scale.get(),
            font_size: self.font_size.get(),
            keyboard_layout: self.keyboard_layout.get(),
            repeat_delay: self.repeat_delay.get(),
            repeat_rate: self.repeat_rate.get(),
            mouse_speed: self.mouse_speed.get(),
            natural_scrolling: self.natural_scrolling.get(),
            touchpad_tap: self.touchpad_tap.get(),
            ethernet_enabled: self.ethernet_enabled.get(),
            wifi_enabled: self.wifi_enabled.get(),
            network_mode: self.network_mode.get(),
            ip_address: self.ip_address.get(),
            dns_server: self.dns_server.get(),
            proxy: self.proxy.get(),
            proxy_enabled: self.proxy_enabled.get(),
            auto_login: self.auto_login.get(),
            auto_login_user: self.auto_login_user.get(),
            unsigned_policy: self.unsigned_policy.get(),
            diagnostics_enabled: self.diagnostics_enabled.get(),
            diagnostics_consent: self.diagnostics_enabled.get() && self.diagnostics_consent.get(),
        }
    }
}

impl Drop for SettingsApp {
    fn drop(&mut self) {
        let snapshot = self.current_preferences();
        let persisted = self.autosave.borrow().persisted.clone();
        if snapshot != persisted {
            if let Err(error) = snapshot.save_changed(&persisted) {
                let _ = writeln!(std::io::stderr(), "Unable to save settings on close: {error}");
            }
        }
    }
}

impl SettingsApp {
    fn from_preferences(preferences: Preferences) -> Self {
        Self {
            diagnostics: diagnostics::Controller::new(),
            privacy: privacy::Controller::new(Locale::from_preference(&preferences.language)),
            security_status: SecurityStatus::new(),
            security_visible: Cell::new(false),
            switch_interactions: RefCell::new(BTreeMap::new()),
            slider_interactions: RefCell::new(BTreeMap::new()),
            segment_interactions: RefCell::new(BTreeMap::new()),
            autosave: Rc::new(RefCell::new(AutosaveState {
                persisted: preferences.clone(),
                pending: None,
                failed: None,
            })),
            users_loaded: Cell::new(false),
            network_loaded: Cell::new(false),
            notifications_loaded: Cell::new(false),
            section: State::new(Section::General.index()),
            section_interactions: std::array::from_fn(|_| ButtonInteractionState::new()),
            search: State::new(String::new()),
            search_interaction: TextFieldInteractionState::new(),
            status: State::new(String::new()),
            status_action: ButtonInteractionState::new(),
            users: State::new(Vec::new()),
            selected_user: State::new(0),
            new_name: State::new(String::new()),
            new_display_name: State::new(String::new()),
            new_user_password: State::new(String::new()),
            password: TextFieldInteractionState::new(),
            current_password: TextFieldInteractionState::new(),
            own_uid: State::new(None),
            auto_login: State::new(preferences.auto_login),
            auto_login_user: State::new(preferences.auto_login_user),
            device_name: State::new(preferences.device_name),
            language: State::new(preferences.language),
            region: State::new(preferences.region),
            timezone: State::new(preferences.timezone),
            automatic_time: State::new(preferences.automatic_time),
            appearance: State::new(preferences.appearance),
            design_system: State::new(preferences.design_system),
            symbols: State::new(preferences.symbols),
            reduced_motion: State::new(preferences.reduced_motion),
            prominent_window_controls: State::new(preferences.prominent_window_controls),
            show_button_boundaries: State::new(preferences.show_button_boundaries),
            large_targets: State::new(preferences.large_targets),
            high_contrast: State::new(preferences.high_contrast),
            preset_buttons: Default::default(),
            dock_always_visible: State::new(preferences.dock_always_visible),
            show_focus_feedback: State::new(preferences.show_focus_feedback),
            accent: State::new(preferences.accent),
            wallpaper: State::new(preferences.wallpaper),
            ui_scale: State::new(preferences.ui_scale),
            font_size: State::new(preferences.font_size),
            keyboard_layout: State::new(preferences.keyboard_layout),
            repeat_delay: State::new(preferences.repeat_delay),
            repeat_rate: State::new(preferences.repeat_rate),
            mouse_speed: State::new(preferences.mouse_speed),
            natural_scrolling: State::new(preferences.natural_scrolling),
            touchpad_tap: State::new(preferences.touchpad_tap),
            ethernet_enabled: State::new(preferences.ethernet_enabled),
            wifi_enabled: State::new(preferences.wifi_enabled),
            wifi_status: State::new(wifi::WifiStatus::default()),
            wifi_networks: State::new(Vec::new()),
            wifi_selected: State::new(0),
            wifi_password: State::new(String::new()),
            network_mode: State::new(preferences.network_mode),
            ip_address: State::new(preferences.ip_address),
            dns_server: State::new(preferences.dns_server),
            proxy_enabled: State::new(preferences.proxy_enabled),
            proxy: State::new(preferences.proxy),
            unsigned_policy: State::new(preferences.unsigned_policy),
            diagnostics_enabled: State::new(preferences.diagnostics_enabled),
            diagnostics_consent: State::new(preferences.diagnostics_consent),
            notification_focus_enabled: State::new(false),
            notification_disabled_bundle_ids: State::new(Vec::new()),
            applications: CatalogRead::new(),
            application_icons: CatalogRead::new(),
            selected_application: State::new(0),
            application_detail_open: State::new(false),
            application_search: State::new(String::new()),
            application_search_interaction: TextFieldInteractionState::new(),
            applications_with_grants: State::new(false),
            application_filter_interaction: ButtonInteractionState::new(),
            file_defaults: CatalogRead::new(),
            page_scroll: ScrollState::new(),
            sidebar_scroll: ScrollState::new(),
        }
    }
}

impl App for SettingsApp {
    type Body = Box<dyn View + 'static>;

    fn new() -> Self {
        Self::from_preferences(Preferences::load())
    }

    fn window(&self) -> WindowOptions {
        WindowOptions::new(self.locale().text("Settings", "設定"))
            .size_profile(viewkit::app::WindowProfile::Workspace)
            .resizable(true)
    }

    fn body(&self, _context: &ViewContext) -> Self::Body {
        self.settings_view()
    }

    fn window_for(&self, window: viewkit::app::WindowId) -> WindowOptions {
        if window == viewkit::app::WindowId::PRIMARY {
            self.window()
        } else {
            self.diagnostics.window(self.locale())
        }
    }

    fn body_for(&self, window: viewkit::app::WindowId, context: &ViewContext) -> Self::Body {
        if window == viewkit::app::WindowId::PRIMARY {
            self.body(context)
        } else {
            self.diagnostics.view(self.locale())
        }
    }

    fn close_requested(&mut self) -> bool {
        let snapshot = self.current_preferences();
        self.autosave.borrow_mut().save(
            &snapshot, &self.status, &self.diagnostics_consent, Preferences::save_changed,
        )
    }

    fn close_requested_for_window(&mut self, window: viewkit::app::WindowId) -> bool {
        window != viewkit::app::WindowId::PRIMARY || self.close_requested()
    }
}

impl SettingsApp {
    fn settings_view(&self) -> Box<dyn View> {
        let section = Section::from_index(self.section.get());
        let security_visible = section == Section::Security;
        let was_security_visible = self.security_visible.replace(security_visible);
        if security_visible && !was_security_visible {
            self.security_status.refresh();
        }
        let page = match section {
            Section::Account => self.account_page(),
            Section::General => self.general_page(),
            Section::Appearance => self.appearance_page(),
            Section::Accessibility => self.accessibility_page(),
            Section::Input => self.input_page(),
            Section::Notifications => self.notifications_page(),
            Section::Network => self.network_page(),
            Section::Security => self.security_page(),
            Section::DefaultApps => self.default_apps_page(),
            Section::Applications => self.applications_page(),
        };
        let mut detail = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::None)
            .child(
                Scroll::new(self.page_scroll.clone())
                    .axis(ScrollAxis::Vertical)
                    .scrollbar(ScrollBarVisibility::Automatic)
                    .reserve_vertical_scrollbar_space()
                    .content(
                        ContentArea::pane(
                            VStack::new()
                                .alignment(StackAlignment::Stretch)
                                .gap(StackGap::ExtraLarge)
                                .child(self.detail_header())
                                .child(page),
                        )
                        .maximum_width(Theme::current().layout.content_max_width),
                    )
                    .layout()
                    .flex_grow(1.0)
                    .flex_shrink(1.0),
            );
        if !self.status.get().is_empty() {
            detail = detail.child(self.status_bar());
        }
        let theme = Theme::current();
        let preferred_sidebar = navigation_preferred_width(&theme, self.font_size.get());
        Box::new(SettingsLayer {
            content: NavigationSplitView::new(
                Scroll::new(self.sidebar_scroll.clone())
                    .axis(ScrollAxis::Vertical)
                    .reserve_vertical_scrollbar_space()
                    .content(self.sidebar()),
                detail,
            )
            .flexible_sidebar(
                theme.layout.compact_form_control_width,
                preferred_sidebar,
                preferred_sidebar,
            )
            .minimum_detail_width(theme.layout.form_width)
            .shows_divider(false),
            snapshot: self.current_preferences(),
            state: Rc::clone(&self.autosave),
            status: self.status.clone(),
            consent: self.diagnostics_consent.clone(),
            security: security_visible.then(|| self.security_status.clone()),
        })
    }
}

fn load_applications() -> Result<Vec<ApplicationInfo>, ()> {
    let catalog = DocumentIconResolver::new().map_err(|_| ())?;
    Ok(catalog.installed_applications().map(|application| {
        let view_extensions = application.document_roles()
            .filter(|roles| roles.bits() & AssociationRoles::VIEW.bits() != 0)
            .map(|_| application.document_extensions().iter()
                .filter(|extension| valid_extension(extension))
                .cloned().collect())
            .unwrap_or_default();
        ApplicationInfo {
            name: application.name().to_owned(),
            bundle_id: application.bundle_id().to_owned(),
            developer: application.vendor().map(str::to_owned),
            executable: application.executable().to_string_lossy().into_owned(),
            view_extensions,
        }
    }).collect())
}

fn load_application_icons() -> Result<BTreeMap<String, ImageData>, ()> {
    let catalog = DocumentIconResolver::new().map_err(|_| ())?;
    Ok(catalog.installed_applications().filter_map(|application| {
        let icon = application.icon().ok().flatten()?;
        let image = match icon.format {
            DocumentIconFormat::Svg => {
                let svg = SvgData::decode_isolated(icon.data()).ok()?;
                ImageData::from_svg(&svg, 72, 72).ok()?
            }
            DocumentIconFormat::Png => ImageData::thumbnail_from_bytes(icon.data(), 72, 72).ok()?,
        };
        Some((application.bundle_id().to_owned(), image))
    }).collect())
}

fn file_association_handlers(applications: &[ApplicationInfo]) -> BTreeMap<String, Vec<AssociationApplication>> {
    let mut handlers = BTreeMap::<_, Vec<AssociationApplication>>::new();
    for application in applications {
        for extension in &application.view_extensions {
            let options = handlers.entry(extension.clone()).or_default();
            if options.iter().any(|handler| handler.bundle_id == application.bundle_id) {
                continue;
            }
            options.push(AssociationApplication {
                name: application.name.clone(),
                bundle_id: application.bundle_id.clone(),
            });
        }
    }
    handlers
}

#[cfg(target_os = "mochios")]
fn resolve_default_application(extension: &str) -> Result<Option<String>, appcore::Error> {
    match appcore::document::resolve_default(extension, "", AssociationRoles::VIEW) {
        Ok(bundle_id) => Ok(Some(bundle_id)),
        Err(error) if error.system_code().map(|code| -code as u64) == Some(mochi_user_platform::syscall::ENOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(not(target_os = "mochios"))]
fn resolve_default_application(_extension: &str) -> Result<Option<String>, appcore::Error> {
    Ok(None)
}

#[cfg(target_os = "mochios")]
fn set_default_application(extension: &str, bundle_id: &str) -> Result<(), String> {
    appcore::document::set_default(extension, "", bundle_id, AssociationRoles::VIEW)
    .map_err(|error| format!("{error:?}"))
}

#[cfg(not(target_os = "mochios"))]
fn set_default_application(_extension: &str, _bundle_id: &str) -> Result<(), String> {
    Ok(())
}

fn valid_extension(extension: &str) -> bool {
    !extension.is_empty()
        && extension.len() <= 63
        && extension
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn matches_application_filter(
    name: &str, bundle_id: &str, query: &str, with_grants: bool, grant_count: usize,
) -> bool {
    (!with_grants || grant_count > 0)
        && (query.is_empty()
            || name.to_ascii_lowercase().contains(query)
            || bundle_id.to_ascii_lowercase().contains(query))
}

#[cfg(test)]
#[test]
fn applications_filter_combines_search_and_grants() {
    assert!(matches_application_filter("画面共有", "dev.mochios.share", "share", true, 1));
    assert!(matches_application_filter("画面共有", "dev.mochios.share", "画面", true, 1));
    assert!(!matches_application_filter("画面共有", "dev.mochios.share", "画面", true, 0));
    assert!(!matches_application_filter("画面共有", "dev.mochios.share", "files", true, 1));
    assert!(matches_application_filter("Files", "dev.mochios.files", "", false, 0));
}

fn application_grants(text: &str, executable: &str) -> Vec<String> {
    let mut grants = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('\t');
        if fields.next() != Some(executable) {
            continue;
        }
        let _digest = fields.next();
        let Some(capability) = fields.next() else {
            continue;
        };
        if !grants.iter().any(|candidate| candidate == capability) {
            grants.push(capability.to_owned());
        }
    }
    grants.sort();
    grants
}

fn revoke_application_grants(executable: &str) -> std::io::Result<usize> {
    let text = fs::read_to_string(GRANTS_PATH)?;
    let mut kept = String::new();
    let mut removed = 0usize;
    for line in text.lines() {
        if line.split('\t').next() == Some(executable) {
            removed += 1;
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    if removed != 0 {
        fs::write(GRANTS_PATH, kept)?;
    }
    Ok(removed)
}


struct ClockValue {
    locale: Locale,
    zone: TimeZone,
}

impl ClockValue {
    fn label(&self, elapsed: Duration) -> String {
        let Some(local) = self.zone.at(elapsed.as_secs()) else {
            return self.locale.text("Unavailable", "取得できません").into();
        };
        let date = self.locale.date(local.year, local.month, local.day);
        format!("{date} {:02}:{:02} {}", local.hour, local.minute, local.abbreviation)
    }

    fn until_next_minute(elapsed: Duration) -> Duration {
        Duration::from_secs(60 - elapsed.as_secs() % 60)
            - Duration::from_nanos(u64::from(elapsed.subsec_nanos()))
    }

    fn reading(&self) -> (Text, Duration) {
        let (label, delay) = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => (self.label(elapsed), Self::until_next_minute(elapsed)),
            Err(_) => (self.locale.text("Unavailable", "取得できません").into(), Duration::from_secs(60)),
        };
        let text = Text::styled(label, TextRole::Label)
            .alignment(TextAlignment::End)
            .tone(TextTone::Secondary);
        (text, delay)
    }
}

impl View for ClockValue {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.reading().0.measure(constraints, context)
    }

    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        let (text, delay) = self.reading();
        context.request_redraw_in_at(bounds, Instant::now() + delay);
        text.paint(bounds, context);
    }
}

fn network_service_available() -> bool {
    #[cfg(target_os = "mochios")]
    {
        return mochi_user_platform::process::find_by_name("network.service")
            .is_ok_and(|endpoint| endpoint != 0);
    }
    #[cfg(not(target_os = "mochios"))]
    false
}

fn main() -> Result<(), ViewKitError> {
    if diagnostics::requested() {
        appcore::run::<diagnostics::CrashApp>()
    } else {
        appcore::run::<SettingsApp>()
    }
}

#[cfg(test)]
mod tests {
    use super::{ApplicationInfo, Section, civil_date, file_association_handlers, section_matches_search};

    #[test]
    fn settings_search_matches_category_names_and_descriptions() {
        assert!(section_matches_search(Section::General, "general"));
        assert!(section_matches_search(Section::General, "DEVICE"));
        assert!(section_matches_search(Section::Security, "execution"));
        assert!(!section_matches_search(Section::Appearance, "network"));
    }

    #[test]
    fn saving_during_close_commits_the_latest_text_size_and_can_retry_after_failure() {
        use super::{AutosaveState, Instant, Locale, Preferences, State, AUTOSAVE_DELAY};

        let previous = Preferences { font_size: 10.0, ..Preferences::default() };
        let latest = Preferences { font_size: 24.0, ..previous.clone() };
        let status = State::new(String::new());
        let consent = State::new(false);
        let mut state = AutosaveState {
            persisted: previous.clone(),
            pending: Some((latest.clone(), Instant::now() + AUTOSAVE_DELAY)),
            failed: None,
        };
        assert!(!state.save(&latest, &status, &consent, |_, _| {
            Err(std::io::Error::other("fixture write failed"))
        }));
        assert_eq!(state.persisted, previous);
        assert_eq!(state.failed.as_ref(), Some(&latest));
        assert!(status.get().starts_with(Locale::from_preference(&latest.language).save_failure_prefix()));

        let mut written = Vec::new();
        assert!(state.save(&latest, &status, &consent, |next, prior| {
            written.push((next.font_size, prior.font_size));
            Ok(())
        }));
        assert_eq!(written, [(24.0, 10.0)]);
        assert_eq!(state.persisted, latest);
        assert!(state.pending.is_none() && state.failed.is_none());
        assert!(status.get().is_empty());
        assert!(state.save(&latest, &status, &consent, |_, _| panic!("clean close wrote settings twice")));
    }

    #[test]
    fn civil_date_handles_epoch_and_leap_day() {
        assert_eq!(civil_date(0), Some((1970, 1, 1)));
        assert_eq!(civil_date(19_782), Some((2024, 2, 29)));
    }

    #[test]
    fn viewing_associations_group_declared_handlers_by_type() {
        let viewer = ApplicationInfo {
            name: "Viewer".into(),
            bundle_id: "org.example.viewer".into(),
            developer: None,
            executable: "/system/applications/Viewer.app/entry.elf".into(),
            view_extensions: vec!["webp".into(), "png".into(), "png".into()],
        };
        let associations = file_association_handlers(&[viewer]);
        assert_eq!(associations.keys().map(String::as_str).collect::<Vec<_>>(), ["png", "webp"]);
        assert_eq!(associations["png"].len(), 1);
        assert_eq!(associations["png"][0].bundle_id, "org.example.viewer");
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use viewkit::{
        accessibility::{AccessibilityNode, AccessibilityRole},
        draw_command::{DisplayList, DrawCommand},
        typography::TextMeasurer,
    };

    #[test]
    fn clock_refreshes_on_the_minute_without_an_input_event() {
        let before = Duration::from_millis(1_704_034_799_750);
        assert_eq!(ClockValue::until_next_minute(before), Duration::from_millis(250));
        let after = before + ClockValue::until_next_minute(before);
        assert_eq!(ClockValue::until_next_minute(after), Duration::from_secs(60));
        let clock = ClockValue { locale: Locale::Japanese, zone: TimeZone::Tokyo };
        assert!(clock.label(before).ends_with("23:59 JST"));
        assert!(clock.label(after).ends_with("00:00 JST"));
    }

    fn app_in(locale: Locale) -> SettingsApp {
        SettingsApp::from_preferences(Preferences {
            language: locale.preference_value().into(),
            ..Preferences::default()
        })
    }

    fn paint(app: &SettingsApp, width: f32, theme: &Theme) -> (DisplayList, Vec<AccessibilityNode>) {
        let bounds = Rect::new(0.0, 0.0, width, 460.0);
        let mut list = DisplayList::new();
        let mut nodes = Vec::new();
        let mut text = TextMeasurer::new();
        Surface::app().content(app.settings_view()).paint(
            bounds,
            &mut PaintContext::new(&mut list, theme, &theme.typography, &mut text)
                .with_viewport_bounds(bounds)
                .with_accessibility_nodes(&mut nodes),
        );
        (list, nodes)
    }

    fn text_bounds(list: &DisplayList, text: &str, minimum_x: f32) -> Rect {
        list.commands().iter().find_map(|cmd| match cmd {
            DrawCommand::DrawText { command }
                if command.text == text && command.bounds.origin.x >= minimum_x => Some(command.bounds),
            _ => None,
        }).expect("expected text to be present in the layout")
    }

    #[test]
    fn settings_navigation_keeps_keyboard_focus_after_rebuild() {
        for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
            for locale in Locale::AVAILABLE {
                let app = app_in(locale);
                let label = Section::Accessibility.label(locale);
                let navigation_row = |width| {
                    let (_, nodes) = paint(&app, width, &theme);
                    nodes.into_iter().find(|node| {
                        node.role == AccessibilityRole::Button && node.label.as_deref() == Some(label)
                    }).expect("accessibility navigation row")
                };
                let original = navigation_row(1040.0);
                assert!(original.focusable && !original.focused && !original.selected);

                let bounds = Rect::new(0.0, 0.0, 1040.0, 460.0);
                let mut text = TextMeasurer::new();
                let mut events = EventContext::new(&theme, &theme.typography, &mut text);
                Surface::app().content(app.settings_view()).handle_event(
                    bounds,
                    &ViewEvent::KeyboardFocusRequested { bounds: Some(original.bounds) },
                    &mut events,
                );

                let reflowed = navigation_row(860.0);
                assert!(original.identity.is_some());
                assert_eq!(reflowed.identity, original.identity);
                assert!(reflowed.focused && !reflowed.selected);

                let bounds = Rect::new(0.0, 0.0, 860.0, 460.0);
                let view = Surface::app().content(app.settings_view());
                view.handle_event(
                    bounds,
                    &ViewEvent::KeyPressed { key: Key::Enter, modifiers: Default::default() },
                    &mut events,
                );
                view.handle_event(
                    bounds,
                    &ViewEvent::KeyReleased { key: Key::Enter, modifiers: Default::default() },
                    &mut events,
                );
                assert_eq!(app.section.get(), Section::Accessibility.index());
                let selected = navigation_row(860.0);
                assert_eq!(selected.identity, original.identity);
                assert!(selected.focused && selected.selected);
            }
        }
    }

    #[test]
    fn sidebar_scrollbar_leaves_a_gap_beside_search_and_navigation() {
        for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
            for locale in Locale::AVAILABLE {
                let app = app_in(locale);
                app.section.set(Section::Accessibility.index());
                let (paint, nodes) = paint(&app, 860.0, &theme);
                let sidebar_limit = theme.layout.navigation_sidebar_width;
                let scrollbar = paint.commands().iter().find_map(|command| match command {
                    DrawCommand::FillRoundedRect { rect, color, .. }
                        if *color == theme.scrollbar.thumb_color && rect.origin.x < sidebar_limit
                            && rect.size.height > rect.size.width => Some(*rect),
                    _ => None,
                }).expect("the short Settings sidebar must scroll");
                let search = nodes.iter().find(|node|
                    node.role == AccessibilityRole::TextField && node.bounds.origin.x < sidebar_limit
                ).expect("the sidebar search field");
                let selected = nodes.iter().find(|node| node.role == AccessibilityRole::Button
                    && node.label.as_deref() == Some(Section::Accessibility.label(locale))
                    && node.bounds.origin.x < sidebar_limit
                ).expect("the selected accessibility navigation row");
                for node in [search, selected] {
                    let right = node.bounds.origin.x + node.bounds.size.width;
                    assert!(
                        right + theme.spacing.extra_small <= scrollbar.origin.x + 0.01,
                        "control ends at {right}, scrollbar begins at {}",
                        scrollbar.origin.x,
                    );
                }
            }
        }
    }

    #[test]
    fn enlarged_detail_control_bounds_end_before_the_scroll_thumb() {
        for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
            for locale in Locale::AVAILABLE {
                let app = app_in(locale);
                app.section.set(Section::Accessibility.index());
                app.font_size.set(24.0);
                let (display, nodes) = paint(&app, 860.0, &theme);
                let split = navigation_preferred_width(&theme, 24.0);
                let thumb = display.commands().iter().find_map(|command| match command {
                    DrawCommand::FillRoundedRect { rect, color, .. }
                        if *color == theme.scrollbar.thumb_color
                            && rect.origin.x > split
                            && rect.size.height > rect.size.width => Some(rect),
                    _ => None,
                }).expect("the enlarged Settings content must scroll");
                let controls: Vec<_> = nodes.iter().filter(|node| {
                    node.focusable && node.bounds.origin.x > split
                }).collect();
                assert!(!controls.is_empty());
                for control in controls {
                    let right = control.bounds.origin.x + control.bounds.size.width;
                    assert!(right < thumb.origin.x, "detail control reaches the scroll thumb");
                }
            }
        }
    }

    #[test]
    fn accessibility_text_size_widens_navigation_at_desktop_widths() {
        for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
            assert!(navigation_preferred_width(&theme, DEFAULT_FONT_SIZE) >= theme.layout.navigation_sidebar_width);
            for locale in Locale::AVAILABLE {
                let app = app_in(locale);
                app.section.set(Section::Accessibility.index());
                let rendered_sidebar = |font_size, viewport| {
                    app.font_size.set(font_size);
                    let (_, nodes) = paint(&app, viewport, &theme);
                    let selected = nodes.into_iter().find(|node| {
                        node.role == AccessibilityRole::Button
                            && node.selected
                            && node.label.as_deref() == Some(Section::Accessibility.label(locale))
                    }).expect("settings navigation remains visible and selectable");
                    selected.bounds.origin.x + selected.bounds.size.width
                };
                let normal = rendered_sidebar(DEFAULT_FONT_SIZE, 928.0);
                let enlarged = rendered_sidebar(24.0, 928.0);
                let narrowed = rendered_sidebar(24.0, 640.0);
                assert!(enlarged > normal + 30.0);
                assert!(enlarged <= 928.0 - theme.layout.form_width);
                assert!(narrowed < enlarged);
            }
        }
    }

    #[test]
    fn settings_feedback_remains_visible_until_its_dismiss_action_is_used() {
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            let message = locale.text("Unable to save settings.", "設定を保存できませんでした。");
            app.status.set(message.into());
            let theme = Theme::MATERIAL_DARK;
            let (_, nodes) = paint(&app, 640.0, &theme);
            assert!(nodes.iter().any(|node| node.role == AccessibilityRole::Status
                && node.label.as_deref() == Some(message)));
            let dismiss = nodes.iter().find(|node| node.role == AccessibilityRole::Button
                && node.label.as_deref() == Some(locale.text("Dismiss", "閉じる")))
                .expect("expected a keyboard-accessible dismiss action");
            assert!(dismiss.focusable);

            let bounds = Rect::new(0.0, 0.0, 640.0, 460.0);
            let mut text = TextMeasurer::new();
            let mut context = EventContext::new(&theme, &theme.typography, &mut text);
            let view = Surface::app().content(app.settings_view());
            view.handle_event(bounds, &ViewEvent::KeyboardFocusRequested { bounds: Some(dismiss.bounds) }, &mut context);
            view.handle_event(bounds, &ViewEvent::KeyPressed { key: Key::Enter, modifiers: Default::default() }, &mut context);
            assert!(app.status.get().is_empty());
        }
    }

    #[test]
    fn language_picker_updates_current_settings_copy_using_the_saved_language_value() {
        let app = app_in(Locale::English);
        let theme = Theme::MATERIAL_LIGHT;
        let (before, nodes) = paint(&app, 1040.0, &theme);
        text_bounds(&before, "Language & Region", 200.0);
        let language = nodes.iter().find(|node| node.role == AccessibilityRole::ComboBox
            && node.label.as_deref() == Some("English")).expect("language picker");
        let bounds = Rect::new(0.0, 0.0, 1040.0, 460.0);
        let mut text = TextMeasurer::new();
        let mut context = EventContext::new(&theme, &theme.typography, &mut text);
        let view = Surface::app().content(app.settings_view());
        view.handle_event(bounds, &ViewEvent::KeyboardFocusRequested { bounds: Some(language.bounds) }, &mut context);
        view.handle_event(bounds, &ViewEvent::KeyPressed { key: Key::Enter, modifiers: Default::default() }, &mut context);
        let menu = context.take_context_menu_request().expect("language menu");
        assert!(menu.items.iter().any(|item| item.label == "English" && item.checked));
        let japanese = menu.items.iter().find(|item| item.label == "日本語").expect("Japanese language action");
        view.handle_event(bounds, &ViewEvent::ContextMenuResult {
            request_id: menu.request_id,
            command_id: Some(japanese.command_id),
        }, &mut context);
        assert_eq!(app.current_preferences().language, "Japanese");
        let (after, _) = paint(&app, 1040.0, &theme);
        text_bounds(&after, "設定", 0.0);
        text_bounds(&after, "言語と地域", 200.0);
        text_bounds(&after, "日本語", 200.0);
    }

    #[test]
    fn design_picker_preserves_the_autosave_snapshot_until_confirmed() {
        let app = app_in(Locale::Japanese);
        let bounds = Rect::new(0.0, 0.0, 220.0, 32.0);
        let choose = |label: &str| {
            let picker = app.design_picker();
            let theme = Theme::DEFAULT;
            let mut text = TextMeasurer::new();
            let mut cx = EventContext::new(&theme, &theme.typography, &mut text);
            picker.handle_event(bounds, &ViewEvent::KeyboardFocusRequested { bounds: Some(bounds) }, &mut cx);
            picker.handle_event(bounds, &ViewEvent::KeyPressed { key: Key::Enter, modifiers: Default::default() }, &mut cx);
            let menu = cx.take_context_menu_request().expect("design choices");
            let option = menu.items.iter().find(|item| item.label == label).unwrap();
            picker.handle_event(bounds, &ViewEvent::ContextMenuResult {
                request_id: menu.request_id,
                command_id: Some(option.command_id),
            }, &mut cx);
        };
        let before = app.current_preferences();
        choose("Material 3 Expressive");
        assert_eq!(app.current_preferences(), before);
        app.design_system.set(DesignSystem::Material3Expressive);
        choose("omochi");
        assert_eq!(app.current_preferences(), before);
    }

    #[test]
    fn appearance_keeps_localized_theme_choices_and_accent_selection_at_desktop_widths() {
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            app.section.set(Section::Appearance.index());
            for theme in [Theme::LIGHT, Theme::DARK, Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                for width in [640.0, 1040.0] {
                    let (list, nodes) = paint(&app, width, &theme);
                    let header = text_bounds(&list, locale.text("Appearance", "外観"), 200.0);
                    let title = text_bounds(&list, locale.text("Theme", "テーマ"), 200.0);
                    assert!(title.origin.y > header.origin.y);
                    let automatic = nodes.iter().find(|node| node.role == AccessibilityRole::RadioButton
                        && node.label.as_deref() == Some(locale.text("System", "システム")))
                        .expect("system appearance choice");
                    assert_eq!(automatic.checked, Some(true));
                    assert!(automatic.bounds.origin.x + automatic.bounds.size.width <= width);
                    for label in ["omochi", "Material Symbols"] {
                        assert!(nodes.iter().any(|node| node.role == AccessibilityRole::ComboBox
                            && node.label.as_deref() == Some(label)));
                    }
                    let default = locale.text("Design default", "デザインの既定値");
                    assert!(nodes.iter().any(|node| node.role == AccessibilityRole::ComboBox
                        && node.label.as_deref() == Some(default)));
                }
            }
        }
    }

    #[test]
    fn input_and_notifications_keep_named_controls_in_both_languages() {
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            app.notifications_loaded.set(true);
            app.applications.result.set(Some(Ok(Vec::new())));
            app.section.set(Section::Input.index());
            let theme = Theme::MATERIAL_DARK;
            let (input, nodes) = paint(&app, 640.0, &theme);
            text_bounds(&input, locale.text("Keyboard Layout", "キーボード配列"), 200.0);
            assert!(nodes.iter().any(|node| node.role == AccessibilityRole::RadioButton
                && node.label.as_deref() == Some(locale.text("Japanese", "日本語"))
                && node.checked == Some(true)));

            app.section.set(Section::Notifications.index());
            let (notifications, nodes) = paint(&app, 640.0, &theme);
            text_bounds(&notifications, locale.text("Application Notifications", "アプリの通知"), 200.0);
            assert!(nodes.iter().any(|node| node.role == AccessibilityRole::Switch
                && node.label.as_deref() == Some(locale.text("Focus Mode", "集中モード")) && node.focusable));
        }
    }

    #[test]
    fn applications_page_exposes_the_filter_and_its_localized_empty_state() {
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            app.section.set(Section::Applications.index());
            app.applications.result.set(Some(Ok(Vec::new())));
            app.application_icons.result.set(Some(Ok(BTreeMap::new())));
            let theme = Theme::MATERIAL_DARK;
            let label = locale.text("With grants only", "権限があるアプリのみ");
            for selected in [false, true] {
                app.applications_with_grants.set(selected);
                let (list, nodes) = paint(&app, 760.0, &theme);
                assert!(nodes.iter().any(|node| node.role == AccessibilityRole::Checkbox
                    && node.label.as_deref() == Some(label)
                    && node.checked == Some(selected)
                    && node.focusable));
                if selected {
                    text_bounds(&list, locale.text("No applications with grants", "権限が付与されたアプリはありません"), 200.0);
                }
            }
        }
    }

    #[test]
    fn application_search_retains_focus_and_tabs_to_grants_after_rebuild() {
        use viewkit::{
            event::EventDispatcher,
            platform::{ButtonState, PlatformEvent, PointerButton},
        };
        for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
            for locale in Locale::AVAILABLE {
                let app = app_in(locale);
                app.section.set(Section::Applications.index());
                app.applications.result.set(Some(Ok(Vec::new())));
                app.application_icons.result.set(Some(Ok(BTreeMap::new())));
                app.applications_with_grants.set(true);

                let label = locale.text("Search Applications", "アプリを検索");
                let search_node = |nodes: Vec<AccessibilityNode>| {
                    nodes.into_iter().find(|node| {
                        node.role == AccessibilityRole::TextField && node.label.as_deref() == Some(label)
                    }).expect("application search")
                };
                let bounds = Rect::new(0.0, 0.0, 1040.0, 460.0);
                let collect_nodes = |view: &dyn View| {
                    let mut nodes = Vec::new();
                    let mut list = DisplayList::new();
                    let mut text = TextMeasurer::new();
                    view.paint(
                        bounds,
                        &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text)
                            .with_viewport_bounds(bounds)
                            .with_accessibility_nodes(&mut nodes),
                    );
                    nodes
                };
                let mut dispatcher = EventDispatcher::new();
                let mut text = TextMeasurer::new();
                let mut events = EventContext::new(&theme, &theme.typography, &mut text);
                let view = Surface::app().content(app.settings_view());
                dispatcher.dispatch(&view, bounds, &PlatformEvent::Focused(true), &mut events);
                let nodes = collect_nodes(&view);
                dispatcher.set_accessibility_nodes(&nodes);
                let search = search_node(nodes);
                for event in [
                    PlatformEvent::PointerMoved {
                        x: search.bounds.origin.x + 32.0,
                        y: search.bounds.origin.y + search.bounds.size.height / 2.0,
                    },
                    PlatformEvent::PointerButton {
                        button: PointerButton::Primary,
                        state: ButtonState::Pressed,
                    },
                    PlatformEvent::PointerButton {
                        button: PointerButton::Primary,
                        state: ButtonState::Released,
                    },
                    PlatformEvent::TextInput { text: "settings".into() },
                ] {
                    dispatcher.dispatch(&view, bounds, &event, &mut events);
                }
                assert_eq!(app.application_search.get(), "settings");

                let view = Surface::app().content(app.settings_view());
                let nodes = collect_nodes(&view);
                dispatcher.set_accessibility_nodes(&nodes);
                let rebuilt = search_node(nodes);
                assert_eq!(rebuilt.identity, search.identity, "search identity changed on rebuild");
                assert!(rebuilt.focused);
                assert_eq!(rebuilt.value.as_deref(), Some("settings"));

                for event in [
                    PlatformEvent::KeyPressed { key: Key::Tab, modifiers: Default::default() },
                    PlatformEvent::KeyPressed { key: Key::Space, modifiers: Default::default() },
                    PlatformEvent::KeyReleased { key: Key::Space, modifiers: Default::default() },
                ] {
                    dispatcher.dispatch(&view, bounds, &event, &mut events);
                }
                assert!(!app.applications_with_grants.get());
                assert_eq!(app.application_search.get(), "settings");
            }
        }
    }

    #[test]
    fn default_apps_show_file_types_while_current_values_are_loading() {
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            app.section.set(Section::DefaultApps.index());
            app.applications.result.set(Some(Ok(vec![ApplicationInfo {
                name: "Viewer".into(),
                bundle_id: "org.example.viewer".into(),
                developer: None,
                executable: "/applications/Viewer.app/entry.elf".into(),
                view_extensions: vec!["bmp".into(), "png".into(), "jpg".into()],
            }])));
            app.file_defaults.subscription.replace(Some(UiSubscription::new(|| {}).unwrap()));
            for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                app.file_defaults.result.set(None);
                let (pending, _) = paint(&app, 760.0, &theme);
                text_bounds(&pending, ".bmp", 200.0);
                text_bounds(&pending, locale.text("Checking…", "確認中…"), 200.0);

                app.file_defaults.result.set(Some(Ok(BTreeMap::from([
                    ("bmp".into(), None),
                    ("jpg".into(), Some("org.example.viewer".into())),
                ]))));
                let (loaded, _) = paint(&app, 760.0, &theme);
                text_bounds(&loaded, locale.text("Not set", "未設定"), 200.0);
                text_bounds(&loaded, "Viewer", 200.0);
                text_bounds(&loaded, locale.text("Unavailable", "取得できません"), 200.0);
            }
        }
    }

    #[test]
    fn remaining_pages_show_localized_actions_and_empty_states() {
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            app.users_loaded.set(true);
            app.network_loaded.set(true);
            app.applications.result.set(Some(Ok(Vec::new())));

            for (section, expected) in [
                (Section::Account, locale.text("No users available", "表示できるユーザーはいません")),
                (Section::Network, locale.text("Connection Status", "接続状況")),
                (Section::Security, locale.text("Developer Certificate", "開発者証明書")),
                (Section::DefaultApps, locale.text("No supported file types", "対応するファイルの種類がありません")),
                (Section::Applications, locale.text("No matching applications", "該当するアプリはありません")),
            ] {
                app.section.set(section.index());
                for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                    let (list, _) = paint(&app, 640.0, &theme);
                    let label = text_bounds(&list, expected, 200.0);
                    assert!(label.origin.x + label.size.width <= 640.0);
                }
            }
        }
    }

    #[test]
    fn diagnostics_and_privacy_surfaces_use_the_settings_locale() {
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            let theme = Theme::MATERIAL_LIGHT;
            let mut text = TextMeasurer::new();
            let mut list = DisplayList::new();
            let bounds = Rect::new(0.0, 0.0, 800.0, 760.0);
            app.diagnostics.view(locale).paint(bounds, &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text));
            text_bounds(&list, locale.text("Crash Reports", "クラッシュレポート"), 0.0);
            text_bounds(&list, locale.text("No local crash reports.", "保存されたクラッシュレポートはありません。"), 0.0);

            let mut list = DisplayList::new();
            app.privacy.view(locale).paint(bounds, &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text));
            text_bounds(&list, locale.text(
                "Usage statistics and automatic diagnostic reports are off. Local reports stay on this device.",
                "利用統計と診断情報の自動送信は停止中です。ローカルのレポートはこの端末に保存されます。",
            ), 0.0);
        }
    }

    #[test]
    fn two_panes_start_at_the_top_without_toolbar_or_overlaid_background() {
        let app = app_in(Locale::English);
        for theme in [Theme::LIGHT, Theme::DARK] {
            for width in [800.0, 1040.0] {
                let (list, nodes) = paint(&app, width, &theme);
                assert!(!nodes.iter().any(|node| node.role == AccessibilityRole::Toolbar));
                let sidebar_title = text_bounds(&list, "Settings", 0.0);
                let heading = text_bounds(&list, "General", theme.layout.navigation_sidebar_width);
                assert!(sidebar_title.origin.y < theme.layout.top_bar_height);
                assert!(heading.origin.y < theme.layout.top_bar_height);
                // The pane is full-height, with no top chrome corner to round.
                let pane = list.commands().iter().find_map(|cmd| match cmd {
                    DrawCommand::FillRect { rect, color }
                        if rect.origin.x > 0.0 && rect.origin.y == 0.0
                            && rect.size.height == 460.0 && rect.origin.x + rect.size.width == width
                            && *color == theme.surface.pane_background => Some(*rect),
                    _ => None,
                }).expect("a standard detail pane must reach the top edge");
                assert_eq!(list.commands().iter().rev().find_map(|cmd| match cmd {
                    DrawCommand::FillRect { rect, color } if *rect == pane => Some(*color),
                    _ => None,
                }), Some(theme.surface.pane_background));
                let viewport_width = pane.size.width - Scroll::vertical_scrollbar_space(theme.scrollbar);
                let content_width = (viewport_width - theme.spacing.extra_large * 2.)
                    .min(theme.layout.content_max_width);
                assert_eq!(heading.origin.x, pane.origin.x + (viewport_width - content_width) / 2. + theme.spacing.large);
            }
        }
    }

    #[test]
    fn accessibility_is_searchable_and_its_button_switches_have_keyboard_labels() {
        for query in ["accessibility", "contrast", "window buttons", "button boundaries", "text size", "reduce motion", "アクセシビリティ", "ボタンの輪郭", "文字サイズ", "表示倍率"] {
            assert!(section_matches_search(Section::Accessibility, query));
        }
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            app.section.set(Section::Accessibility.index());
            for theme in [Theme::MATERIAL_LIGHT, Theme::MATERIAL_DARK] {
                for width in [640.0, 1040.0] {
                    let (list, nodes) = paint(&app, width, &theme);
                    for (label, checked) in [
                        (locale.text("Larger Window Buttons", "ウィンドウボタンを大きくする"), app.prominent_window_controls.get()),
                        (locale.text("Show Button Boundaries", "ボタンの輪郭を表示"), app.show_button_boundaries.get()),
                    ] {
                        text_bounds(&list, label, 0.0);
                        let control = nodes.iter().find(|node|
                            node.role == AccessibilityRole::Switch && node.label.as_deref() == Some(label)
                        ).expect("expected a named button switch");
                        assert!(control.focusable);
                        assert_eq!(control.checked, Some(checked));
                        assert!(control.bounds.origin.x + control.bounds.size.width <= width);
                    }
                }
            }
            app.prominent_window_controls.set(true);
            assert!(app.current_preferences().prominent_window_controls);
        }
    }

    #[test]
    fn window_buttons_setting_can_be_changed_using_only_the_keyboard() {
        for locale in Locale::AVAILABLE {
            let preferences = toggle_button_setting_with_keyboard(locale, locale.text("Larger Window Buttons", "ウィンドウボタンを大きくする"));
            assert!(preferences.prominent_window_controls);
            assert!(!preferences.show_button_boundaries);
        }
    }

    #[test]
    fn button_boundaries_can_be_enabled_using_only_the_keyboard() {
        for locale in Locale::AVAILABLE {
            let preferences = toggle_button_setting_with_keyboard(locale, locale.text("Show Button Boundaries", "ボタンの輪郭を表示"));
            assert!(preferences.show_button_boundaries);
            assert!(!preferences.prominent_window_controls);
        }
    }

    fn toggle_button_setting_with_keyboard(locale: Locale, label: &str) -> Preferences {
        use viewkit::{
            event::EventDispatcher,
            platform::{KeyModifiers, PlatformEvent},
        };

        let app = app_in(locale);
        app.section.set(Section::Accessibility.index());
        let view = Surface::app().content(app.settings_view());
        let theme = Theme::MATERIAL_LIGHT;
        let bounds = Rect::new(0.0, 0.0, 1040.0, 700.0);
        let mut list = DisplayList::new();
        let mut nodes = Vec::new();
        let mut text = TextMeasurer::new();
        view.paint(
            bounds,
            &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text)
                .with_viewport_bounds(bounds)
                .with_accessibility_nodes(&mut nodes),
        );
        let position = nodes
            .iter()
            .filter(|node| node.focusable && node.enabled)
            .position(|node| node.label.as_deref() == Some(label))
            .unwrap();
        let mut dispatcher = EventDispatcher::new();
        let mut events = EventContext::new(&theme, &theme.typography, &mut text);
        dispatcher.dispatch(&view, bounds, &PlatformEvent::Focused(true), &mut events);
        dispatcher.set_accessibility_nodes(&nodes);
        for key in std::iter::repeat_n(Key::Tab, position + 1).chain([Key::Space]) {
            dispatcher.dispatch(
                &view,
                bounds,
                &PlatformEvent::KeyPressed { key, modifiers: KeyModifiers::default() },
                &mut events,
            );
        }
        app.current_preferences()
    }

    #[test]
    fn page_heading_scrolls_with_settings_while_sidebar_stays_in_place() {
        let app = app_in(Locale::English);
        let theme = Theme::LIGHT;
        let (before, _) = paint(&app, 1040.0, &theme);
        app.page_scroll.set_offset(0.0, 12.0);
        let (after, _) = paint(&app, 1040.0, &theme);
        let minimum_x = theme.layout.navigation_sidebar_width;
        let before_heading = text_bounds(&before, "General", minimum_x);
        let after_heading = text_bounds(&after, "General", minimum_x);
        assert_eq!(before_heading.origin.y - after_heading.origin.y, 12.0);
        assert_eq!(text_bounds(&before, "Settings", 0.0), text_bounds(&after, "Settings", 0.0));
        assert_eq!(app.current_preferences(), app.autosave.borrow().persisted);
    }

    #[test]
    fn general_form_caps_line_lengths_and_aligns_headings_with_row_labels() {
        let app = app_in(Locale::English);
        for theme in [Theme::LIGHT, Theme::DARK] {
            for width in [640., 800., 1040., 1600.] {
                let (list, _) = paint(&app, width, &theme);
                let start = theme.layout.compact_form_control_width;
                let header = text_bounds(&list, "General", start);
                let group = text_bounds(&list, "Device", start);
                let label = text_bounds(&list, "Device Name", start);
                assert_eq!(header.origin.x, group.origin.x);
                assert_eq!(header.origin.x, label.origin.x);
                let field = text_bounds(&list, "mochiOS", start);
                assert!(field.origin.x >= label.origin.x);
                assert!(field.origin.x + field.size.width <= width);
                assert!(
                    field.origin.x + field.size.width - label.origin.x
                        <= theme.layout.content_max_width
                );
                if width == 640. {
                    assert!(
                        field.origin.y > label.origin.y + label.size.height,
                        "narrow forms must place the field below its label"
                    );
                }
            }
        }
    }
}
