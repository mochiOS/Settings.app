use super::*;
use appcore::prelude::{ContentType, OpenPanel, OpenPanelOptions};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

const MENU_SIZE: u32 = 64;
const FILES: [(&str, u32); 6] = [
    ("1024.png", 1024),
    ("512.png", 512),
    ("256.png", 256),
    ("128.png", 128),
    ("64.png", MENU_SIZE),
    ("512.bmp", 512),
];
const MAX_INPUT: usize = 16 * 1024 * 1024;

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
        fs::create_dir_all(&root)?;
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

fn load(root: &Path) -> io::Result<ImageData> {
    let dir = directory(root, false)?;
    let mut active = dir.join("avatar");
    if !active.try_exists()? {
        active = dir.join(".previous");
    }
    if !fs::symlink_metadata(&active)?.is_dir() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let path = active.join("64.png");
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.len() > 512 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(512 * 1024)
        .read_to_end(&mut bytes)?;
    ImageData::thumbnail_from_bytes(&bytes, MENU_SIZE, MENU_SIZE)
        .map_err(|_| io::ErrorKind::InvalidData.into())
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
    if decoder.total_bytes() > MAX_DECODED {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let orientation = decoder.orientation().map_err(invalid)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(invalid)?;
    image.apply_orientation(orientation);
    let edge = image.width().min(image.height());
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
    for (name, _) in FILES {
        match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    fs::remove_dir(dir)
}

fn render(dir: &Path, source: &image::DynamicImage) -> io::Result<ImageData> {
    use image::{ImageFormat, imageops::FilterType};
    let mut preview = None;
    for (name, size) in FILES {
        let square = source.resize_exact(size, size, FilterType::Triangle);
        let (format, raster) = if name.ends_with(".bmp") {
            (
                ImageFormat::Bmp,
                image::DynamicImage::ImageRgb8(square.into_rgb8()),
            )
        } else {
            (
                ImageFormat::Png,
                image::DynamicImage::ImageRgba8(square.into_rgba8()),
            )
        };
        let mut encoded = Cursor::new(Vec::new());
        raster
            .write_to(&mut encoded, format)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(name))?;
        file.write_all(encoded.get_ref())?;
        file.sync_all()?;
        if size == MENU_SIZE {
            preview = Some(
                ImageData::from_rgba8(size, size, raster.into_rgba8().into_raw())
                    .map_err(|_| io::ErrorKind::InvalidData)?,
            );
        }
    }
    preview.ok_or(io::ErrorKind::InvalidData.into())
}

fn store(root: &Path, bytes: Option<&[u8]>) -> io::Result<Option<ImageData>> {
    let dir = directory(root, bytes.is_some())?;
    let active = dir.join("avatar");
    let old = dir.join(".previous");
    let stage = dir.join(".incoming");
    if old.try_exists()? {
        if active.try_exists()? {
            discard(&old)?;
        } else {
            fs::rename(&old, &active)?;
        }
    }
    discard(&stage)?;
    let Some(bytes) = bytes else {
        fs::rename(&active, &stage)?;
        // The live photo is already gone. Retry leftover cleanup on the next edit.
        let _ = discard(&stage);
        return Ok(None);
    };
    let source = decode(bytes)?;
    fs::create_dir(&stage)?;
    let result = (|| {
        let preview = render(&stage, &source)?;
        let replacing = active.try_exists()?;
        if replacing {
            fs::rename(&active, &old)?;
        }
        if let Err(e) = fs::rename(&stage, &active) {
            if replacing {
                fs::rename(&old, &active)?;
            }
            return Err(e);
        }
        // The new set is already committed. Cleanup can resume on the next edit.
        if replacing {
            let _ = discard(&old);
        }
        Ok(Some(preview))
    })();
    if result.is_err() {
        let _ = discard(&stage);
    }
    result
}

#[derive(Clone)]
struct Editor {
    busy: State<bool>,
    failed: State<bool>,
    changed: State<Option<Option<ImageData>>>,
    subscription: Rc<RefCell<Option<UiSubscription>>>,
}

impl Editor {
    fn start(&self, file: Option<appcore::DocumentFile>) {
        if self.busy.get() {
            return;
        }
        self.failed.set(false);
        let (tx, rx) = mpsc::sync_channel(1);
        let (busy, failed, changed) =
            (self.busy.clone(), self.failed.clone(), self.changed.clone());
        let Ok(subscription) = UiSubscription::new(move || {
            if let Ok(result) = rx.try_recv() {
                match result {
                    Ok(value) => changed.set(Some(value)),
                    Err(_) => failed.set(true),
                }
                busy.set(false);
            }
        }) else {
            self.failed.set(true);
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
                    let bytes = file.map(|f| f.read_limited(MAX_INPUT)).transpose()?;
                    store(&root, bytes.as_deref())
                })();
                if tx.send(result).is_ok() {
                    wake.notify();
                }
            })
            .is_err()
        {
            self.busy.set(false);
            self.failed.set(true);
        }
    }
}

pub(super) struct ProfilePhoto {
    pub panel: OpenPanel,
    initial: CatalogRead<ImageData>,
    editor: Editor,
}

impl ProfilePhoto {
    pub fn new(locale: Locale) -> Self {
        let editor = Editor {
            busy: State::new(false),
            failed: State::new(false),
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
                handler.start(Some(file));
                Ok(())
            },
        );
        Self {
            panel,
            initial: CatalogRead::new(),
            editor,
        }
    }

    pub fn saving(&self) -> bool {
        self.editor.busy.get()
    }

    pub fn image(&self) -> Option<ImageData> {
        self.editor.changed.get().unwrap_or_else(|| {
            self.initial
                .get(|| library().and_then(|root| load(&root)).map_err(|_| ()))?
                .ok()
        })
    }

    pub fn controls(&self, l: Locale, read_only: bool) -> StackChild {
        let editor = self.editor.clone();
        let panel = self.panel.clone();
        let enabled = !read_only && !editor.busy.get();
        let mut row = HStack::new().gap(StackGap::Small).child(
            Button::new(l.text("Choose photo…", "写真を選択…"))
                .enabled(enabled)
                .on_click(move || panel.show()),
        );
        if self.image().is_some() {
            row = row.child(
                Button::new(l.text("Remove photo", "写真を削除"))
                    .enabled(enabled)
                    .on_click(move || editor.start(None)),
            );
        }
        let mut content = VStack::new()
            .alignment(StackAlignment::Start)
            .gap(StackGap::Small)
            .child(row);
        if self.editor.busy.get() {
            content = content.child(Text::caption(l.text("Saving…", "保存中…")));
        } else if self.editor.failed.get() {
            content = content.child(Text::caption(l.text(
                "Could not update photo. Use PNG, JPEG or WebP up to 16 MiB.",
                "写真を変更できませんでした。16 MiB 以下の PNG、JPEG、WebP を選択してください。",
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
        let first = store(&root, Some(bytes.get_ref())).unwrap().unwrap();
        let profile = root.join("profile");
        let dir = profile.join("avatar");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 6);
        for (name, size) in FILES {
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
        assert_eq!(
            load(&root).unwrap().premultiplied_rgba8(),
            first.premultiplied_rgba8()
        );
        store(&root, Some(bytes.get_ref())).unwrap();
        assert!(!profile.join(".previous").exists());
        store(&root, None).unwrap();
        assert!(load(&root).is_err());
        fs::remove_dir(profile).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
