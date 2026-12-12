use std::{
    collections::HashMap,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use craft::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{Host, Wake};

const MAX_ENTRIES: usize = 96;
const MAX_ICON_BYTES: usize = 4 << 20;
const REFRESH_AFTER: Duration = Duration::from_secs(60);
const ICON_LIMITS: craft::image_codecs::Limits = craft::image_codecs::Limits {
    max_width: 1024,
    max_height: 1024,
    max_pixels: 1024 * 1024,
    max_alloc: 16 << 20,
};

struct Entry {
    texture: Option<TextureHandle>,
    checked: Option<Instant>,
    resolved: bool,
    used: Instant,
}

fn cache_key(name: &Path) -> Option<(String, &str)> {
    let filename = name.file_name()?.to_str()?;
    let key = name.extension().and_then(|ext| ext.to_str()).map_or_else(
        || format!("name:{filename}"),
        |extension| format!("ext:{}", extension.to_ascii_lowercase()),
    );
    Some((key, filename))
}

pub(super) struct AssociatedIcons {
    jobs: JobQueue<String, Option<ColorImage>>,
    entries: Mutex<HashMap<String, Entry>>,
}

impl AssociatedIcons {
    pub(super) fn new(host: &Host, wake: Wake) -> Self {
        Self {
            jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake,
                QueueOptions {
                    lanes: 2,
                    name: "Load default application icons",
                    ..Default::default()
                },
            ),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn receive(&self, ctx: &Context) {
        while let Some(job) = self.jobs.try_recv() {
            if let Ok(mut entries) = self.entries.lock()
                && let Some(entry) = entries.get_mut(&job.key)
            {
                entry.resolved = true;
                entry.texture = job.result.map(|image| {
                    ctx.load_texture("default-application-icon", image, TextureOptions::LINEAR)
                });
            }
        }
    }

    pub(super) fn get(&self, path: &Path, name: &Path) -> Option<TextureHandle> {
        // The filename supplied by the library is the original name, even for Managed blobs.
        let (key, filename) = cache_key(name)?;
        let mut entries = self.entries.lock().ok()?;
        let now = Instant::now();
        if entries.len() >= MAX_ENTRIES
            && !entries.contains_key(&key)
            && let Some(expired) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
        {
            entries.remove(&expired);
            self.jobs
                .reprioritize(|key, priority| (key != &expired).then_some(priority));
        }
        let entry = entries.entry(key.clone()).or_insert_with(|| Entry {
            texture: None,
            checked: None,
            resolved: false,
            used: now,
        });
        entry.used = now;
        let should_load = match entry.checked {
            None => true,
            Some(checked) => {
                // Only refresh resolved positive hits; negative results stay cached until clear()
                // or eviction so missing MIME/icon lookups do not cause 60 s subprocess storms.
                entry.resolved
                    && entry.texture.is_some()
                    && now.duration_since(checked) >= REFRESH_AFTER
            }
        };
        if should_load {
            entry.checked = Some(now);
            entry.resolved = false;
            let path = path.to_path_buf();
            let filename = filename.to_owned();
            self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
                platform::load(&path, &filename, cancel)
            });
        }
        entry.texture.clone()
    }

    pub(super) fn clear(&self) {
        self.jobs.reprioritize(|_, _| None);
        if let Ok(mut entries) = self.entries.lock() {
            entries.clear();
        }
    }
}

fn color_image(image: craft::image_codecs::Image) -> ColorImage {
    ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        &image.to_rgba8(),
    )
}

pub(super) fn decode_png_icon(bytes: &[u8]) -> Option<ColorImage> {
    use craft::image_codecs::{DecodeOptions, Format, decode_as_with};
    if bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    let options = DecodeOptions {
        limits: ICON_LIMITS,
        ..Default::default()
    };
    decode_as_with(Format::Png, bytes, &options)
        .ok()
        .map(color_image)
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{ColorImage, ICON_LIMITS, MAX_ICON_BYTES, Path, color_image, decode_png_icon};
    use assetcraft::{Format, local_file};
    use craft::host::queue::Cancel;
    use craft::image_codecs::decode_as_with;
    use std::{env, io::Read, path::PathBuf, process::Command, sync::OnceLock};

    const ICON_EDGE: u32 = 96;

    pub(super) fn load(path: &Path, filename: &str, cancel: &Cancel) -> Option<ColorImage> {
        if cancel.is_cancelled() {
            return None;
        }
        let system = System::get();
        let mime = system.mime_from_name(filename).or_else(|| {
            let info = gio(&[
                "info".as_ref(),
                "-a".as_ref(),
                "standard::content-type".as_ref(),
                path.as_os_str(),
            ])?;
            info.lines()
                .find_map(|line| line.trim().strip_prefix("standard::content-type: "))
                .map(str::to_owned)
        })?;
        let apps = gio(&["mime".as_ref(), mime.as_ref()])?;
        let desktop = apps.lines().next()?.rsplit_once(": ")?.1;
        if !single_component(desktop) || !desktop.ends_with(".desktop") {
            return None;
        }
        let file = system.data.iter().find_map(|dir| {
            let path = dir.join("applications").join(desktop);
            read_limited(&path, 512 * 1024).and_then(|bytes| String::from_utf8(bytes).ok())
        })?;
        let name = desktop_value(&file, "Icon")?;
        let icon = system.icon_path(name)?;
        let bytes = read_limited(&icon, MAX_ICON_BYTES)?;
        if cancel.is_cancelled() {
            return None;
        }
        let format = Format::detect(&icon, &bytes)?;
        if format == Format::Png {
            return decode_png_icon(&bytes);
        }
        let image = if format == Format::Svg {
            crate::desktop_documents::render(format, bytes, ICON_LIMITS, ICON_EDGE, cancel)
                .image
                .ok()?
        } else {
            let options = craft::image_codecs::DecodeOptions {
                limits: ICON_LIMITS,
                ..Default::default()
            };
            decode_as_with(format.codec()?, &bytes, &options).ok()?
        };
        Some(color_image(image))
    }

    fn gio(args: &[&std::ffi::OsStr]) -> Option<String> {
        let output = Command::new("gio")
            .args(args)
            .env("LC_ALL", "C")
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).ok())
            .flatten()
    }

    fn read_limited(path: &Path, limit: usize) -> Option<Vec<u8>> {
        let file = local_file::open_read(path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() <= limit).then_some(bytes)
    }

    fn desktop_value<'a>(entry: &'a str, key: &str) -> Option<&'a str> {
        entry
            .lines()
            .map(str::trim)
            .skip_while(|line| *line != "[Desktop Entry]")
            .skip(1)
            .take_while(|line| !line.starts_with('['))
            .filter_map(|line| line.split_once('='))
            .find_map(|(name, value)| (name.trim() == key).then_some(value.trim()))
            .filter(|value| !value.is_empty())
    }

    fn single_component(name: &str) -> bool {
        Path::new(name)
            .file_name()
            .is_some_and(|component| component == name)
    }

    struct GlobMatch {
        rank: (u32, usize),
        mime: String,
    }

    #[derive(Default)]
    struct GlobIndex {
        suffix_ci: std::collections::HashMap<String, GlobMatch>,
        suffix_cs: std::collections::HashMap<String, GlobMatch>,
        exact_ci: std::collections::HashMap<String, GlobMatch>,
        exact_cs: std::collections::HashMap<String, GlobMatch>,
    }

    impl GlobIndex {
        fn parse<'a>(files: impl IntoIterator<Item = &'a str>) -> Self {
            let mut index = Self::default();
            for entry in files.into_iter().flat_map(str::lines) {
                let mut fields = entry.splitn(4, ':');
                let (Some(weight), Some(mime), Some(pattern)) = (
                    fields.next().and_then(|v| v.parse::<u32>().ok()),
                    fields.next(),
                    fields.next(),
                ) else {
                    continue;
                };
                let case_sensitive = fields.next() == Some("cs");
                let rank = (weight, pattern.len());
                let (table, key) = if let Some(suffix) = pattern.strip_prefix("*.") {
                    if case_sensitive {
                        (&mut index.suffix_cs, suffix.to_owned())
                    } else {
                        (&mut index.suffix_ci, suffix.to_ascii_lowercase())
                    }
                } else if case_sensitive {
                    (&mut index.exact_cs, pattern.to_owned())
                } else {
                    (&mut index.exact_ci, pattern.to_ascii_lowercase())
                };
                match table.entry(key) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(GlobMatch {
                            rank,
                            mime: mime.to_owned(),
                        });
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        if rank > slot.get().rank {
                            slot.insert(GlobMatch {
                                rank,
                                mime: mime.to_owned(),
                            });
                        }
                    }
                }
            }
            index
        }

        fn mime_from_name(&self, filename: &str) -> Option<String> {
            fn consider<'a>(best: &mut Option<&'a GlobMatch>, candidate: Option<&'a GlobMatch>) {
                if let Some(candidate) = candidate
                    && best.is_none_or(|current| candidate.rank > current.rank)
                {
                    *best = Some(candidate);
                }
            }
            let filename_lower = filename.to_ascii_lowercase();
            let mut best: Option<&GlobMatch> = None;
            consider(&mut best, self.exact_cs.get(filename));
            consider(&mut best, self.exact_ci.get(filename_lower.as_str()));
            for (dot, _) in filename.match_indices('.') {
                consider(&mut best, self.suffix_cs.get(&filename[dot + 1..]));
            }
            for (dot, _) in filename_lower.match_indices('.') {
                consider(&mut best, self.suffix_ci.get(&filename_lower[dot + 1..]));
            }
            best.map(|entry| entry.mime.clone())
        }
    }

    struct System {
        data: Vec<PathBuf>,
        globs: GlobIndex,
        theme: Option<String>,
    }

    impl System {
        fn get() -> &'static Self {
            static SYSTEM: OnceLock<System> = OnceLock::new();
            SYSTEM.get_or_init(|| {
                let home = env::home_dir();
                let data_home = env::var_os("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .filter(|dir| dir.is_absolute())
                    .or_else(|| home.as_ref().map(|dir| dir.join(".local/share")));
                let data_dirs = env::var_os("XDG_DATA_DIRS")
                    .filter(|dirs| !dirs.is_empty())
                    .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
                let mut data: Vec<_> = data_home
                    .into_iter()
                    .chain(env::split_paths(&data_dirs))
                    .filter(|dir| dir.is_absolute())
                    .collect();
                data.extend(home.map(|dir| dir.join(".local/share/flatpak/exports/share")));
                data.push(PathBuf::from("/var/lib/flatpak/exports/share"));
                let glob_files: Vec<String> = data
                    .iter()
                    .filter_map(|dir| {
                        read_limited(&dir.join("mime/globs2"), 4 << 20)
                            .and_then(|bytes| String::from_utf8(bytes).ok())
                    })
                    .collect();
                let globs = GlobIndex::parse(glob_files.iter().map(String::as_str));
                let theme = Command::new("gsettings")
                    .args(["get", "org.gnome.desktop.interface", "icon-theme"])
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| String::from_utf8(output.stdout).ok())
                    .map(|name| name.trim().trim_matches('\'').to_owned())
                    .filter(|name| single_component(name));
                System { data, globs, theme }
            })
        }

        fn mime_from_name(&self, filename: &str) -> Option<String> {
            self.globs.mime_from_name(filename)
        }

        fn icon_path(&self, name: &str) -> Option<PathBuf> {
            let path = Path::new(name);
            if path.is_absolute() {
                return path.is_file().then(|| path.to_owned());
            }
            if !single_component(name) {
                return None;
            }
            for theme in self.theme.iter().map(String::as_str).chain(["hicolor"]) {
                for size in [
                    "scalable", "128x128", "96x96", "256x256", "64x64", "48x48", "32x32", "24x24",
                    "16x16", "512x512",
                ] {
                    for root in &self.data {
                        let directory = root.join("icons").join(theme).join(size).join("apps");
                        if let Some(path) = icon_file(&directory, name) {
                            return Some(path);
                        }
                    }
                }
            }
            self.data.iter().find_map(|root| {
                icon_file(&root.join("pixmaps"), name)
                    .or_else(|| icon_file(&root.join("icons"), name))
            })
        }
    }

    fn icon_file(dir: &Path, name: &str) -> Option<PathBuf> {
        ["svg", "png", "xpm"].into_iter().find_map(|extension| {
            let path = if name.ends_with(&format!(".{extension}")) {
                dir.join(name)
            } else {
                dir.join(format!("{name}.{extension}"))
            };
            path.is_file().then_some(path)
        })
    }

    #[cfg(test)]
    #[test]
    fn resolves_mime_and_finds_the_desktop_entry_icon() {
        let fixtures = tempfile::tempdir().unwrap();
        let icons = fixtures.path().join("icons/hicolor/scalable/apps");
        std::fs::create_dir_all(&icons).unwrap();
        let icon = icons.join("test.App.svg");
        std::fs::write(&icon, "<svg/>").unwrap();
        let system = System {
            data: vec![fixtures.path().to_owned()],
            globs: GlobIndex::parse([
                "50:application/gzip:*.gz\n50:application/x-compressed-tar:*.tar.gz\n50:text/x-csrc:*.c:cs\n50:text/x-makefile:Makefile",
            ]),
            theme: Some("CurrentTheme".into()),
        };
        assert_eq!(
            system.mime_from_name("backup.TAR.GZ").as_deref(),
            Some("application/x-compressed-tar")
        );
        assert_eq!(
            system.mime_from_name("main.c").as_deref(),
            Some("text/x-csrc")
        );
        assert_eq!(system.mime_from_name("main.C").as_deref(), None);
        assert_eq!(
            system.mime_from_name("makefile").as_deref(),
            Some("text/x-makefile")
        );
        let entry = "[Desktop Entry]\nName=Test\nIcon=test.App\n[Desktop Action Other]\nIcon=other";
        assert_eq!(
            desktop_value(entry, "Icon").and_then(|name| system.icon_path(name)),
            Some(icon)
        );
    }
}

#[cfg(test)]
#[test]
fn cache_key_normalizes_extension_case() {
    assert_eq!(
        cache_key(Path::new("photo.PNG")),
        Some(("ext:png".to_owned(), "photo.PNG"))
    );
    assert_eq!(
        cache_key(Path::new("photo.png")),
        Some(("ext:png".to_owned(), "photo.png"))
    );
    assert_eq!(
        cache_key(Path::new("Makefile")),
        Some(("name:Makefile".to_owned(), "Makefile"))
    );
}

#[cfg(target_os = "macos")]
#[path = "desktop_associated_icons_mac.rs"]
mod platform;

#[cfg(windows)]
#[path = "desktop_associated_icons_windows.rs"]
mod platform;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::{ColorImage, Path};
    use craft::host::queue::Cancel;

    pub(super) fn load(_: &Path, _: &str, _: &Cancel) -> Option<ColorImage> {
        None
    }
}
