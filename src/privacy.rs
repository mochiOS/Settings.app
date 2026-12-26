//! Device-wide data sharing preferences. Protected writes use the existing
//! administrator-operation broker; this app never replaces the system record.
use viewkit::theme::component_metrics::navigation as ui_size;
use super::*;
#[cfg(target_os = "mochios")]
use mochios_device_consent::ConsentStore;
use mochios_device_consent::{ConsentRecord, DataCategory, documents::Documents};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone)]
struct Model {
    record: ConsentRecord,
    busy: bool,
    message: String,
}
struct Inner {
    documents: Option<Documents>,
    model: State<Model>,
    choices: [State<usize>; 3],
    interactions: [SegmentedControlInteractionState; 3],
    legal_confirmed: State<bool>,
    legal_interaction: SwitchInteractionState,
    details: State<bool>,
    receiver: RefCell<Receiver<Result<ConsentRecord, String>>>,
    sender: Sender<Result<ConsentRecord, String>>,
}
#[derive(Clone)]
pub(super) struct Controller(Rc<Inner>);
impl Controller {
    pub fn new(locale: Locale) -> Self {
        #[cfg(target_os = "mochios")]
        let root = std::path::PathBuf::from("/system/resources/legal");
        #[cfg(not(target_os = "mochios"))]
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../installer/legal");
        let documents = Documents::load(&root).ok();
        #[cfg(target_os = "mochios")]
        let loaded = ConsentStore::system().load();
        #[cfg(not(target_os = "mochios"))]
        let loaded: std::io::Result<ConsentRecord> = Ok(ConsentRecord::default());
        let (record, message) = match loaded {
            Ok(record) => (record, String::new()),
            Err(_) => (
                ConsentRecord::default(),
                locale.text("Device privacy settings could not be read.", "このデバイスのプライバシー設定を読み込めませんでした。").into(),
            ),
        };
        let choices = selected_choices(&record).map(State::new);
        let (sender, receiver) = mpsc::channel();
        Self(Rc::new(Inner {
            documents,
            model: State::new(Model {
                record,
                busy: false,
                message,
            }),
            choices,
            interactions: std::array::from_fn(|_| SegmentedControlInteractionState::new()),
            legal_confirmed: State::new(false),
            legal_interaction: SwitchInteractionState::new(),
            details: State::new(false),
            receiver: RefCell::new(receiver),
            sender,
        }))
    }
    fn save(&self, locale: Locale) {
        let Some(documents) = &self.0.documents else {
            return;
        };
        let mut model = self.0.model.get();
        if model.busy {
            return;
        }
        let values = self.0.choices.each_ref().map(|s| s.get());
        if values.iter().any(|v| *v > 1) {
            return;
        }
        let choices = values.map(|v| v == 1);
        let legal = self.0.legal_confirmed.get();
        let digest = documents.bundle_hash();
        if !documents.legal_matches(&model.record) && !legal {
            return;
        }
        model.busy = true;
        model.message = locale.text("Waiting for administrator approval…", "管理者の承認を待っています…").into();
        self.0.model.set(model);
        let sender = self.0.sender.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("privacy-settings".into())
            .spawn(move || {
                let _ = sender.send(apply(choices, legal, digest, locale));
            })
        {
            let mut model = self.0.model.get();
            model.busy = false;
            model.message = locale.problem("Could not start privacy settings operation:", "プライバシー設定の変更を開始できませんでした。", error);
            self.0.model.set(model);
        }
    }
    fn poll(&self, locale: Locale) {
        while let Ok(result) = self.0.receiver.borrow_mut().try_recv() {
            let mut model = self.0.model.get();
            model.busy = false;
            match result {
                Ok(record) => {
                    model.record = record;
                    model.message = locale.text("Data sharing preferences saved.", "データ共有の設定を保存しました。").into();
                    self.0.legal_confirmed.set(false);
                }
                Err(message) => model.message = message,
            }
            self.0.model.set(model);
        }
    }
    pub fn view(&self, locale: Locale) -> Box<dyn View> {
        if !mochios_device_consent::REPORTING_ENABLED {
            return Box::new(Text::body(locale.text(
                "Usage statistics and automatic diagnostic reports are off. Local reports stay on this device.",
                "利用統計と診断情報の自動送信は停止中です。ローカルのレポートはこの端末に保存されます。",
            )));
        }
        let model = self.0.model.get();
        let mut body = VStack::new()
            .alignment(StackAlignment::Stretch)
            .gap(StackGap::Medium);
        let mut legal_ready = false;
        let mut changed = false;
        if let Some(documents) = &self.0.documents {
            let titles = [
                locale.text("Usage & Diagnostics", "利用状況と診断"),
                locale.text("Crash Reports", "クラッシュレポート"),
                locale.text("Update Results", "更新結果"),
            ];
            legal_ready = documents.legal_matches(&model.record);
            if !legal_ready {
                let licenses = documents
                    .catalog
                    .licenses
                    .iter()
                    .map(|l| {
                        format!(
                            "{} — {}\n{}\n{}",
                            l.name,
                            l.license,
                            documents.text(&l.copyright_file),
                            documents.text(&l.body_file)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let text = format!("{}\n{}\n\n{}\n{}\n\n{}\n{}",
                    locale.text("Terms of Use", "利用規約"), documents.text("terms.txt"),
                    locale.text("Privacy Policy", "プライバシーポリシー"), documents.text("privacy.txt"),
                    locale.text("Open Source Licenses", "オープンソースライセンス"), licenses);
                body = body.child(Scroll::vertical(Text::body(text)).height(Theme::current().typography.body.line_height * ui_size::VISIBLE_LINES));
                let label = locale.text("Confirm Legal Documents", "規約とライセンスを確認");
                let confirm = Switch::with_interaction(self.0.legal_confirmed.binding(), self.0.legal_interaction.clone())
                    .accessibility_label(label).enabled(!model.busy);
                body = body.child(SettingsRow::new(label, confirm).description(locale.text(
                    "I agree to the Terms of Use and confirm that I have reviewed the Privacy Policy and open source licenses.",
                    "利用規約に同意し、プライバシーポリシーとオープンソースライセンスを確認しました。",
                )));
            }
            let language = locale.language_tag();
            if locale == Locale::Japanese && DataCategory::ALL.into_iter().any(|category| !documents.policy(category).text.contains_key(language)) {
                body = body.child(Text::caption("日本語版がないデータ共有の説明は、英語の原文で表示されます。"));
            }
            for (index, category) in DataCategory::ALL.into_iter().enumerate() {
                let disclosure = documents.disclosure(category, language);
                let choice = self.0.choices[index].get();
                changed |= model.record.permission(category).is_none_or(|p| {
                    usize::from(p.agreed()) != choice
                        || p.policy_version != category.policy_version()
                });
                let control = SegmentedControl::with_interaction(
                    self.0.choices[index].binding(),
                    self.0.interactions[index].clone(),
                )
                .accessibility_label(titles[index])
                .disabled_item(2, locale.text("Choose…", "選択…"))
                .item(0, locale.text("Don't Allow", "許可しない"))
                .item(1, locale.text("Allow", "許可する"))
                .enabled(!model.busy);
                body = body.child(
                    SettingsRow::new(titles[index], control)
                        .description(documents.text(&disclosure.summary_file)),
                );
                if self.0.details.get() {
                    let text = disclosure
                        .fields
                        .iter()
                        .map(|f| format!("{}\n{}", f.title, documents.text(&f.file)))
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    body = body.child(Text::body(text));
                }
            }
        } else {
            body = body.child(Text::body(locale.text("Privacy documents could not be loaded.", "プライバシー関連の文書を読み込めませんでした。")));
        }
        body = body.child(Text::caption(locale.text(
            "These choices apply to this device. Changes take effect only after you save. Crash uploading is not connected in this version.",
            "設定はこのデバイスに適用され、保存すると反映されます。このバージョンではクラッシュレポートを送信しません。",
        )));
        let details = self.0.details.clone();
        let save = self.clone();
        let ready = self.0.documents.is_some()
            && (legal_ready || self.0.legal_confirmed.get())
            && self.0.choices.iter().all(|s| s.get() < 2)
            && (changed || !legal_ready)
            && !model.busy
            && cfg!(target_os = "mochios");
        body = body.child(
            HStack::new()
                .gap(StackGap::Small)
                .child(
                    Button::new(if self.0.details.get() {
                        locale.text("Hide Details", "詳細を閉じる")
                    } else {
                        locale.text("Show Details", "詳細を表示")
                    })
                    .style(ButtonStyle::Ghost)
                    .on_click(move || details.set(!details.get())),
                )
                .child(
                    Button::new(if model.busy {
                        locale.text("Saving…", "保存中…")
                    } else {
                        locale.text("Save Choices…", "選択内容を保存…")
                    })
                    .style(ButtonStyle::Accent)
                    .enabled(ready)
                    .on_click(move || save.save(locale)),
                ),
        );
        if !cfg!(target_os = "mochios") {
            body = body.child(Text::caption(locale.text(
                "Saving device privacy choices is available on mochiOS.", "デバイスのプライバシー設定は mochiOS で保存できます。",
            )));
        }
        if !model.message.is_empty() {
            body = body.child(Text::body(model.message));
        }
        Box::new(PollLayer {
            content: Box::new(body),
            controller: self.clone(),
            locale,
        })
    }
}
#[cfg(target_os = "mochios")]
fn apply(choices: [bool; 3], legal: bool, digest: [u8; 32], locale: Locale) -> Result<ConsentRecord, String> {
    let mut bytes = [0; 40];
    let length = mochi_user_platform::capability::administrator::encode_device_privacy(
        choices, legal, &digest, &mut bytes,
    )
    .map_err(|_| locale.text("Invalid privacy operation.", "プライバシー設定の操作が無効です。").to_owned())?;
    mochi_user_platform::administration::perform(&bytes[..length]).map_err(|error| match error
        .errno()
    {
        Some(13) => locale.text("Administrator approval was not granted. No changes were saved.", "管理者の承認が得られなかったため、変更は保存されませんでした。").to_owned(),
        Some(11) => locale.text("Another protected operation is in progress. Try again.", "承認が必要な別の操作が実行中です。完了後にもう一度お試しください。").to_owned(),
        _ => locale.problem("Data sharing preferences could not be saved:", "データ共有の設定を保存できませんでした。", error.raw()),
    })?;
    ConsentStore::system()
        .load()
        .map_err(|_| locale.text("Saved privacy settings could not be read.", "保存後のプライバシー設定を読み込めませんでした。").into())
}
#[cfg(not(target_os = "mochios"))]
fn apply(_: [bool; 3], _: bool, _: [u8; 32], locale: Locale) -> Result<ConsentRecord, String> {
    Err(locale.text("Device privacy changes require mochiOS administrator authentication.", "プライバシー設定の変更には mochiOS の管理者認証が必要です。").into())
}
struct PollLayer {
    content: Box<dyn View>,
    controller: Controller,
    locale: Locale,
}
impl View for PollLayer {
    fn measure(&self, c: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.content.measure(c, context)
    }
    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        self.controller.poll(self.locale);
        self.content.paint(bounds, context);
        if self.controller.0.model.get().busy {
            context.request_redraw_in_at(bounds, Instant::now() + Duration::from_millis(50));
        }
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

fn selected_choices(record: &ConsentRecord) -> [usize; 3] {
    DataCategory::ALL.map(|category| {
        record
            .permission(category)
            .filter(|permission| permission.policy_version == category.policy_version())
            .map_or(2, |permission| usize::from(permission.agreed()))
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_or_outdated_permission_requires_a_new_explicit_choice() {
        let mut record = ConsentRecord::default();
        assert_eq!(selected_choices(&record), [2; 3]);
        record.set_permission(
            DataCategory::UsageDiagnostics,
            true,
            "placeholder-2",
            1_800_000_000,
        );
        record.set_permission(
            DataCategory::CrashReports,
            false,
            "placeholder-2",
            1_800_000_000,
        );
        record.set_permission(
            DataCategory::UpdateResults,
            true,
            "old-policy",
            1_800_000_000,
        );
        assert_eq!(selected_choices(&record), [1, 0, 2]);
    }
}
