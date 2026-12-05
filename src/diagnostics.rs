//! Settings owns the system crash windows; all data and presentation contracts
//! come from AppCore. IPC and report reads never run on the UI thread.
use super::*;
use appcore::{
    Alert, SavePanel, SavePanelOptions,
    diagnostics::{self as api, CrashReport, CrashSummary},
};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Prompt,
    History,
    Details,
}
#[derive(Clone)]
struct Model {
    page: Page,
    rows: Vec<CrashSummary>,
    report: Option<CrashReport>,
    loading: bool,
    error: String,
    count: usize,
    ticket: u64,
}
enum Event {
    History(u64, Result<Vec<CrashSummary>, String>),
    Report(u64, Result<CrashReport, String>),
    Reopened(Result<(), String>),
}
struct Inner {
    model: State<Model>,
    receiver: RefCell<Receiver<Event>>,
    sender: Sender<Event>,
    alert: Alert,
    panel: RefCell<Option<SavePanel>>,
    scroll: ScrollState,
}
#[derive(Clone)]
pub(super) struct Controller(Rc<Inner>);
impl Controller {
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self(Rc::new(Inner {
            model: State::new(Model {
                page: Page::History,
                rows: Vec::new(),
                report: None,
                loading: false,
                error: String::new(),
                count: 1,
                ticket: 0,
            }),
            receiver: RefCell::new(receiver),
            sender,
            alert: Alert::new(),
            panel: RefCell::new(None),
            scroll: ScrollState::new(),
        }))
    }
    fn spawn(&self, locale: Locale, operation: impl FnOnce() -> Event + Send + 'static) {
        let sender = self.0.sender.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("diagnostics-read".into())
            .spawn(move || {
                let _ = sender.send(operation());
            })
        {
            let mut model = self.0.model.get();
            model.loading = false;
            model.error = locale.problem("Unable to start diagnostic operation:", "診断処理を開始できませんでした。", error);
            self.0.model.set(model);
        }
    }
    pub fn history(&self, locale: Locale) {
        let mut model = self.0.model.get();
        model.page = Page::History;
        model.loading = true;
        model.error.clear();
        model.ticket += 1;
        let ticket = model.ticket;
        self.0.model.set(model);
        self.spawn(locale, move || Event::History(ticket, api::history().map_err(|e| e.to_string())));
    }
    fn report(&self, id: String, prompt: bool, count: usize, locale: Locale) {
        let mut model = self.0.model.get();
        model.page = if prompt { Page::Prompt } else { Page::Details };
        model.report = None;
        model.loading = true;
        model.count = count.max(1);
        model.error.clear();
        model.ticket += 1;
        let ticket = model.ticket;
        self.0.model.set(model);
        self.spawn(locale, move || Event::Report(ticket, api::report(&id).map_err(|e| e.to_string())));
    }
    fn reopen(&self, report: CrashReport, locale: Locale) {
        let mut model = self.0.model.get();
        model.loading = true;
        self.0.model.set(model);
        self.spawn(locale, move || Event::Reopened(api::reopen(&report).map_err(|e| e.to_string())));
    }
    fn export(&self, report: CrashReport, locale: Locale) {
        let panel = SavePanel::with_file(
            SavePanelOptions {
                title: locale.text("Export Crash Report", "クラッシュレポートを書き出す").into(),
                suggested_name: report.summary.id.clone(),
                ..SavePanelOptions::default()
            },
            move |file| {
                report
                    .export_file(&file)
                    .map_err(|error| locale.problem("Unable to export report:", "レポートを書き出せませんでした。", error))
            },
        );
        panel.show();
        *self.0.panel.borrow_mut() = Some(panel);
    }
    fn poll(&self, locale: Locale) {
        while let Ok(event) = self.0.receiver.borrow_mut().try_recv() {
            let mut model = self.0.model.get();
            match event {
                Event::History(ticket, result) if ticket == model.ticket => {
                    model.loading = false;
                    match result {
                        Ok(rows) => model.rows = rows,
                        Err(e) => model.error = e,
                    }
                }
                Event::Report(ticket, result) if ticket == model.ticket => {
                    model.loading = false;
                    match result {
                        Ok(report) => model.report = Some(report),
                        Err(e) => model.error = e,
                    }
                }
                Event::Reopened(result) => {
                    model.loading = false;
                    match result {
                        Ok(()) if model.page == Page::Prompt => viewkit::request_close_key_window(),
                        Ok(()) => {}
                        Err(e) => self
                            .0
                            .alert
                            .present_error(locale.text("The application could not be reopened.", "アプリを再起動できませんでした。"), e),
                    }
                }
                _ => continue,
            }
            self.0.model.set(model);
        }
    }
    pub fn window(&self, locale: Locale) -> WindowOptions {
        WindowOptions::new(locale.text("Crash Reports", "クラッシュレポート"))
            .compact()
            .resizable(true)
    }
    pub fn view(&self, locale: Locale) -> Box<dyn View> {
        let model = self.0.model.get();
        let content: Box<dyn View> = if model.page == Page::Prompt
            && model.report.is_some()
            && !model.loading
        {
            let report = model.report.clone().unwrap();
            let reopen = self.clone();
            let detail = self.clone();
            api::crash_dialog_with_text(
                crash_prompt_text(&report.summary.name, model.count, locale),
                report.summary.package_id.is_some(),
                move || reopen.reopen(report.clone(), locale),
                move || {
                    let mut m = detail.0.model.get();
                    m.page = Page::Details;
                    detail.0.model.set(m);
                },
                viewkit::request_close_key_window,
            )
        } else {
            let history = self.clone();
            let refresh = self.clone();
            let mut header = HStack::new()
                .child(Text::new(locale.text("Crash Reports", "クラッシュレポート")).style(TextRole::TitleSmall))
                .child(Spacer::new())
                .child(
                    Button::new(locale.text("History", "履歴"))
                        .enabled(!model.loading)
                        .on_click(move || history.history(locale)),
                )
                .child(
                    Button::new(locale.text("Refresh", "更新"))
                        .enabled(!model.loading)
                        .on_click(move || refresh.history(locale)),
                );
            if let Some(report) = model
                .report
                .as_ref()
                .filter(|_| model.page == Page::Details)
            {
                let reopen = self.clone();
                let export = self.clone();
                let reopen_report = report.clone();
                let export_report = report.clone();
                header = header
                    .child(
                        Button::new(locale.text("Reopen", "再起動"))
                            .enabled(!model.loading && report.summary.package_id.is_some())
                            .on_click(move || reopen.reopen(reopen_report.clone(), locale)),
                    )
                    .child(
                        Button::new(locale.text("Export…", "書き出す…"))
                            .enabled(!model.loading)
                            .on_click(move || export.export(export_report.clone(), locale)),
                    );
            }
            let mut body = VStack::new()
                .gap(StackGap::Large)
                .alignment(StackAlignment::Stretch);
            if model.loading {
                body = body.child(Text::new(locale.text("Loading…", "読み込み中…")).tone(TextTone::Secondary));
            }
            if !model.error.is_empty() {
                body = body.child(Text::new(locale.problem("Unable to load diagnostic reports:", "診断レポートを読み込めませんでした。", &model.error)));
            } else if model.page == Page::History && !model.loading {
                if model.rows.is_empty() {
                    body =
                        body.child(Text::new(locale.text("No local crash reports.", "保存されたクラッシュレポートはありません。")).tone(TextTone::Secondary));
                }
                for report in &model.rows {
                    let detail = self.clone();
                    let id = report.id.clone();
                    body = body.child(
                        Button::new(report.name.clone())
                            .style(ButtonStyle::Ghost)
                            .content(
                                VStack::new()
                                    .gap(StackGap::Small)
                                    .child(
                                        Text::new(report.name.clone()).style(TextRole::TitleSmall),
                                    )
                                    .child(
                                        Text::new(format!(
                                            "{} · {}",
                                            report.version,
                                            time_label(report.utc_seconds, locale)
                                        ))
                                        .tone(TextTone::Secondary),
                                    ),
                            )
                            .on_click(move || detail.report(id.clone(), false, 1, locale)),
                    );
                }
            } else if let Some(report) = &model.report {
                body = body
                    .child(Text::new(report.summary.name.clone()).style(TextRole::TitleSmall))
                    .child(
                        Text::new(time_label(report.summary.utc_seconds, locale)).tone(TextTone::Secondary),
                    )
                    .child(Text::new(report.details.clone()).monospaced());
            }
            Box::new(Padding::all(Theme::current().spacing.extra_large).content(
                VStack::new().alignment(StackAlignment::Stretch).gap(StackGap::Large)
                    .child(header)
                    .child(Text::new(locale.text("Local reports are kept on this device. Exporting does not send them to mochiOS.",
                        "レポートはこのデバイスに保存されます。書き出しても mochiOS には送信されません。"))
                        .tone(TextTone::Secondary))
                    .child(Scroll::new(self.0.scroll.clone()).axis(ScrollAxis::Vertical).content(body)
                        .layout().flex_grow(1.0).flex_shrink(1.0))))
        };
        Box::new(PollLayer {
            content,
            controller: self.clone(),
            locale,
        })
    }
}

fn crash_prompt_text(name: &str, count: usize, locale: Locale) -> api::CrashDialogText {
    let (heading, message) = match locale {
        Locale::English => (
            format!("{name} closed unexpectedly"),
            format!("This device has {}. You can view the details or reopen the application.",
                locale.quantity(count, ("crash report", "crash reports"), "")),
        ),
        Locale::Japanese => (
            format!("{name} が予期せず終了しました"),
            format!("このデバイスに{count}件のクラッシュレポートが保存されています。詳細を表示するか、アプリを再起動できます。"),
        ),
    };
    api::CrashDialogText {
        accessibility_label: locale.text("Application crash report", "アプリのクラッシュレポート"),
        heading,
        message,
        details: locale.text("Details", "詳細"),
        reopen: locale.text("Reopen", "再起動"),
        close: locale.text("Close", "閉じる"),
    }
}

fn time_label(seconds: Option<u64>, locale: Locale) -> String {
    let unavailable = locale.text("Time unavailable", "時刻を取得できません");
    let Some(seconds) = seconds else {
        return unavailable.into();
    };
    let Some((year, month, day)) = i64::try_from(seconds / 86_400)
        .ok()
        .and_then(super::civil_date)
    else {
        return unavailable.into();
    };
    format!(
        "{} {:02}:{:02}:{:02} UTC",
        locale.date(year, month, day),
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}

struct PollLayer {
    content: Box<dyn View>,
    controller: Controller,
    locale: Locale,
}
impl View for PollLayer {
    fn measure(&self, constraints: Constraints, context: &mut MeasureContext<'_>) -> Size {
        self.content.measure(constraints, context)
    }
    fn paint(&self, bounds: Rect, context: &mut PaintContext<'_>) {
        self.controller.poll(self.locale);
        self.content.paint(bounds, context);
        if self.controller.0.model.get().loading {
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

pub(super) fn requested() -> bool {
    std::env::args().any(|arg| arg == "--diagnostics" || arg.starts_with("--show-crash="))
}
pub(super) struct CrashApp {
    controller: Controller,
    locale: Locale,
}
impl App for CrashApp {
    type Body = Box<dyn View>;
    fn new() -> Self {
        let controller = Controller::new();
        let locale = Locale::from_preference(&Preferences::load().language);
        let id =
            std::env::args().find_map(|arg| arg.strip_prefix("--show-crash=").map(str::to_owned));
        let count = std::env::args()
            .find_map(|arg| {
                arg.strip_prefix("--crash-count=")
                    .and_then(|n| n.parse::<usize>().ok())
            })
            .unwrap_or(1)
            .clamp(1, 128);
        if let Some(id) = id {
            controller.report(id, true, count, locale);
        } else {
            controller.history(locale);
        }
        Self { controller, locale }
    }
    fn window(&self) -> WindowOptions {
        self.controller.window(self.locale)
    }
    fn body(&self, _context: &ViewContext) -> Self::Body {
        self.controller.view(self.locale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use viewkit::{draw_command::DisplayList, typography::TextMeasurer};

    #[test]
    fn translated_crash_copy_uses_the_shared_dialog_and_keeps_its_actions() {
        for locale in Locale::AVAILABLE {
            let text = crash_prompt_text("Example", 2, locale);
            let label = text.accessibility_label;
            let details = text.details;
            let reopen = text.reopen;
            let close = text.close;
            let dialog = api::crash_dialog_with_text(text, false, || {}, || {}, || {});
            let theme = Theme::MATERIAL_DARK;
            let mut list = DisplayList::new();
            let mut text = TextMeasurer::new();
            let mut nodes = Vec::new();
            let bounds = Rect::new(0.0, 0.0, 640.0, 480.0);
            dialog.paint(bounds, &mut PaintContext::new(&mut list, &theme, &theme.typography, &mut text)
                .with_accessibility_nodes(&mut nodes));
            assert!(nodes.iter().any(|node| node.role == AccessibilityRole::Dialog && node.label.as_deref() == Some(label)));
            for (name, enabled) in [(details, true), (reopen, false), (close, true)] {
                assert!(nodes.iter().any(|node| node.role == AccessibilityRole::Button
                    && node.label.as_deref() == Some(name) && node.enabled == enabled));
            }
        }
    }
}
