use super::*;
use appcore::prelude::{ContentType, OpenPanel, OpenPanelOptions};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

const MENU_SIZE: u32 = 64;
const PNG_FILES: [(&str, u32); 5] = [
    ("64.png", MENU_SIZE),
    ("128.png", 128),
    ("256.png", 256),
    ("512.png", 512),
    ("1024.png", 1024),
];
const BITMAP: (&str, u32) = ("512.bmp", 512);
const MAX_INPUT: usize = 16 * 1024 * 1024;

fn files() -> impl Iterator<Item = (&'static str, u32)> {
    PNG_FILES.into_iter().chain([BITMAP])
}

fn library() -> io::Result<PathBuf> {
    #[cfg(target_os = "mochios")]
    {
        let user = accounts::current()?;
        if !matches!(Path::new(&user.name).components().collect::<Vec<_>>().as_slice(),
            [std::path::Component::Normal(name)] if *name == std::ffi::OsStr::new(&user.name))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Path::new("/libraries/users").join(user.name))
    }
    #[cfg(not(target_os = "mochios"))]
    {
        let root = std::env::var_os("MOCHIOS_PREVIEW_CONFIG_ROOT")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join(".local/share/mochios-preview"))
            })
            .ok_or(io::ErrorKind::NotFound)?;
        Ok(root)
    }
}

fn directory(root: &Path, create: bool) -> io::Result<PathBuf> {
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = root.join("profile");
    if create {
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    if !fs::symlink_metadata(&dir)?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(dir)
}

// Never mix generations. A published directory supersedes .previous even
// when damaged. .incoming may hold an unfinished edit or a deleted photo.
#[derive(Clone)]
enum SavedPhoto {
    Loading,
    Empty,
    Ready(ImageData),
    Unreadable,
    Unavailable,
}

fn load(root: &Path) -> io::Result<SavedPhoto> {
    let dir = directory(root, false)?;
    let mut active = dir.join("avatar");
    if !active.try_exists()? {
        active = dir.join(".previous");
    }
    if !fs::symlink_metadata(&active)?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut missing = SavedPhoto::Unreadable;
    for (name, size) in files() {
        match read_variant(&active.join(name), size) {
            Ok(photo) => return Ok(SavedPhoto::Ready(photo)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::NotFound
                ) => {}
            Err(_) => missing = SavedPhoto::Unavailable,
        }
    }
    Ok(missing)
}

fn read_variant(path: &Path, size: u32) -> io::Result<ImageData> {
    let cap = u64::from(size).pow(2) * 4 + 65536;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > cap {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(cap + 1)
        .read_to_end(&mut bytes)?;
    let format = image::ImageFormat::from_path(path).map_err(|_| io::ErrorKind::InvalidData)?;
    let reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    if bytes.len() as u64 > cap || reader.into_dimensions().ok() != Some((size, size)) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let decoded = image::load_from_memory_with_format(&bytes, format)
        .map_err(|_| io::ErrorKind::InvalidData)?;
    let pixels = if size == MENU_SIZE {
        decoded.into_rgba8()
    } else {
        resized_photo(&photo_pixels(decoded), MENU_SIZE)
    };
    ImageData::from_rgba8(MENU_SIZE, MENU_SIZE, pixels.into_raw())
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

// The weighted RGBA16 buffer alone can cost eight bytes per cropped pixel.
fn check_photo_budget(width: u32, height: u32, alpha: bool) -> io::Result<()> {
    const MAX_WEIGHTED: u64 = 128 * 1024 * 1024;
    if alpha && u64::from(width.min(height)).pow(2) > MAX_WEIGHTED / 8 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(())
}

fn decode(bytes: &[u8]) -> io::Result<image::DynamicImage> {
    use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
    let invalid = |_| io::Error::from(io::ErrorKind::InvalidData);
    if bytes.len() > MAX_INPUT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    if !matches!(
        reader.format(),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
    ) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    const MAX_DECODED: u64 = 96 * 1024 * 1024;
    limits.max_alloc = Some(MAX_DECODED);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    check_photo_budget(width, height, decoder.color_type().has_alpha())?;
    if decoder.total_bytes() > MAX_DECODED {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let orientation = decoder.orientation().map_err(invalid)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(invalid)?;
    image.apply_orientation(orientation);
    let edge = image.width().min(image.height());
    if width == height {
        return Ok(image);
    }
    Ok(image.crop_imm(
        (image.width() - edge) / 2,
        (image.height() - edge) / 2,
        edge,
        edge,
    ))
}

// Only remove the known derivatives. Never follow a substituted directory
// or recursively remove unrelated files in a user's library.
fn discard(dir: &Path) -> io::Result<()> {
    if !dir.try_exists()? {
        return Ok(());
    }
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    for (name, _) in files() {
        match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    fs::remove_dir(dir)
}

fn write_variant(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

// Triangle filtering operates on independent channels. Weight colors by
// coverage first so invisible source pixels cannot tint the visible edge.
fn photo_pixels(source: image::DynamicImage) -> image::DynamicImage {
    if !source.color().has_alpha() {
        return source;
    }
    let rgba = source.into_rgba8();
    if rgba.pixels().all(|p| p[3] == 255) {
        return image::DynamicImage::ImageRgba8(rgba);
    }
    let weighted = image::ImageBuffer::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0.map(u16::from);
        image::Rgba([r * a, g * a, b * a, 255 * a])
    });
    image::DynamicImage::ImageRgba16(weighted)
}

fn resized_photo(source: &image::DynamicImage, size: u32) -> image::RgbaImage {
    let scaled = source.resize_exact(size, size, image::imageops::FilterType::Triangle);
    let image::DynamicImage::ImageRgba16(weighted) = scaled else {
        return scaled.into_rgba8();
    };
    image::RgbaImage::from_fn(size, size, |x, y| {
        let [r, g, b, a] = weighted.get_pixel(x, y).0.map(u32::from);
        let alpha = (a + 127) / 255;
        if alpha == 0 {
            return image::Rgba([0; 4]);
        }
        let channel = |c: u32| ((c * 255 + a / 2) / a).min(255) as u8;
        image::Rgba([channel(r), channel(g), channel(b), alpha as u8])
    })
}

fn render(dir: &Path, source: image::DynamicImage) -> io::Result<ImageData> {
    use image::ImageFormat;
    let source = photo_pixels(source);
    let mut preview = None;
    for (name, size) in PNG_FILES {
        let square = resized_photo(&source, size);
        let mut encoded = Cursor::new(Vec::new());
        square
            .write_to(&mut encoded, ImageFormat::Png)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        write_variant(&dir.join(name), encoded.get_ref())?;
        if size == BITMAP.1 {
            // The 24-bit fallback has no alpha channel.
            let rgb = image::RgbImage::from_fn(size, size, |x, y| {
                let [r, g, b, a] = square.get_pixel(x, y).0.map(u16::from);
                image::Rgb([r, g, b].map(|c| (255 - ((255 - c) * a + 127) / 255) as u8))
            });
            encoded.get_mut().clear();
            encoded.set_position(0);
            rgb.write_to(&mut encoded, ImageFormat::Bmp)
                .map_err(|_| io::ErrorKind::InvalidData)?;
            write_variant(&dir.join(BITMAP.0), encoded.get_ref())?;
        }
        if size == MENU_SIZE {
            preview = Some(
                ImageData::from_rgba8(size, size, square.into_raw())
                    .map_err(|_| io::ErrorKind::InvalidData)?,
            );
        }
    }
    preview.ok_or(io::ErrorKind::InvalidData.into())
}

struct Publication {
    visible: SavedPhoto,
    confirmed: bool,
}

fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

// A previous rename may be visible but not durable yet. Never remove its
// fallback until the containing directory has been synced successfully.
fn prepare(
    root: &Path,
    create: bool,
    sync: &impl Fn(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let dir = directory(root, create)?;
    sync(root)?;
    let active = dir.join("avatar");
    let old = dir.join(".previous");
    if old.try_exists()? && !active.try_exists()? {
        fs::rename(&old, &active)?;
    }
    sync(&dir)?;
    Ok(dir)
}

fn cleanup(dir: &Path, sync: &impl Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    let old = dir.join(".previous");
    let stage = dir.join(".incoming");
    if old.try_exists()? || stage.try_exists()? {
        discard(&old)?;
        discard(&stage)?;
        sync(dir)?;
    }
    Ok(())
}

fn observed(root: &Path) -> SavedPhoto {
    match load(root) {
        Ok(photo) => photo,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Only preview may start without a user library.
            #[cfg(target_os = "mochios")]
            if !fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
                return SavedPhoto::Unavailable;
            }
            SavedPhoto::Empty
        }
        Err(_) => SavedPhoto::Unavailable,
    }
}

fn require_readable(photo: SavedPhoto) -> io::Result<SavedPhoto> {
    match photo {
        SavedPhoto::Ready(_) => Ok(photo),
        SavedPhoto::Unavailable => Err(io::Error::other("profile photo unavailable")),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn confirm(root: &Path) -> io::Result<Publication> {
    let dir = prepare(root, false, &sync_directory)?;
    let visible = if dir.join("avatar").try_exists()? {
        require_readable(load(root)?)?
    } else {
        SavedPhoto::Empty
    };
    // Verify the new generation before retiring its fallback.
    cleanup(&dir, &sync_directory)?;
    Ok(Publication {
        visible,
        confirmed: true,
    })
}

fn store(root: &Path, bytes: Option<&[u8]>) -> io::Result<Publication> {
    publish(root, bytes, sync_directory)
}

fn publish(
    root: &Path,
    bytes: Option<&[u8]>,
    sync: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<Publication> {
    let dir = prepare(root, bytes.is_some(), &sync)?;
    // Explicit deletion also handles corrupt photos. Do not discard a
    // fallback for a transient read failure on a subsequent replacement.
    if bytes.is_some() && dir.join(".previous").try_exists()? {
        require_readable(load(root)?)?;
    }
    cleanup(&dir, &sync)?;
    let active = dir.join("avatar");
    let old = dir.join(".previous");
    let stage = dir.join(".incoming");
    let Some(bytes) = bytes else {
        // Even a failed rename can have changed the namespace. Never replay it.
        let confirmed = fs::rename(&active, &stage).is_ok()
            && sync(&dir).is_ok()
            && discard(&stage).is_ok()
            && sync(&dir).is_ok();
        return Ok(Publication {
            visible: observed(root),
            confirmed,
        });
    };
    let source = decode(bytes)?;
    fs::create_dir(&stage)?;
    let result = (|| {
        let preview = render(&stage, source)?;
        sync(&stage)?;
        let replacing = active.try_exists()?;
        if replacing {
            fs::rename(&active, &old)?;
            sync(&dir)?;
        }
        // If the move or the following sync fails, the visible set may
        // already have changed. Preserve both generations for confirmation.
        if fs::rename(&stage, &active).is_err() {
            return Ok(Publication {
                visible: observed(root),
                confirmed: false,
            });
        }
        let confirmed =
            sync(&dir).is_ok() && (!replacing || (discard(&old).is_ok() && sync(&dir).is_ok()));
        Ok(Publication {
            visible: SavedPhoto::Ready(preview),
            confirmed,
        })
    })();
    if result.is_err() {
        let _ = discard(&stage);
    }
    result
}

enum Edit {
    Choose(appcore::DocumentFile),
    Remove,
    RetrySync,
}

#[derive(Clone)]
struct Editor {
    busy: State<bool>,
    failed: State<Option<io::ErrorKind>>,
    pending: State<bool>,
    changed: State<Option<SavedPhoto>>,
    subscription: Rc<RefCell<Option<UiSubscription>>>,
}

impl Editor {
    fn start(&self, edit: Edit) {
        if self.busy.get() {
            return;
        }
        self.failed.set(None);
        let (tx, rx) = mpsc::sync_channel::<io::Result<Publication>>(1);
        let pending = self.pending.clone();
        let (busy, failed, changed) =
            (self.busy.clone(), self.failed.clone(), self.changed.clone());
        let Ok(subscription) = UiSubscription::new(move || {
            if let Ok(result) = rx.try_recv() {
                match result {
                    Ok(photo) => {
                        pending.set(!photo.confirmed);
                        changed.set(Some(photo.visible));
                    }
                    Err(error) => failed.set(Some(error.kind())),
                }
                busy.set(false);
            }
        }) else {
            self.failed.set(Some(io::ErrorKind::Other));
            return;
        };
        let wake = subscription.notifier();
        self.busy.set(true);
        self.subscription.replace(Some(subscription));
        if std::thread::Builder::new()
            .name("profile-photo".into())
            .spawn(move || {
                let result = (|| -> io::Result<_> {
                    if accounts::data_read_only() {
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    let root = library()?;
                    match edit {
                        Edit::Choose(file) => {
                            let bytes = file.read_limited(MAX_INPUT)?;
                            #[cfg(not(target_os = "mochios"))]
                            fs::create_dir_all(&root)?;
                            store(&root, Some(&bytes))
                        }
                        Edit::Remove => store(&root, None),
                        Edit::RetrySync => confirm(&root),
                    }
                })();
                if tx.send(result).is_ok() {
                    wake.notify();
                }
            })
            .is_err()
        {
            self.busy.set(false);
            self.failed.set(Some(io::ErrorKind::Other));
        }
    }
}

pub(super) struct ProfilePhoto {
    pub panel: OpenPanel,
    initial: Rc<CatalogRead<SavedPhoto>>,
    editor: Editor,
}

impl ProfilePhoto {
    pub fn new(locale: Locale) -> Self {
        let editor = Editor {
            busy: State::new(false),
            failed: State::new(None),
            pending: State::new(false),
            changed: State::new(None),
            subscription: Default::default(),
        };
        let handler = editor.clone();
        let panel = OpenPanel::with_file(
            OpenPanelOptions {
                title: locale
                    .text("Choose a profile photo", "プロフィール写真を選択")
                    .to_owned(),
                allowed_content_types: ["image/png", "image/jpeg", "image/webp"]
                    .into_iter()
                    .filter_map(|kind| ContentType::parse(kind).ok())
                    .collect(),
                ..Default::default()
            },
            move |file| {
                handler.start(Edit::Choose(file));
                Ok(())
            },
        );
        Self {
            panel,
            initial: Rc::new(CatalogRead::new()),
            editor,
        }
    }

    pub fn saving(&self) -> bool {
        self.editor.busy.get()
    }

    fn saved(&self) -> SavedPhoto {
        self.editor.changed.get().unwrap_or_else(|| {
            self.initial
                .get(|| {
                    let root = library().map_err(|_| ())?;
                    Ok(observed(&root))
                })
                .map(|result| result.unwrap_or(SavedPhoto::Unavailable))
                .unwrap_or(SavedPhoto::Loading)
        })
    }

    pub fn image(&self) -> Option<ImageData> {
        match self.saved() {
            SavedPhoto::Ready(photo) => Some(photo),
            _ => None,
        }
    }

    pub fn controls(&self, l: Locale, read_only: bool) -> StackChild {
        let editor = self.editor.clone();
        if editor.pending.get() {
            let busy = editor.busy.get();
            let message = if busy {
                l.text("Confirming changes…", "保存状態を確認中…")
            } else if editor.failed.get().is_some() {
                l.text(
                    "Could not confirm changes. Check the drive and retry.",
                    "変更を確認できませんでした。ディスクの状態を確認して再試行してください。",
                )
            } else {
                l.text(
                    "Could not confirm the saved photo. Check the current state again.",
                    "写真の保存状態を確認できませんでした。もう一度確認してください。",
                )
            };
            let retry = Button::new(l.text("Check again", "もう一度確認"))
                .enabled(!read_only && !busy)
                .on_click(move || editor.start(Edit::RetrySync));
            let content = VStack::new()
                .alignment(StackAlignment::Start)
                .gap(StackGap::Small)
                .child(Text::caption(message))
                .child(retry);
            return Padding::symmetric(Theme::current().spacing.large, 0.0)
                .content(content)
                .into_stack_child()
                .flex_shrink(0.0);
        }
        let panel = self.panel.clone();
        let saved = self.saved();
        if matches!(saved, SavedPhoto::Unavailable) && !editor.busy.get() {
            let initial = self.initial.clone();
            let retry =
                Button::new(l.text("Reload photo", "写真を再読み込み")).on_click(move || {
                    initial.subscription.borrow_mut().take();
                    initial.result.set(None);
                    editor.failed.set(None);
                    editor.changed.set(None);
                });
            let content = VStack::new()
                .alignment(StackAlignment::Start)
                .gap(StackGap::Small)
                .child(Text::caption(l.text(
                    "Could not access the photo.",
                    "写真にアクセスできませんでした。",
                )))
                .child(retry);
            return Padding::symmetric(Theme::current().spacing.large, 0.0)
                .content(content)
                .into_stack_child()
                .flex_shrink(0.0);
        }
        let enabled = !read_only && !editor.busy.get() && !matches!(saved, SavedPhoto::Loading);
        let mut row = HStack::new().gap(StackGap::Small).child(
            Button::new(l.text("Choose photo…", "写真を選択…"))
                .enabled(enabled)
                .on_click(move || panel.show()),
        );
        if matches!(saved, SavedPhoto::Ready(_) | SavedPhoto::Unreadable) {
            row = row.child(
                Button::new(l.text("Remove photo", "写真を削除"))
                    .enabled(enabled)
                    .on_click(move || editor.start(Edit::Remove)),
            );
        }
        let mut content = VStack::new()
            .alignment(StackAlignment::Start)
            .gap(StackGap::Small)
            .child(row);
        if self.editor.busy.get() {
            content = content.child(Text::caption(l.text("Saving…", "保存中…")));
        } else if let Some(error) = self.editor.failed.get() {
            content = content.child(Text::caption(match error {
                io::ErrorKind::FileTooLarge => l.text(
                    "Use up to 16 MiB. For images with alpha, keep the shorter side at 4096 px or less.",
                    "16 MiB 以下の写真を選んでください。透過対応の画像は短辺 4096 px までです。",
                ),
                io::ErrorKind::InvalidData => l.text(
                    "Choose a readable PNG, JPEG or WebP image.",
                    "読み込める PNG、JPEG、WebP 画像を選択してください。",
                ),
                io::ErrorKind::StorageFull => l.text(
                    "Free some disk space and try again.",
                    "ディスクの空き容量を増やしてから、もう一度お試しください。",
                ),
                _ => l.text(
                    "Could not save changes to your photo.",
                    "プロフィール写真の変更を保存できませんでした。",
                ),
            }));
        } else if matches!(saved, SavedPhoto::Loading) {
            content = content.child(Text::caption(l.text("Loading photo…", "写真を読み込み中…")));
        } else if matches!(saved, SavedPhoto::Unreadable) {
            content = content.child(Text::caption(l.text(
                "This photo is damaged. Choose a new photo or remove it.",
                "写真を読み込めません。新しい写真を選ぶか、写真を削除してください。",
            )));
        }
        Padding::symmetric(Theme::current().spacing.large, 0.0)
            .content(content)
            .into_stack_child()
            .flex_shrink(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_read_failure_offers_reload_even_on_protected_data() {
        use crate::layout_tests::{app_in, paint};
        for locale in Locale::AVAILABLE {
            let app = app_in(locale);
            app.section.set(Section::Account.index());
            app.photo.initial.result.set(Some(Err(())));
            for protected in [true, false] {
                app.account.read_only.set(protected);
                for theme in [Theme::LIGHT, Theme::DARK] {
                    let (_, nodes) = paint(&app, 640.0, &theme);
                    let retry = locale.text("Reload photo", "写真を再読み込み");
                    assert!(
                        nodes
                            .iter()
                            .any(|n| n.enabled && n.label.as_deref() == Some(retry))
                    );
                    let choose = locale.text("Choose photo…", "写真を選択…");
                    assert!(!nodes.iter().any(|n| n.label.as_deref() == Some(choose)));
                }
            }
        }
    }

    #[test]
    fn a_broken_menu_icon_recovers_only_from_the_same_account_and_generation() {
        let base = std::env::temp_dir().join(format!(
            "profile-recovery-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let user = base.join("alice");
        let other = base.join("bob");
        let profile = user.join("profile");
        let live = profile.join("avatar");
        let other_live = other.join("profile/avatar");
        fs::create_dir_all(&live).unwrap();
        fs::create_dir_all(&other_live).unwrap();
        let sample = image::RgbImage::from_pixel(128, 128, image::Rgb([42u8, 72, 14]));
        sample.save(other_live.join("128.png")).unwrap();
        for name in [".incoming", ".previous"] {
            let scratch = profile.join(name);
            fs::create_dir(&scratch).unwrap();
            sample.save(scratch.join("128.png")).unwrap();
        }
        fs::write(live.join("64.png"), b"damaged").unwrap();
        assert!(matches!(load(&user), Ok(SavedPhoto::Unreadable)));
        sample.save(live.join("128.png")).unwrap();
        let SavedPhoto::Ready(photo) = load(&user).unwrap() else {
            panic!("secondary size unavailable")
        };
        assert_eq!(photo.dimensions(), (64, 64));
        fs::remove_file(live.join("128.png")).unwrap();
        store(&user, None).unwrap();
        assert!(load(&user).is_err());
        assert!(matches!(load(&other), Ok(SavedPhoto::Ready(_))));
        discard(&other_live).unwrap();
        for dir in [profile, user, other.join("profile"), other, base] {
            fs::remove_dir(dir).unwrap();
        }
    }

    #[test]
    fn interrupted_photo_write_never_publishes_partial_sizes_and_allows_retry() {
        let root = std::env::temp_dir().join(format!(
            "profile-interruption-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let profile = directory(&root, true).unwrap();
        let stage = profile.join(".incoming");
        let live = profile.join("avatar");
        fs::create_dir(&stage).unwrap();
        let next = image::RgbImage::from_pixel(64, 64, image::Rgb([11u8, 22, 33]));
        next.save(stage.join("64.png")).unwrap();
        fs::write(stage.join("256.png"), b"partial").unwrap();
        assert!(matches!(load(&root), Err(e) if e.kind() == io::ErrorKind::NotFound));

        fs::create_dir(&live).unwrap();
        let original = image::RgbImage::from_pixel(64, 64, image::Rgb([88u8, 77, 66]));
        original.save(live.join("64.png")).unwrap();
        let visible_pixel = || {
            let SavedPhoto::Ready(photo) = load(&root).unwrap() else {
                panic!("missing saved photo")
            };
            photo.premultiplied_rgba8()[..4].to_vec()
        };
        assert_eq!(visible_pixel(), [88, 77, 66, 255]);
        let bytes = fs::read(stage.join("64.png")).unwrap();
        store(&root, Some(&bytes)).unwrap();
        assert_eq!(visible_pixel(), [11, 22, 33, 255]);
        assert!(!stage.exists());
        assert!(!profile.join(".previous").exists());
        for (name, size) in files() {
            read_variant(&live.join(name), size).unwrap();
        }
        store(&root, None).unwrap();
        fs::remove_dir(profile).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn failed_directory_sync_preserves_fallback_until_confirmation() {
        let root = std::env::temp_dir().join(format!(
            "photo-sync-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let mut png = Cursor::new(Vec::new());
        image::RgbImage::from_pixel(32, 32, image::Rgb([1, 2, 3]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let bytes = png.get_ref();
        let profile = root.join("profile");
        let live = profile.join("avatar");
        let previous = profile.join(".previous");
        let stage = profile.join(".incoming");
        let fail = || io::Error::from(io::ErrorKind::StorageFull);
        assert!(publish(&root, Some(bytes), |_| Err(fail())).is_err());
        assert!(
            publish(&root, Some(bytes), |p| {
                if p == stage {
                    Err(fail())
                } else {
                    sync_directory(p)
                }
            })
            .is_err()
        );
        assert!(!live.exists());
        assert!(store(&root, Some(bytes)).unwrap().confirmed);
        assert!(
            publish(&root, Some(bytes), |p| {
                if p == profile && previous.exists() {
                    Err(fail())
                } else {
                    sync_directory(p)
                }
            })
            .is_err()
        );
        assert!(matches!(observed(&root), SavedPhoto::Ready(_)));
        let changed = publish(&root, Some(bytes), |p| {
            if p == profile && previous.exists() && live.exists() {
                Err(fail())
            } else {
                sync_directory(p)
            }
        })
        .unwrap();
        assert!(!changed.confirmed);
        assert!(matches!(changed.visible, SavedPhoto::Ready(_)));
        assert!(
            prepare(&root, false, &|path| {
                if path == profile {
                    Err(fail())
                } else {
                    sync_directory(path)
                }
            })
            .is_err()
        );
        assert!(previous.join("64.png").exists());
        let held = profile.join("held");
        fs::rename(&live, &held).unwrap();
        fs::create_dir(&live).unwrap();
        assert!(confirm(&root).is_err());
        assert!(previous.join("64.png").exists());
        fs::remove_dir(&live).unwrap();
        fs::rename(&held, &live).unwrap();
        assert!(confirm(&root).unwrap().confirmed);
        assert!(!previous.exists());

        let removed = publish(&root, None, |p| {
            if p == profile && stage.exists() {
                Err(fail())
            } else {
                sync_directory(p)
            }
        })
        .unwrap();
        assert!(!removed.confirmed);
        assert!(matches!(removed.visible, SavedPhoto::Empty));
        assert!(stage.join("64.png").exists());
        assert!(matches!(confirm(&root).unwrap().visible, SavedPhoto::Empty));
        assert!(!stage.exists());
        fs::remove_dir(profile).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn bounds_the_weighted_crop_before_decoding() {
        assert!(check_photo_budget(8192, 4096, true).is_ok());
        assert!(check_photo_budget(4097, 4097, true).is_err());
        assert!(check_photo_budget(7000, 7000, false).is_ok());
    }

    #[test]
    fn invisible_rgb_does_not_bleed_into_resized_photos_or_the_bitmap() {
        let root = std::env::temp_dir().join(format!("alpha-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let source = image::RgbaImage::from_fn(4, 4, |x, _| match x {
            0 => image::Rgba([255, 0, 0, 0]),
            1 => image::Rgba([0, 0, 255, 255]),
            _ => image::Rgba([0, 0, 255, 128]),
        });
        let mut bytes = Cursor::new(Vec::new());
        source.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        store(&root, Some(bytes.get_ref())).unwrap();
        let dir = root.join("profile/avatar");
        for (name, size) in PNG_FILES {
            let img = image::open(dir.join(name)).unwrap().into_rgba8();
            assert_eq!(img.get_pixel(0, 0).0, [0; 4]);
            let [r, g, b, a] = img.get_pixel(size / 4, 0).0;
            assert_eq!([r, g, b], [0, 0, 255]);
            assert!(a > 0 && a < 255);
            assert_eq!(img.get_pixel(size - 1, 0).0, [0, 0, 255, 128]);
        }
        fs::write(dir.join("64.png"), b"damaged").unwrap();
        let SavedPhoto::Ready(fallback) = load(&root).unwrap() else {
            panic!("missing fallback");
        };
        for pixel in fallback.premultiplied_rgba8().chunks_exact(4) {
            assert_eq!(pixel[0], 0);
            assert_eq!(pixel[2], pixel[3]);
        }
        let bmp = image::open(dir.join("512.bmp")).unwrap().into_rgb8();
        assert_eq!(bmp.get_pixel(0, 0).0, [255; 3]);
        assert_eq!(bmp.get_pixel(511, 0).0, [127, 127, 255]);
        store(&root, None).unwrap();
        fs::remove_dir(root.join("profile")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn portrait_downscales_from_the_same_center_square_for_all_six_files() {
        let root = std::env::temp_dir().join(format!("portrait-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let source = image::RgbImage::from_fn(1152, 1536, |x, y| {
            if !(192..1344).contains(&y) {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, (x / 5) as u8, ((y - 192) / 5) as u8])
            }
        });
        let mut bytes = Cursor::new(Vec::new());
        source
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        store(&root, Some(bytes.get_ref())).unwrap();
        let dir = root.join("profile/avatar");
        let mut png = None;
        for size in [64, 128, 256, 512, 1024] {
            let img = image::open(dir.join(format!("{size}.png")))
                .unwrap()
                .into_rgb8();
            assert_eq!(img.dimensions(), (size, size));
            for (x, y) in [(0, 0), (size - 1, 0), (0, size - 1), (size - 1, size - 1)] {
                let [r, g, b] = img.get_pixel(x, y).0;
                assert_eq!(r, 0);
                assert!(g.abs_diff(if x == 0 { 0 } else { 230 }) <= 3);
                assert!(b.abs_diff(if y == 0 { 0 } else { 230 }) <= 3);
            }
            if size == 512 {
                png = Some(img);
            }
        }
        let bmp = image::open(dir.join("512.bmp")).unwrap();
        assert_eq!(bmp.color(), image::ColorType::Rgb8);
        assert_eq!(bmp.into_rgb8(), png.unwrap());
        store(&root, None).unwrap();
        fs::remove_dir(root.join("profile")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn complete_set_is_centered_recoverable_and_removable() {
        let root = std::env::temp_dir().join(format!(
            "settings-photo-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::from_fn(60, 20, |x, _| {
            if (20..40).contains(&x) {
                image::Rgb([10, 70, 30])
            } else {
                image::Rgb([255, 0, 0])
            }
        })
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
        let SavedPhoto::Ready(first) = store(&root, Some(bytes.get_ref())).unwrap().visible else {
            panic!("missing preview");
        };
        let profile = root.join("profile");
        let dir = profile.join("avatar");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 6);
        for (name, size) in files() {
            let data = fs::read(dir.join(name)).unwrap();
            let format = image::guess_format(&data).unwrap();
            assert_eq!(
                format,
                if name.ends_with("bmp") {
                    image::ImageFormat::Bmp
                } else {
                    image::ImageFormat::Png
                }
            );
            let image = image::load_from_memory(&data).unwrap().into_rgb8();
            assert_eq!(image.dimensions(), (size, size));
            assert_eq!(image.get_pixel(0, 0).0, [10, 70, 30]);
        }
        assert!(store(&root, Some(b"invalid")).is_err());
        fs::rename(&dir, profile.join(".previous")).unwrap();
        let SavedPhoto::Ready(restored) = load(&root).unwrap() else {
            panic!("previous set unavailable")
        };
        assert_eq!(restored.premultiplied_rgba8(), first.premultiplied_rgba8());
        store(&root, Some(bytes.get_ref())).unwrap();
        assert!(!profile.join(".previous").exists());
        store(&root, None).unwrap();
        assert!(load(&root).is_err());
        fs::remove_dir(profile).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
