//! User settings and where the data lives.

use std::io::ErrorKind::NotFound;
use std::path::{Path, PathBuf};

use crate::store::{self, Limit, Store};
use crate::win::{self, Result, is_same_path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Material {
    Mica = 0,
    MicaAlt = 1,
    Acrylic = 2,
    /// Drawn by the panel itself, together with controls that look and move like glass.
    Glass = 3,
    /// Acrylic with the controls, icons and accent color of Windows itself.
    Fluent = 4,
}

/// What everyone had who never chose a material, before new users got [`Material::Fluent`]. Only
/// what was changed is stored, so they are known by having no material at all.
const MATERIAL_BEFORE: Material = Material::Mica;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    System = 0,
    Light = 1,
    Dark = 2,
}

/// A keyboard shortcut: `RegisterHotKey` modifier bits and a virtual key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub modifiers: u32,
    pub key: u32,
}

/// Size of the panel at a scale of 100 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelSize {
    pub width: i32,
    pub height: i32,
}

impl Default for PanelSize {
    fn default() -> Self {
        Self {
            width: 380,
            height: 560,
        }
    }
}

impl PanelSize {
    pub fn pixels(self, scale: f32) -> (i32, i32) {
        let pixels = |length| (length as f32 * scale).round() as i32;
        (pixels(self.width), pixels(self.height))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub max_count: i64,
    pub max_bytes: i64,
    /// Space for the icons of sites, which do not count as part of the history.
    pub max_icon_bytes: i64,
    pub paused: bool,
    /// Programs whose copies are not recorded.
    pub excluded: Vec<PathBuf>,
    pub take_win_v: bool,
    pub panel_shortcut: Shortcut,
    pub sequence_shortcut: Shortcut,
    pub material: Material,
    /// How strongly the theme color covers the material, 0 to 1.
    pub mica_tint: f32,
    pub acrylic_tint: f32,
    pub glass_tint: f32,
    pub fluent_tint: f32,
    pub theme: Theme,
    /// Links have the icons of their sites, for which the sites are asked.
    pub site_icons: bool,
    /// The preview shows the pictures of web pages, for which their sites are asked.
    pub web_pictures: bool,
    pub panel_size: PanelSize,
    /// The panel opens beside the caret if there is one, and not beside the mouse.
    pub at_caret: bool,
    pub autostart: bool,
    pub run_as_admin: bool,
    pub hide_tray_icon: bool,
    /// The first-run question about Win+V has been answered.
    pub welcomed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_count: 500,
            max_bytes: 1 << 30,
            max_icon_bytes: 10 << 20,
            paused: false,
            excluded: Vec::new(),
            take_win_v: false,
            // Ctrl+Alt+V and Alt+V.
            panel_shortcut: Shortcut {
                modifiers: 1 | 2,
                key: 0x56,
            },
            sequence_shortcut: Shortcut {
                modifiers: 1,
                key: 0x56,
            },
            material: Material::Fluent,
            mica_tint: 0.0,
            acrylic_tint: 0.55,
            glass_tint: 0.6,
            // Windows has tinted its acrylic already.
            fluent_tint: 0.0,
            theme: Theme::System,
            site_icons: true,
            web_pictures: true,
            panel_size: PanelSize::default(),
            at_caret: false,
            autostart: true,
            run_as_admin: false,
            hide_tray_icon: false,
            welcomed: false,
        }
    }
}

impl Settings {
    pub fn load(store: &Store) -> Result<Self> {
        let mut settings = Self::default();
        settings.each_field(|name, field| {
            if let Some(text) = store.setting(name)? {
                field.parse(&text);
            }
            Ok(())
        })?;
        if settings.welcomed && store.setting("material")?.is_none() {
            settings.material = MATERIAL_BEFORE;
        }
        settings.max_count = settings.max_count.max(1);
        settings.max_bytes = settings.max_bytes.max(1 << 20);
        settings.max_icon_bytes = settings.max_icon_bytes.max(1);
        Ok(settings)
    }

    /// Stores what differs from `before`. The panel and the background process both change
    /// settings, and neither may undo what the other one did meanwhile.
    pub fn save_changes(&self, before: &Self, store: &Store) -> Result<()> {
        let mut known = Vec::new();
        before.clone().each_field(|_, field| {
            known.push(field.format());
            Ok(())
        })?;
        let mut known = known.into_iter();
        self.clone().each_field(|name, field| {
            let text = field.format();
            let is_known = known.next().as_ref() == Some(&text);
            // From then on, a material that is not stored means the one from before.
            let is_first = name == "material" && self.welcomed && !before.welcomed;
            if is_known && !is_first {
                return Ok(());
            }
            store.set_setting(name, &text)
        })
    }

    /// Lets the first page ask again what Xuan may change in Windows, because uninstalling has undone
    /// that while the history stays. Everything else is as before when Xuan is installed again.
    pub fn begin_anew(&self, store: &Store) -> Result<()> {
        store.together(|| {
            // Without it, somebody who has never chosen one would get that of new users.
            store.set_setting("material", &self.material.format())?;
            let changed = Self {
                take_win_v: false,
                welcomed: false,
                ..self.clone()
            };
            changed.save_changes(self, store)
        })
    }

    pub fn limit(&self) -> Limit {
        Limit {
            count: self.max_count,
            bytes: self.max_bytes,
        }
    }

    /// How strongly the theme color covers this material.
    pub fn tint_of(&self, material: Material) -> f32 {
        match material {
            Material::Mica | Material::MicaAlt => self.mica_tint,
            Material::Acrylic => self.acrylic_tint,
            Material::Glass => self.glass_tint,
            Material::Fluent => self.fluent_tint,
        }
    }

    pub fn set_tint(&mut self, tint: f32) {
        let value = match self.material {
            Material::Mica | Material::MicaAlt => &mut self.mica_tint,
            Material::Acrylic => &mut self.acrylic_tint,
            Material::Glass => &mut self.glass_tint,
            Material::Fluent => &mut self.fluent_tint,
        };
        *value = tint;
    }

    pub fn tint(&self) -> f32 {
        self.tint_of(self.material)
    }

    pub fn excludes(&self, program: &Path) -> bool {
        let mut excluded = self.excluded.iter();
        excluded.any(|path| is_same_path(path, program))
    }

    fn each_field(
        &mut self,
        mut visit: impl FnMut(&str, &mut dyn Field) -> Result<()>,
    ) -> Result<()> {
        visit("max_count", &mut self.max_count)?;
        visit("max_bytes", &mut self.max_bytes)?;
        visit("max_icon_bytes", &mut self.max_icon_bytes)?;
        visit("paused", &mut self.paused)?;
        visit("excluded", &mut self.excluded)?;
        visit("take_win_v", &mut self.take_win_v)?;
        visit("panel_shortcut", &mut self.panel_shortcut)?;
        visit("sequence_shortcut", &mut self.sequence_shortcut)?;
        visit("material", &mut self.material)?;
        visit("mica_tint", &mut self.mica_tint)?;
        visit("acrylic_tint", &mut self.acrylic_tint)?;
        visit("glass_tint", &mut self.glass_tint)?;
        visit("fluent_tint", &mut self.fluent_tint)?;
        visit("theme", &mut self.theme)?;
        visit("site_icons", &mut self.site_icons)?;
        visit("web_pictures", &mut self.web_pictures)?;
        visit("panel_size", &mut self.panel_size)?;
        visit("at_caret", &mut self.at_caret)?;
        visit("autostart", &mut self.autostart)?;
        visit("run_as_admin", &mut self.run_as_admin)?;
        visit("hide_tray_icon", &mut self.hide_tray_icon)?;
        visit("welcomed", &mut self.welcomed)
    }
}

/// How one setting is stored as text. Unreadable values keep the default.
trait Field {
    fn parse(&mut self, text: &str);
    fn format(&self) -> String;
}

impl Field for bool {
    fn parse(&mut self, text: &str) {
        *self = text == "1";
    }
    fn format(&self) -> String {
        i32::from(*self).to_string()
    }
}

impl Field for i64 {
    fn parse(&mut self, text: &str) {
        *self = text.parse().unwrap_or(*self);
    }
    fn format(&self) -> String {
        self.to_string()
    }
}

impl Field for f32 {
    fn parse(&mut self, text: &str) {
        *self = text
            .parse()
            .map_or(*self, |value: f32| value.clamp(0.0, 1.0));
    }
    fn format(&self) -> String {
        self.to_string()
    }
}

impl Field for Shortcut {
    fn parse(&mut self, text: &str) {
        if let Some((modifiers, key)) = text.split_once(' ')
            && let (Ok(modifiers), Ok(key)) = (modifiers.parse(), key.parse())
        {
            *self = Self { modifiers, key };
        }
    }
    fn format(&self) -> String {
        format!("{} {}", self.modifiers, self.key)
    }
}

impl Field for PanelSize {
    fn parse(&mut self, text: &str) {
        if let Some((width, height)) = text.split_once(' ')
            && let (Ok(width), Ok(height)) = (width.parse(), height.parse())
        {
            *self = Self { width, height };
        }
    }
    fn format(&self) -> String {
        format!("{} {}", self.width, self.height)
    }
}

impl Field for Vec<PathBuf> {
    fn parse(&mut self, text: &str) {
        *self = text.lines().map(PathBuf::from).collect();
    }
    fn format(&self) -> String {
        let lines: Vec<_> = self.iter().map(|path| path.to_string_lossy()).collect();
        lines.join("\n")
    }
}

impl Field for Material {
    fn parse(&mut self, text: &str) {
        *self = match text {
            "1" => Self::MicaAlt,
            "2" => Self::Acrylic,
            "3" => Self::Glass,
            "4" => Self::Fluent,
            _ => Self::Mica,
        };
    }
    fn format(&self) -> String {
        (*self as i32).to_string()
    }
}

impl Field for Theme {
    fn parse(&mut self, text: &str) {
        *self = match text {
            "1" => Self::Light,
            "2" => Self::Dark,
            _ => Self::System,
        };
    }
    fn format(&self) -> String {
        (*self as i32).to_string()
    }
}

/// Folder that holds the pointer to the data; the data itself is below it by default.
#[derive(Clone)]
pub struct Home {
    base: PathBuf,
    default_data: PathBuf,
}

const POINTER: &str = "data-path.txt";

impl Home {
    /// `install` is the folder the program was installed to.
    pub fn new(install: &Path) -> Self {
        // A folder that is gone, maybe with its drive, says nothing about where the data is. Taking
        // another one for it would begin a second history.
        let is_usable = || is_writable(install) || !install.exists();
        if !is_system_folder(install) && is_usable() {
            return Self {
                base: install.to_owned(),
                default_data: install.join("data"),
            };
        }
        let local = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
        let base = local.join("Xuan");
        let _ = std::fs::create_dir_all(&base);
        Self {
            default_data: base.clone(),
            base,
        }
    }

    pub fn data(&self) -> PathBuf {
        let pointer = self.base.join(POINTER);
        let read = || std::fs::read_to_string(&pointer);
        match win::persist(read, |error| error.kind() != NotFound) {
            Ok(text) => Some(PathBuf::from(text.trim()))
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| self.default_data.clone()),
            Err(error) if error.kind() == NotFound => self.default_data.clone(),
            // The data is somewhere else, but nobody can tell where. There can be no folder in place of
            // this file, so opening the history fails, instead of beginning a second one.
            Err(_) => pointer,
        }
    }

    /// Whether the data was moved to a folder that is not there now, maybe with its drive.
    pub fn is_out_of_reach(&self) -> bool {
        let data = self.data();
        data != self.default_data && !data.is_dir()
    }

    pub fn set_data(&self, path: &Path) -> Result<()> {
        Ok(std::fs::write(
            self.base.join(POINTER),
            path.to_string_lossy().as_bytes(),
        )?)
    }

    /// Deletes the history but nothing else that may be in the same folder.
    pub fn delete_data(&self) {
        let data = self.data();
        store::remove_files(&data);
        // Those that were set aside do not move with the data.
        store::remove_unreadable(&data);
        store::remove_unreadable(&self.default_data);
        let _ = std::fs::remove_file(self.base.join(POINTER));
        // These fail for folders that are still in use, as intended.
        let _ = std::fs::remove_dir(data);
        let _ = std::fs::remove_dir(&self.default_data);
        let _ = std::fs::remove_dir(&self.base);
    }
}

/// Protected folders look writable to an elevated process, so they are recognized by location.
fn is_system_folder(path: &Path) -> bool {
    let path = path.to_string_lossy().to_lowercase();
    [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "SystemRoot",
    ]
    .iter()
    .any(|name| {
        std::env::var(name).is_ok_and(|root| {
            let root = root.to_lowercase();
            path == root || path.starts_with(&format!("{root}\\"))
        })
    })
}

fn is_writable(path: &Path) -> bool {
    let probe = path.join(format!(".write-test-{}", std::process::id()));
    let writable = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(probe);
    writable
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::test_dir;

    #[test]
    fn settings_round_trip() {
        let store = Store::open(&test_dir("settings")).unwrap();
        assert_eq!(Settings::load(&store).unwrap(), Settings::default());
        let changed = Settings {
            max_count: 42,
            max_icon_bytes: 5 << 20,
            excluded: vec!["C:\\a b\\one.exe".into(), "D:\\two.exe".into()],
            material: Material::Acrylic,
            theme: Theme::Dark,
            site_icons: false,
            web_pictures: false,
            panel_size: PanelSize {
                width: 520,
                height: 700,
            },
            acrylic_tint: 0.25,
            glass_tint: 0.75,
            fluent_tint: 0.5,
            sequence_shortcut: Shortcut {
                modifiers: 6,
                key: 0x51,
            },
            take_win_v: true,
            at_caret: true,
            hide_tray_icon: true,
            ..Default::default()
        };
        changed.save_changes(&Settings::default(), &store).unwrap();
        let loaded = Settings::load(&store).unwrap();
        assert_eq!(loaded, changed);
        assert!(loaded.excludes(Path::new("c:\\A B\\ONE.EXE")));
        assert!(!loaded.excludes(Path::new("c:\\one.exe")));
    }

    #[test]
    fn saving_keeps_what_others_changed() {
        let store = Store::open(&test_dir("settings-shared")).unwrap();
        let known = Settings::default();
        let paused = Settings {
            paused: true,
            ..known.clone()
        };
        paused.save_changes(&known, &store).unwrap();
        // Still believes that nothing is paused.
        let resized = Settings {
            panel_size: PanelSize {
                width: 500,
                height: 600,
            },
            ..known.clone()
        };
        resized.save_changes(&known, &store).unwrap();
        let loaded = Settings::load(&store).unwrap();
        assert!(loaded.paused);
        assert_eq!(loaded.panel_size, resized.panel_size);
    }

    #[test]
    fn only_new_users_get_the_material_of_windows() {
        let store = Store::open(&test_dir("settings-material")).unwrap();
        let new = Settings::load(&store).unwrap();
        assert_eq!(new.material, Material::Fluent);
        let welcomed = Settings {
            welcomed: true,
            ..new.clone()
        };
        welcomed.save_changes(&new, &store).unwrap();
        assert_eq!(Settings::load(&store).unwrap(), welcomed);

        // An earlier version has stored nothing but this.
        let store = Store::open(&test_dir("settings-material-before")).unwrap();
        store.set_setting("welcomed", "1").unwrap();
        let old = Settings::load(&store).unwrap();
        assert_eq!(old.material, Material::Mica);
        // It stays like that when something else is changed.
        let paused = Settings {
            paused: true,
            ..old.clone()
        };
        paused.save_changes(&old, &store).unwrap();
        assert_eq!(Settings::load(&store).unwrap(), paused);
    }

    #[test]
    fn data_lives_beside_the_program_unless_the_folder_is_protected() {
        let install = test_dir("home");
        let home = Home::new(&install);
        assert_eq!(home.data(), install.join("data"));
        home.set_data(Path::new("D:\\elsewhere")).unwrap();
        assert_eq!(Home::new(&install).data(), Path::new("D:\\elsewhere"));

        let protected = PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join("Xuan");
        assert!(is_system_folder(&protected));
        assert!(!is_system_folder(&install));

        // Nobody can tell where the data is while this file cannot be read.
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        let busy = options.read(true).share_mode(0);
        let busy = busy.open(install.join(POINTER)).unwrap();
        let home = Home::new(&install);
        assert!(Store::open(&home.data()).is_err());
        assert!(home.is_out_of_reach());
        drop(busy);
        assert!(!install.join("data").exists());

        // Its drive may come later. Until then there is no history, instead of a second one.
        let gone = install.join("gone");
        assert_eq!(Home::new(&gone).data(), gone.join("data"));
    }

    #[test]
    fn a_history_that_outlives_xuan_asks_again_what_may_be_changed_in_windows() {
        let store = Store::open(&test_dir("settings-anew")).unwrap();
        // An earlier version has stored nothing about the material.
        for name in ["welcomed", "take_win_v", "paused"] {
            store.set_setting(name, "1").unwrap();
        }
        let before = Settings::load(&store).unwrap();
        assert!(before.welcomed && before.take_win_v);
        before.begin_anew(&store).unwrap();
        let after = Settings::load(&store).unwrap();
        let expected = Settings {
            welcomed: false,
            take_win_v: false,
            ..before
        };
        assert_eq!(after, expected);
        assert_eq!(after.material, Material::Mica);
    }
}
