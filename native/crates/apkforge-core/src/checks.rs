//! Offline checks for saved projects. Never fetch references or invoke build scripts.
use super::{ProjectKind, ProjectStore, check_public_path};
use html5gum::{DefaultEmitter, Token, Tokenizer};
use percent_encoding::percent_decode_str;
use std::{collections::HashSet, io};
use url::Url;

#[derive(Default, Debug)]
pub struct ProjectReport {
    pub files: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub omitted: usize,
}

impl ProjectReport {
    fn issue(&mut self, error: bool, text: String) {
        let list = if error {
            &mut self.errors
        } else {
            &mut self.warnings
        };
        let msg: String = text.chars().filter(|c| !c.is_control()).take(180).collect();
        if list.contains(&msg) {
            return;
        }
        if list.len() < 12 {
            list.push(msg);
        } else {
            self.omitted += 1;
        }
    }

    fn html(&mut self, source: &str, paths: &HashSet<&str>) {
        let mut emitter = DefaultEmitter::default();
        emitter.naively_switch_states(true);
        let mut root = false;
        let mut body = false;
        let mut refs = Vec::new();
        // Match the HTTPS origin used by the generated WebActivity.
        let origin = Url::parse("https://appassets.androidplatform.net/index.html").unwrap();
        let mut base = None;
        for item in Tokenizer::new_with_emitter(source, emitter) {
            let Ok(Token::StartTag(tag)) = item else {
                continue;
            };
            let attrs: &[&[u8]] = match tag.name.as_slice() {
                b"html" => {
                    root = true;
                    continue;
                }
                b"body" => {
                    body = true;
                    continue;
                }
                b"base" if base.is_none() => {
                    if let Some(href) = tag.attributes.get(b"href".as_slice()) {
                        base = origin.join(&String::from_utf8_lossy(&href.value)).ok();
                    }
                    continue;
                }
                b"link" => &[b"href"],
                b"video" => &[b"src", b"poster"],
                b"script" | b"img" | b"source" | b"audio" | b"iframe" | b"track" => &[b"src"],
                _ => continue,
            };
            for &attr in attrs {
                if let Some(value) = tag.attributes.get(attr) {
                    if refs.len() == 512 {
                        self.issue(false, "Проверены только первые 512 ссылок.".into());
                        break;
                    }
                    refs.push(String::from_utf8_lossy(&value.value).trim().to_owned());
                }
            }
            if refs.len() == 512 {
                self.issue(false, "Проверены только первые 512 ссылок.".into());
                break;
            }
        }
        if source.trim().chars().take(20).count() < 20 {
            self.issue(false, "index.html почти пуст.".into());
        }
        if !root || !body {
            self.issue(false, "В index.html нет явных тегов html или body.".into());
        }
        let base = base.as_ref().unwrap_or(&origin);
        for value in refs {
            if value.is_empty() || value.starts_with('#') {
                continue;
            }
            let Ok(url) = base.join(&value) else {
                self.issue(false, "Не удалось разобрать ссылку в index.html.".into());
                continue;
            };
            if matches!(url.scheme(), "data" | "javascript" | "mailto" | "blob") {
                continue;
            }
            if url.origin() != origin.origin() {
                // Do not expose query parameters, URL credentials or fragments in diagnostics.
                self.issue(
                    false,
                    format!(
                        "Внешний ресурс может быть недоступен без сети ({})",
                        url.host_str().unwrap_or(url.scheme())
                    ),
                );
                continue;
            }
            let Ok(path) = percent_decode_str(url.path().strip_prefix('/').unwrap_or(url.path()))
                .decode_utf8()
            else {
                self.issue(false, "Ссылка содержит некорректный UTF-8.".into());
                continue;
            };
            if path.is_empty() {
                continue;
            }
            if check_public_path(&path).is_err() || path.contains("..") || path.contains(':') {
                self.issue(true, format!("Недопустимый путь ресурса — {path}"));
            } else if !paths.contains(path.as_ref()) {
                self.issue(true, format!("Не найден файл — {path}"));
            }
        }
        if paths.iter().any(|p| {
            matches!(
                p.to_ascii_lowercase().rsplit('.').next(),
                Some("rs" | "java" | "kt" | "gradle")
            ) || p.eq_ignore_ascii_case("Cargo.toml")
        }) {
            self.issue(
                false,
                "HTML-сборка не компилирует нативные исходники.".into(),
            );
        }
    }

    fn rust(&mut self, source: &str, paths: &HashSet<&str>) {
        let Ok(doc) = source.parse::<toml::Table>() else {
            self.issue(
                true,
                "Не удалось разобрать Cargo.toml. Проверь синтаксис TOML.".into(),
            );
            return;
        };
        if doc.contains_key("workspace") && !doc.contains_key("package") {
            self.issue(
                false,
                "Для рабочего пространства Cargo проверен только синтаксис корневого манифеста."
                    .into(),
            );
            return;
        }
        let lib = doc.get("lib").and_then(toml::Value::as_table);
        let types = lib
            .and_then(|t| t.get("crate-type"))
            .and_then(toml::Value::as_array);
        if !types.is_some_and(|t| t.iter().any(|v| v.as_str() == Some("cdylib"))) {
            self.issue(
                true,
                "В Cargo.toml в секции [lib] укажи crate-type = [\"cdylib\"].".into(),
            );
        }
        let path = lib
            .and_then(|t| t.get("path"))
            .and_then(toml::Value::as_str)
            .unwrap_or("src/lib.rs")
            .trim_start_matches("./");
        if check_public_path(path).is_err() || !paths.contains(path) {
            self.issue(true, format!("Проверь путь к библиотеке в [lib] — {path}"));
        }
        if paths.contains("build.rs") || doc.get("package").and_then(|p| p.get("build")).is_some() {
            self.issue(
                false,
                "Проект содержит сценарий сборки. При проверке он не запускался.".into(),
            );
        }
    }
}

impl ProjectStore {
    pub fn check_project(&self, id: &str) -> io::Result<ProjectReport> {
        let kind = self.get(id)?.kind;
        let files = self.project_files(id)?;
        let paths: HashSet<_> = files.iter().map(|p| p.path.as_str()).collect();
        let mut report = ProjectReport {
            files: files.len(),
            ..Default::default()
        };
        let entry = match kind {
            ProjectKind::Html => "index.html",
            ProjectKind::Rust => "Cargo.toml",
        };
        if !paths.contains(entry) {
            report.issue(true, format!("В корне проекта нет {entry}."));
        } else {
            let source = self.read_text(id, entry)?;
            match kind {
                ProjectKind::Html => report.html(&source, &paths),
                ProjectKind::Rust => report.rust(&source, &paths),
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::store;

    #[test]
    fn both_starters_pass_without_compilers() {
        let store = store();
        for kind in [ProjectKind::Html, ProjectKind::Rust] {
            let id = store.create("Демо", kind).unwrap().id;
            let r = store.check_project(&id).unwrap();
            assert!(r.errors.is_empty() && r.warnings.is_empty(), "{r:?}");
        }
    }

    #[test]
    fn matches_local_assets_and_ignores_comments_and_inline_script() {
        let store = store();
        let id = store.create("Проверка", ProjectKind::Html).unwrap().id;
        store.write_text(&id, "img/мой файл.js", "let x=1").unwrap();
        store
            .write_text(
                &id,
                "index.html",
                r#"<html><body>
          <base href="/img/"><script src="мой%20файл.js?v=8#abc"></script>
          <!-- <img src="ignored.png"> --><script>let x='<img src="ignore.jpg">'</script>
          <img src=data:image/png;base64,AA><video poster='cover.jpg' src=movie.mp4>
          </body></html>"#,
            )
            .unwrap();
        let r = store.check_project(&id).unwrap();
        assert_eq!(r.errors.len(), 2, "{r:?}");
        assert!(r.errors.iter().any(|e| e.contains("img/cover.jpg")));
        assert!(r.errors.iter().any(|e| e.contains("img/movie.mp4")));
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn remote_urls_warn_without_disclosing_credentials_or_parameters() {
        let mut r = ProjectReport::default();
        r.html("<html><body><img src='https://person:secret@example.org/path?k=private'></body></html>",&HashSet::new());
        assert!(r.errors.is_empty());
        assert_eq!(r.warnings.len(), 1);
        assert!(r.warnings[0].contains("example.org"));
        assert!(!format!("{r:?}").contains("secret"));
        assert!(!format!("{r:?}").contains("private"));
    }

    #[test]
    fn rust_errors_cover_invalid_manifest_wrong_library_and_missing_source() {
        for (text, expected) in [
            ("[package", "TOML"),
            ("[package]\nname='test'", "cdylib"),
            ("[lib]\npath='../bad.rs'\ncrate-type=['cdylib']", "bad.rs"),
        ] {
            let mut r = ProjectReport::default();
            r.rust(text, &HashSet::new());
            assert!(r.errors.iter().any(|e| e.contains(expected)), "{r:?}");
        }
    }

    #[test]
    fn report_is_bounded_and_does_not_follow_workspace_metadata() {
        let mut r = ProjectReport::default();
        let many = (0..80)
            .map(|i| format!("<img src='{i}.png'>"))
            .collect::<String>();
        r.html(
            &format!("<html><body><img src='.apkforge-name'>{many}</body></html>"),
            &HashSet::new(),
        );
        assert_eq!(r.errors.len(), 12);
        assert!(r.errors[0].contains("Недопустимый"));
        assert_eq!(r.omitted, 69);
    }
}
