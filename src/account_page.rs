use super::*;
use mochios_user_database::{FIRST_REGULAR_UID, UserDatabase, UserRecord};
use viewkit::components::{Avatar, AvatarSize};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Add,
    Login,
    Manage(u32),
    Password(u32),
    Delete(u32),
}

#[derive(Clone)]
pub(super) struct AccountPage {
    page: State<Page>,
    pub(super) read_only: State<bool>,
    database: State<Option<Rc<UserDatabase>>>,
    own: State<Option<u32>>,
    message: State<String>,
    name: State<String>,
    display: State<String>,
    current: TextFieldInteractionState,
    password: TextFieldInteractionState,
    without_password: State<bool>,
    repeat: TextFieldInteractionState,
}

fn title(user: &UserRecord) -> &str {
    if user.display_name.trim().is_empty() {
        &user.name
    } else {
        &user.display_name
    }
}

fn avatar(name: &str) -> Avatar {
    let colors = Theme::current().button.accent.rest;
    Avatar::new(name.trim().chars().take(1).collect::<String>().to_uppercase())
        .background(colors.background)
        .foreground(colors.foreground)
        .accessibility_label(name)
}

fn same_account(old: &UserDatabase, new: &UserDatabase, uid: u32) -> bool {
    old.find_uid(uid).is_some_and(|u| {
        new.find_uid(uid)
            .is_some_and(|v| v.name == u.name && v.locked == u.locked)
    }) && old.account_generation(uid) == new.account_generation(uid)
}

impl AccountPage {
    pub(super) fn new() -> Self {
        Self {
            page: State::new(Page::Home),
            read_only: State::new(false),
            database: State::new(None),
            own: State::new(None),
            message: State::new(String::new()),
            name: State::new(String::new()),
            display: State::new(String::new()),
            current: TextFieldInteractionState::new(),
            password: TextFieldInteractionState::new(),
            without_password: State::new(false),
            repeat: TextFieldInteractionState::new(),
        }
    }

    pub(super) fn reset(&self) {
        self.without_password.set(false);
        for field in [&self.current, &self.password, &self.repeat] {
            field.clear();
            field.reset();
        }
        self.name.set(String::new());
        self.display.set(String::new());
        self.message.set(String::new());
        self.page.set(Page::Home);
    }

    fn open(&self, page: Page, scroll: &ScrollState) {
        self.reset();
        self.page.set(page);
        scroll.reset();
    }

    fn reload(&self, l: Locale) {
        self.read_only.set(accounts::data_read_only());
        self.database.set(None);
        self.own.set(None);
        match accounts::current().and_then(|me| {
            let db = accounts::load()?;
            if !db.find_uid(me.uid).is_some_and(|user| user.name == me.name) {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            Ok((me.uid, db))
        }) {
            Ok((uid, db)) => {
                self.own.set(Some(uid));
                self.database.set(Some(Rc::new(db)));
            }
            Err(_) => self.message.set(
                l.text(
                    "Could not load your account.",
                    "アカウント情報を取得できませんでした。",
                )
                .into(),
            ),
        }
    }

    fn verify(&self, l: Locale, uid: u32) -> bool {
        if let (Some(db), Ok(next)) = (self.database.get(), accounts::load()) {
            if same_account(&db, &next, uid) {
                return true;
            }
        }
        self.message.set(
            l.text(
                "Check the account again before continuing.",
                "アカウントを確認できません。戻って一覧を更新してください。",
            )
            .into(),
        );
        false
    }

    fn finish(&self, l: Locale, scroll: &ScrollState, result: std::io::Result<()>, success: &str) {
        match result {
            Ok(()) => {
                self.open(Page::Home, scroll);
                self.message.set(success.into());
                self.reload(l);
            }
            Err(e) => {
                use std::io::ErrorKind::*;
                let reason = match e.kind() {
                    AlreadyExists => l.text("That account or folder already exists. Choose another name.", "同じ名前のアカウントまたはフォルダーがあります。別のアカウント名を入力してください。"),
                    PermissionDenied => l.text("Not authorized. Check your password or permissions.", "認証できませんでした。パスワードと権限を確認してください。"),
                    InvalidInput => l.text("Check the name and password.", "名前とパスワードを確認してください。"),
                    Interrupted => l.text("Cancelled.", "キャンセルしました。"),
                    _ => l.text("Could not confirm the change. Refresh the account list.", "変更を確認できませんでした。一覧を更新してください。")
                };
                self.message.set(reason.into());
            }
        }
        scroll.reset();
    }

    fn submit(&self, l: Locale, scroll: &ScrollState) {
        let password = Zeroizing::new(self.password.take_value());
        let repeat = Zeroizing::new(self.repeat.take_value());
        let current = Zeroizing::new(self.current.take_value());
        scroll.reset();
        let blank = self.page.get() == Page::Add && self.without_password.get();
        if !blank && password.is_empty() {
            self.message.set(
                l.text("Enter a password.", "パスワードを入力してください。")
                    .into(),
            );
            return;
        }
        if !blank && password != repeat {
            self.message.set(
                l.text(
                    "Passwords do not match. Enter them again.",
                    "パスワードが一致しません。もう一度入力してください。",
                )
                .into(),
            );
            return;
        }
        match self.page.get() {
            Page::Add => {
                let raw = self.name.get();
                let name = raw.trim();
                let display = self.display.get();
                let mut user = UserRecord::regular(name, FIRST_REGULAR_UID, FIRST_REGULAR_UID);
                if !display.trim().is_empty() {
                    user.display_name = display.trim().into();
                }
                if user.validate().is_err() {
                    self.message.set(
                        l.text(
                            "Check the account name and display name.",
                            "アカウント名と表示名を確認してください。",
                        )
                        .into(),
                    );
                    return;
                }
                self.finish(
                    l,
                    scroll,
                    accounts::add(
                        name,
                        &user.display_name,
                        if blank { b"" } else { password.as_bytes() },
                    ),
                    l.text("Account added.", "ユーザーを追加しました。"),
                )
            }
            Page::Password(uid) => {
                if !self.verify(l, uid) {
                    return;
                }
                let Some(db) = self.database.get() else {
                    return;
                };
                let Some(user) = db.find_uid(uid) else { return };
                let result = if Some(uid) == self.own.get() {
                    accounts::change_own_password(current.as_bytes(), password.as_bytes())
                } else {
                    accounts::set_password(&user.name, password.as_bytes())
                };
                self.finish(
                    l,
                    scroll,
                    result,
                    l.text("Password changed.", "パスワードを変更しました。"),
                )
            }
            _ => {}
        }
    }
}

impl SettingsApp {
    fn account_link(&self, label: &str, page: Page) -> Button {
        let a = self.account.clone();
        let scroll = self.page_scroll.clone();
        let browse = matches!(page, Page::Home | Page::Manage(_));
        Button::new(label.to_owned())
            .enabled(browse || !a.read_only.get())
            .on_click(move || a.open(page, &scroll))
    }

    pub(super) fn account_header(&self) -> StackChild {
        let l = self.locale();
        let a = &self.account;
        let (label, back) = match a.page.get() {
            Page::Home => (Section::Account.label(l), None),
            Page::Add => (l.text("Add user", "ユーザーを追加"), Some(Page::Home)),
            Page::Login => (l.text("Automatic login", "自動ログイン"), Some(Page::Home)),
            Page::Manage(_) => (l.text("Manage user", "ユーザーの管理"), Some(Page::Home)),
            Page::Password(uid) => (
                l.text("Change password", "パスワードを変更"),
                Some(if a.own.get() == Some(uid) {
                    Page::Home
                } else {
                    Page::Manage(uid)
                }),
            ),
            Page::Delete(uid) => (
                l.text("Delete user", "ユーザーを削除"),
                Some(Page::Manage(uid)),
            ),
        };
        let mut row = HStack::new()
            .alignment(StackAlignment::Center)
            .gap(StackGap::Small);
        if let Some(back) = back {
            row = row.child(
                self.account_link(l.text("Back", "戻る"), back)
                    .leading_symbol(SymbolName::ChevronLeft)
                    .style(ButtonStyle::Ghost),
            );
        }
        row = row.child(
            Text::styled(label, TextRole::TitleSmall)
                .layout()
                .flex_grow(1.0),
        );
        if back.is_none() && a.database.get().is_some() {
            row = row.child(
                self.account_link(l.text("Add user", "ユーザーを追加"), Page::Add)
                    .leading_symbol(SymbolName::Plus),
            );
        }
        Padding::symmetric(Theme::current().spacing.large, 0.0)
            .content(row)
            .into_stack_child()
            .flex_shrink(0.0)
    }

    pub(super) fn signed_in_avatar(&self) -> Option<Avatar> {
        // The selected profile may belong to another user. Only use the session owner.
        let name = if let (Some(db), Some(uid)) = (self.account.database.get(), self.account.own.get()) {
            title(db.find_uid(uid)?).to_owned()
        } else {
            self.signed_in_name
                .get(|| accounts::current().map(|me| title(&me).to_owned()).map_err(|_| ()))?
                .ok()?
        };
        Some(avatar(&name).photo(self.photo.image()).size(AvatarSize::Small))
    }

    fn profile(&self, u: &UserRecord) -> StackChild {
        let l = self.locale();
        let own = Some(u.uid) == self.account.own.get();
        let name = title(u);
        let subtitle = match (own, name == u.name) {
            (true, true) => l.text("Signed in", "ログイン中").to_owned(),
            (true, false) => format!("{}  ·  {}", u.name, l.text("Signed in", "ログイン中")),
            (false, true) => l.text("Local account", "ローカルアカウント").to_owned(),
            (false, false) => u.name.clone(),
        };
        let labels = VStack::new()
            .alignment(StackAlignment::Start)
            .gap(StackGap::ExtraSmall)
            .child(Text::styled(name.to_owned(), TextRole::TitleSmall))
            .child(Self::secondary(subtitle));
        let row = HStack::new()
            .alignment(StackAlignment::Center)
            .gap(StackGap::Medium)
            .child(avatar(name).photo(if own { self.photo.image() } else { None }))
            .child(labels.layout().flex_grow(1.0));
        Padding::symmetric(Theme::current().spacing.large, 0.0)
            .content(row)
            .into_stack_child()
            .flex_shrink(0.0)
    }
    fn password_row(
        label: &'static str,
        hint: &'static str,
        field: &TextFieldInteractionState,
    ) -> StackChild {
        Self::setting_row(
            label,
            hint,
            TextField::with_interaction(field.clone())
                .secure(true)
                .placeholder(label)
                .size(TextFieldSize::Medium)
                .radius(CornerRadius::Small)
                .frame(
                    Theme::current().layout.form_control_width,
                    Theme::current().controls.height,
                ),
        )
    }

    fn account_form(&self, add: bool) -> Vec<StackChild> {
        let l = self.locale();
        let a = &self.account;
        let mut sections = Vec::new();
        if add {
            sections.push(Self::group(
                l.text("Name", "名前"),
                vec![
                    Self::setting_row(
                        l.text("Display name", "表示名"),
                        l.text(
                            "Optional · Shown at login",
                            "任意・ログイン画面に表示する名前",
                        ),
                        Self::field(a.display.clone(), l.text("Alex", "山田 太郎")),
                    ),
                    Self::setting_row(
                        l.text("Account name", "アカウント名"),
                        l.text(
                            "Use lowercase letters, digits, - or _",
                            "半角英小文字、数字、-、_ を使用",
                        ),
                        Self::field(a.name.clone(), l.text("alex", "taro")),
                    ),
                ],
            ));
        }
        let mut rows = vec![];
        if let Page::Password(uid) = a.page.get() {
            if a.own.get() == Some(uid) {
                rows.push(Self::password_row(
                    l.text("Current password", "現在のパスワード"),
                    "",
                    &a.current,
                ));
            }
        }
        if add {
            rows.push(Self::setting_row(
                l.text("No password", "パスワードなし"),
                l.text(
                    "Anyone can sign in as this user.",
                    "誰でもこのユーザーとしてログインできます。",
                ),
                self.switch("create_no_password", a.without_password.binding()),
            ));
        }
        if !add || !a.without_password.get() {
            rows.push(Self::password_row(
                l.text("New password", "新しいパスワード"),
                "",
                &a.password,
            ));
            rows.push(Self::password_row(
                l.text("Confirm password", "確認用"),
                "",
                &a.repeat,
            ));
        }
        sections.push(Self::group(l.text("Password", "パスワード"), rows));
        let action = if add {
            l.text("Add user", "追加する")
        } else {
            l.text("Change password", "変更する")
        };
        let page = a.clone();
        let scroll = self.page_scroll.clone();
        sections.push(
            HStack::new()
                .distribution(StackDistribution::End)
                .gap(StackGap::Small)
                .child(
                    Button::new(action)
                        .style(ButtonStyle::Accent)
                        .enabled(accounts::can_request_administration())
                        .on_click(move || page.submit(l, &scroll)),
                )
                .into_stack_child(),
        );
        sections
    }

    fn login_choice(&self, user: Option<&UserRecord>) -> StackChild {
        let l = self.locale();
        let name = user.map(|u| u.name.clone()).unwrap_or_default();
        let uid = user.map(|u| u.uid);
        let enabled = self.auto_login.clone();
        let target = self.auto_login_user.clone();
        let selected = if uid.is_none() {
            !enabled.get()
        } else {
            enabled.get() && target.get() == name
        };
        let label = user.map(title).unwrap_or(l.text("Off", "オフ"));
        let desc = user
            .map(|u| {
                if title(u) == u.name {
                    ""
                } else {
                    u.name.as_str()
                }
            })
            .unwrap_or(l.text("Show login screen at startup", "起動時にログイン画面を表示"));
        if selected {
            return Self::value_row(label, desc, l.text("Selected", "選択中"));
        }
        let page = self.account.clone();
        let scroll = self.page_scroll.clone();
        let save = self.autosave.clone();
        Self::setting_row(
            label,
            desc,
            Button::new(l.text("Select", "選択"))
                .enabled(accounts::can_request_administration())
                .on_click(move || {
                    if uid.is_some_and(|id| !page.verify(l, id)) {
                        return;
                    }
                    let result = accounts::set_auto_login(uid.is_some(), &name);
                    if result.is_ok() {
                        let mut save = save.borrow_mut();
                        save.persisted.auto_login = uid.is_some();
                        save.persisted.auto_login_user = name.clone();
                        save.pending = None;
                        enabled.set(uid.is_some());
                        target.set(name.clone());
                    }
                    page.finish(
                        l,
                        &scroll,
                        result,
                        l.text("Login setting updated.", "ログイン設定を変更しました。"),
                    );
                }),
        )
    }

    fn account_overview(&self, db: &UserDatabase, me: &UserRecord) -> Vec<StackChild> {
        let l = self.locale();
        let login = if self.auto_login.get() {
            self.auto_login_user.get()
        } else {
            l.text("Off", "オフ").into()
        };
        let mut sections = vec![
            self.profile(me),
            self.photo.controls(l, self.account.read_only.get()),
            Self::group(
                l.text("Sign-in", "ログイン"),
                vec![
                    Self::setting_row(
                        l.text("Password", "パスワード"),
                        l.text("Used to sign in and unlock", "ログインとロック解除に使用"),
                        self.account_link(l.text("Change", "変更"), Page::Password(me.uid)),
                    ),
                    Self::setting_row(
                        l.text("Automatic login", "自動ログイン"),
                        login,
                        self.account_link(l.text("Choose", "設定"), Page::Login),
                    ),
                ],
            ),
        ];
        let mut others = Vec::new();
        for u in db.users().iter().filter(|u| u.uid != me.uid) {
            let subtitle = if u.uid == 0 && u.locked {
                others.push(Self::value_row(
                    title(u),
                    l.text("System account", "システムアカウント"),
                    l.text("Locked", "ロック中"),
                ));
                continue;
            } else if u.uid == 0 {
                l.text("System account", "システムアカウント")
            } else if title(u) == u.name {
                ""
            } else {
                &u.name
            };
            others.push(Self::setting_row(
                title(u),
                subtitle,
                self.account_link(l.text("Manage", "管理"), Page::Manage(u.uid)),
            ));
        }
        if !others.is_empty() {
            sections.push(Self::group(l.text("Other users", "ほかのユーザー"), others));
        }
        sections
    }

    fn manage_user(&self, user: &UserRecord, delete: bool) -> StackChild {
        let l = self.locale();
        let uid = user.uid;
        let mut rows = Vec::new();
        if !delete && user.locked {
            rows.push(Self::value_row(
                l.text("Login", "ログイン"),
                "",
                l.text("Locked", "ロック中"),
            ));
        } else if !delete {
            rows.push(Self::setting_row(
                l.text("Password", "パスワード"),
                "",
                self.account_link(l.text("Reset", "再設定"), Page::Password(uid)),
            ));
        }
        if uid != 0 && self.account.own.get() != Some(uid) {
            if self.auto_login.get() && self.auto_login_user.get() == user.name {
                rows.push(Self::setting_row(
                    l.text("Automatic login", "自動ログイン"),
                    l.text(
                        "Turn off before deleting this user.",
                        "削除する前にオフにしてください。",
                    ),
                    self.account_link(l.text("Settings", "設定"), Page::Login),
                ));
            } else if delete {
                let page = self.account.clone();
                let scroll = self.page_scroll.clone();
                let name = user.name.clone();
                rows.push(Self::setting_row(
                    if title(user) == user.name {
                        user.name.clone()
                    } else {
                        format!("{} ({})", title(user), user.name)
                    },
                    l.text(
                        "Access will be removed. Files will remain on this device.",
                        "ログインできなくなります。ファイルはこの端末に残ります。",
                    ),
                    Button::new(l.text("Delete user", "削除する"))
                        .style(ButtonStyle::Danger)
                        .enabled(accounts::can_request_administration())
                        .on_click(move || {
                            if page.verify(l, uid) {
                                page.finish(
                                    l,
                                    &scroll,
                                    accounts::remove(&name),
                                    l.text(
                                        "User deleted. Files retained.",
                                        "ユーザーを削除しました。ファイルは残っています。",
                                    ),
                                )
                            }
                        }),
                ));
            } else {
                rows.push(Self::setting_row(
                    l.text("Delete user", "ユーザーを削除"),
                    l.text(
                        "Files will remain on this device.",
                        "ファイルはこの端末に残ります。",
                    ),
                    self.account_link(l.text("Review", "確認"), Page::Delete(uid)),
                ));
            }
        }
        Self::group(
            if delete {
                l.text("Delete this user?", "このユーザーを削除しますか？")
            } else {
                l.text("Account settings", "アカウント設定")
            },
            rows,
        )
    }

    pub(super) fn account_page(&self) -> Box<dyn View + 'static> {
        let a = &self.account;
        let l = self.locale();
        if !self.users_loaded.replace(true) {
            a.reload(l);
        }
        let mut sections = vec![];
        if a.read_only.get() {
            sections.push(
                Padding::symmetric(Theme::current().spacing.large, 0.0)
                    .content(Text::styled(
                        l.text(
                            "Data is read-only. Account settings cannot be changed.",
                            "データ領域が読み取り専用のため、アカウント設定は変更できません。",
                        ),
                        TextRole::Label,
                    ))
                    .into_stack_child(),
            );
        }
        if !a.message.get().is_empty() {
            sections.push(
                Padding::symmetric(Theme::current().spacing.large, 0.0)
                    .content(Text::styled(a.message.get(), TextRole::Label))
                    .into_stack_child(),
            );
        }
        let db = a.database.get();
        if let Some((db, me)) = db
            .as_ref()
            .and_then(|db| Some((db, db.find_uid(a.own.get()?)?)))
        {
            match a.page.get() {
                Page::Home => sections.extend(self.account_overview(db, me)),
                Page::Add => sections.extend(self.account_form(true)),
                Page::Login => {
                    let mut rows = vec![self.login_choice(None)];
                    rows.extend(
                        db.users()
                            .iter()
                            .filter(|u| u.uid != 0 && !u.locked)
                            .map(|u| self.login_choice(Some(u))),
                    );
                    sections.push(Self::group(
                        l.text(
                            "Sign in without a password at startup",
                            "起動時にパスワードなしでログイン",
                        ),
                        rows,
                    ));
                }
                page @ (Page::Manage(uid) | Page::Password(uid) | Page::Delete(uid)) => {
                    if let Some(u) = db.find_uid(uid) {
                        if page == Page::Password(uid) {
                            sections.push(self.profile(u));
                            sections.extend(self.account_form(false));
                        } else {
                            if page != Page::Delete(uid) {
                                sections.push(self.profile(u));
                            }
                            sections.push(self.manage_user(u, page == Page::Delete(uid)));
                        }
                    }
                }
            }
        } else {
            let page = a.clone();
            sections.push(Self::setting_row(
                l.text("No users available", "表示できるユーザーはいません"),
                "",
                Button::new(l.text("Retry", "再試行")).on_click(move || {
                    page.message.set(String::new());
                    page.reload(l)
                }),
            ));
        }
        Self::page(sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_an_account_invalidates_the_selected_target() {
        let mut before = UserDatabase::with_root();
        let uid = FIRST_REGULAR_UID;
        let user = UserRecord::regular("alex", uid, uid);
        before.add(user.clone()).unwrap();
        let mut after = before.clone();
        assert!(same_account(&before, &after, uid));
        after.remove("alex").unwrap();
        assert!(!same_account(&before, &after, uid));
        after.add(user).unwrap();
        assert!(!same_account(&before, &after, uid));
    }

    #[test]
    fn password_errors_never_opt_in_to_unprotected_creation() {
        let page = AccountPage::new();
        let scroll = ScrollState::new();
        page.open(Page::Add, &scroll);
        page.name.set("alex".into());
        page.password.set_value("one");
        page.repeat.set_value("two");
        page.submit(Locale::English, &scroll);
        assert!(page.message.get().contains("match"));
        assert_eq!(page.name.get(), "alex");
        assert!(page.password.value().is_empty() && page.repeat.value().is_empty());
        page.submit(Locale::English, &scroll);
        assert_eq!(page.message.get(), "Enter a password.");
        page.without_password.set(true);
        page.current.set_value("current");
        page.open(Page::Home, &scroll);
        assert!(page.current.value().is_empty());
        assert!(!page.without_password.get());
        assert!(page.name.get().is_empty());
    }
}
