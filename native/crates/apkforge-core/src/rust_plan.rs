//! A bounded offline subset of Cargo manifests for the built-in Android compiler.
//! No build.rs, proc macros, network resolution, user linker flags or config.
use crate::{ProjectKind, ProjectStore, check_public_path, invalid, private_path};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct LocalCrate {
    pub name: String,
    pub package: String,
    pub version: String,
    pub edition: String,
    pub directory: PathBuf,
    pub entry: PathBuf,
    pub dependencies: Vec<(String, usize)>,
}

fn safe_name(name: &str) -> io::Result<String> {
    if name.len() > 80
        || !name
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid("Неверное имя пакета в Cargo.toml"));
    }
    Ok(name.replace('-', "_"))
}
fn resolve(parent: &Path, relative: &str) -> io::Result<PathBuf> {
    if relative.is_empty()
        || relative.len() > 512
        || relative.contains(['\\', ':'])
        || relative.chars().any(char::is_control)
    {
        return Err(invalid("Проверь путь в Cargo.toml"));
    }
    let mut result = parent.to_owned();
    for part in Path::new(relative).components() {
        match part {
            Component::Normal(p) if !p.to_string_lossy().starts_with('.') => result.push(p),
            Component::CurDir => (),
            Component::ParentDir if result.pop() => (),
            _ => return Err(invalid("Путь Cargo выходит за пределы исходников")),
        }
    }
    if !result.as_os_str().is_empty() {
        let name = result
            .to_str()
            .ok_or_else(|| invalid("Некорректный путь"))?;
        check_public_path(name)?;
        if private_path(name) {
            return Err(invalid("Личные файлы нельзя использовать для сборки"));
        }
    }
    Ok(result)
}
struct Planner<'a> {
    store: &'a ProjectStore,
    id: &'a str,
    files: HashSet<PathBuf>,
    visiting: HashSet<PathBuf>,
    ready: HashMap<PathBuf, usize>,
    units: Vec<LocalCrate>,
}
const FULL: &str = "Для этого Cargo.toml нужен Cargo в Debian. Встроенная сборка поддерживает библиотеки с локальными path-зависимостями без build.rs, процедурных макросов и дополнительных функций.";
impl Planner<'_> {
    fn visit(&mut self, dir: PathBuf) -> io::Result<usize> {
        if let Some(index) = self.ready.get(&dir) {
            return Ok(*index);
        }
        if self.visiting.len() + self.units.len() >= 24 {
            return Err(invalid("Для большого проекта выбери Cargo в Debian"));
        }
        if !self.visiting.insert(dir.clone()) {
            return Err(invalid("В Cargo.toml циклическая зависимость"));
        }
        let manifest = dir.join("Cargo.toml");
        let text = self.store.read_text(
            self.id,
            manifest.to_str().ok_or_else(|| invalid("Путь Cargo"))?,
        )?;
        let doc = text.parse::<toml::Table>().map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} · {e}", manifest.display()),
            )
        })?;
        let pkg = doc
            .get("package")
            .and_then(|t| t.as_table())
            .ok_or_else(|| invalid("Нет [package] в Cargo.toml"))?;
        let lib = doc.get("lib").and_then(|t| t.as_table());
        if pkg.get("build").is_some_and(|b| b.as_bool() != Some(false))
            || (!pkg.contains_key("build") && self.files.contains(&dir.join("build.rs")))
            || ["build-dependencies", "target", "patch", "replace"]
                .iter()
                .any(|k| doc.contains_key(*k))
            || doc
                .get("features")
                .and_then(|v| v.get("default"))
                .is_some_and(|a| a.as_array().is_none_or(|a| !a.is_empty()))
            || lib.is_some_and(|l| l.get("proc-macro").and_then(|x| x.as_bool()) == Some(true))
        {
            return Err(invalid(FULL));
        }
        let package = pkg
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| invalid("В [package] нет name"))?;
        safe_name(package)?;
        let name = safe_name(
            lib.and_then(|t| t.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or(package),
        )?;
        let version = pkg
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("0.0.0");
        if version.len() > 80 || version.chars().any(char::is_control) {
            return Err(invalid("Неверная версия Cargo"));
        }
        let edition = pkg
            .get("edition")
            .and_then(|v| v.as_str())
            .unwrap_or("2015");
        if !matches!(edition, "2015" | "2018" | "2021" | "2024") {
            return Err(invalid("Неизвестная редакция Rust"));
        }
        let types = lib
            .and_then(|l| l.get("crate-type"))
            .and_then(|x| x.as_array());
        if dir.as_os_str().is_empty()
            && !types.is_some_and(|v| v.iter().any(|t| t.as_str() == Some("cdylib")))
        {
            return Err(invalid("В [lib] укажи crate-type = [\"cdylib\"]"));
        }
        if types.is_some_and(|v| v.iter().any(|t| t.as_str() == Some("proc-macro"))) {
            return Err(invalid(FULL));
        }
        let path = lib
            .and_then(|v| v.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("src/lib.rs");
        let entry = resolve(&dir, path)?;
        if !self.files.contains(&entry) {
            return Err(io::Error::other(format!("Нет файла {}", entry.display())));
        }
        let mut dependencies = Vec::new();
        if let Some(deps) = doc.get("dependencies") {
            for (alias, value) in deps.as_table().ok_or_else(|| invalid(FULL))? {
                let dep = value.as_table().ok_or_else(|| invalid(FULL))?;
                if dep
                    .keys()
                    .any(|k| !matches!(k.as_str(), "path" | "package" | "version"))
                {
                    return Err(invalid(FULL));
                }
                let sub = resolve(
                    &dir,
                    dep.get("path")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| invalid(FULL))?,
                )?;
                let index = self.visit(sub)?;
                let expected = dep.get("package").and_then(|v| v.as_str()).unwrap_or(alias);
                if self.units[index].package != expected {
                    return Err(invalid(
                        "Имя локальной зависимости не совпадает с [package].name",
                    ));
                }
                let link = if dep.contains_key("package") {
                    safe_name(alias)?
                } else {
                    self.units[index].name.clone()
                };
                dependencies.push((link, index));
            }
        }
        let index = self.units.len();
        self.ready.insert(dir.clone(), index);
        self.visiting.remove(&dir);
        self.units.push(LocalCrate {
            name,
            package: package.into(),
            version: version.into(),
            edition: edition.into(),
            directory: dir,
            entry,
            dependencies,
        });
        Ok(index)
    }
}
impl ProjectStore {
    pub fn rust_plan(&self, id: &str) -> io::Result<Vec<LocalCrate>> {
        if self.get(id)?.kind != ProjectKind::Rust {
            return Err(invalid("Нужен проект Rust"));
        }
        let files = self
            .shareable_files(id)?
            .into_iter()
            .map(|f| PathBuf::from(f.path))
            .collect();
        let mut planner = Planner {
            store: self,
            id,
            files,
            visiting: HashSet::new(),
            ready: HashMap::new(),
            units: Vec::new(),
        };
        planner.visit(PathBuf::new())?;
        Ok(planner.units)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_plan_resolves_path_dependencies_in_order() {
        let s = crate::tests::store();
        let id = s.create("Test", ProjectKind::Rust).unwrap().id;
        let original = s.read_text(&id, "Cargo.toml").unwrap();
        assert_eq!(s.rust_plan(&id).unwrap().len(), 1);
        s.write_text(
            &id,
            "dep/Cargo.toml",
            "[package]\nname='helper'\nversion='1.0.0'\nedition='2021'",
        )
        .unwrap();
        s.write_text(&id, "dep/src/lib.rs", "pub fn value()->u32{42}")
            .unwrap();
        s.write_text(
            &id,
            "Cargo.toml",
            &format!("{original}\n[dependencies]\nmore={{package='helper',path='./dep'}}"),
        )
        .unwrap();
        let plan = s.rust_plan(&id).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[1].dependencies, vec![("more".into(), 0)]);
        assert_eq!(plan[0].entry, Path::new("dep/src/lib.rs"));
        s.write_text(
            &id,
            "dep/Cargo.toml",
            "[package]\nname='helper'\n[dependencies]\nroot={path='..'}",
        )
        .unwrap();
        assert!(s.rust_plan(&id).is_err());
    }
    #[test]
    fn does_not_run_untrusted_hooks_or_resolve_registry_dependencies() {
        let s = crate::tests::store();
        let id = s.create("Test", ProjectKind::Rust).unwrap().id;
        let original = s.read_text(&id, "Cargo.toml").unwrap();
        for line in [
            "foo='1.2'",
            "helper={path='../secret'}",
            "bad={path='/data'}",
            "a={git='https://example.org'}",
            "a={path='.',features=['bad']}",
        ] {
            s.write_text(
                &id,
                "Cargo.toml",
                &format!("{original}\n[dependencies]\n{line}"),
            )
            .unwrap();
            assert!(s.rust_plan(&id).is_err());
        }
        s.write_text(&id, "Cargo.toml", &original).unwrap();
        s.write_text(&id, "build.rs", "fn main(){}").unwrap();
        assert!(s.rust_plan(&id).is_err());
    }
}
