use apkforge_core::{ProjectInfo, ProjectKind, ProjectStore, private_path};
use serde::{Deserialize, Serialize};
use std::io::Cursor;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct BuildSettings {
    pub package: String,
    pub label: String,
    pub version: String,
    pub internet: bool,
    pub icon: String,
}
impl BuildSettings {
    pub fn for_project(project: &ProjectInfo) -> Self {
        Self {
            package: format!("org.apkforge.generated.{}", project.id.replace('-', "")),
            internet: project.kind == ProjectKind::Html,
            ..Self::default()
        }
    }
    pub fn version_for(&self, code: u32) -> String {
        if self.version.is_empty() {
            format!("1.0.{code}")
        } else {
            self.version.clone()
        }
    }
    pub fn label_for<'a>(&'a self, project: &'a ProjectInfo) -> &'a str {
        if self.label.trim().is_empty() {
            &project.name
        } else {
            self.label.trim()
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.package.len() > 150
            || self.package.parse::<apk::PackageName>().is_err()
            || !self.package.contains('.')
            || self.package.split('.').any(|part| {
                !part.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        {
            return Err(
                "Укажи пакет вида com.example.myapp. Каждая часть начинается с латинской буквы."
                    .into(),
            );
        }
        if self.package == "org.apkforge.mobile" || self.package.starts_with("org.apkforge.mobile.")
        {
            return Err("Этот идентификатор зарезервирован за APKForge.".into());
        }
        if self.label.chars().count() > 80 || self.label.chars().any(char::is_control) {
            return Err("Укажи название длиной до 80 символов.".into());
        }
        if !self.version.is_empty()
            && (self.version.len() > 48
                || !self.version.as_bytes()[0].is_ascii_digit()
                || !self
                    .version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b)))
        {
            return Err("Укажи версию вида 1.2.0 или оставь поле пустым.".into());
        }
        if !self.icon.is_empty()
            && (!self.icon.to_ascii_lowercase().ends_with(".png")
                || private_path(&self.icon)
                || self.icon.len() > 512)
        {
            return Err("Выбери PNG из файлов проекта.".into());
        }
        Ok(())
    }
    pub fn icon_bytes(&self, store: &ProjectStore, id: &str) -> Result<Vec<u8>> {
        if self.icon.is_empty() {
            return default_icon(self.internet);
        }
        let bytes = store.read_binary_bounded(id, &self.icon, 512 * 1024)?;
        let mut decoder = png::Decoder::new(Cursor::new(&bytes));
        decoder.set_limits(png::Limits {
            bytes: 12 * 1024 * 1024,
        });
        let mut reader = decoder.read_info()?;
        let (w, h) = reader.info().size();
        if w != h || !(36..=1024).contains(&w) || reader.info().animation_control.is_some() {
            return Err("Нужна квадратная PNG-иконка от 36 до 1024 пикселей.".into());
        }
        let size = reader
            .output_buffer_size()
            .filter(|n| *n <= 8 * 1024 * 1024)
            .ok_or("Иконка слишком большая.")?;
        reader.next_frame(&mut vec![0; size])?;
        reader.finish()?;
        Ok(bytes)
    }
    pub(crate) fn configure(
        &self,
        store: &ProjectStore,
        id: &str,
        builder: &mut apk::ApkBuilder,
    ) -> Result<()> {
        if self.internet {
            builder.permission(apk::types::PermissionName::android("INTERNET")?);
        }
        builder.icon(apk::res::Density::XXHDPI, self.icon_bytes(store, id)?)?;
        Ok(())
    }
}

// Small geometric launcher mark for projects without their own icon.
fn default_icon(web: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pixels = Vec::with_capacity(144 * 144 * 4);
    for y in -72i32..72 {
        for x in -72i32..72 {
            let dx = (x.abs() - 42).max(0);
            let dy = (y.abs() - 42).max(0);
            let pixel = if dx * dx + dy * dy > 28 * 28 {
                [0, 0, 0, 0]
            } else if ((x.abs() + y.abs() - 43).abs() < 7 && y.abs() <= 21)
                || ((x + y / 3).abs() <= 4 && y.abs() <= 29)
            {
                [255, 255, 255, 255]
            } else if web {
                [22, (127 + y / 3) as u8, 155, 255]
            } else {
                [(196 + y / 3) as u8, 81, 44, 255]
            };
            pixels.extend_from_slice(&pixel);
        }
    }
    let mut encoder = png::Encoder::new(&mut out, 144, 144);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(out)
}
