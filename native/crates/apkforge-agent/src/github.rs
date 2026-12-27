//! Release-only publishing. Never upload a project tree, key, or credentials.
use apkforge_core::content_hash;
use serde_json::{Value, json};
use std::time::Duration;
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, String>;
#[derive(Clone, Copy, PartialEq, Default)]
pub enum Mode {
    #[default]
    Existing,
    Private,
    Public,
}
enum Call<'a> {
    Get,
    Post(Value),
    Patch(Value),
    Upload(&'a [u8]),
}
trait Api {
    fn call(&self, path: &str, call: Call<'_>) -> Result<Value>;
}
pub struct Client {
    token: Zeroizing<String>,
    http: ureq::Agent,
}
impl Client {
    pub fn new(token: String) -> Result<Self> {
        let token = Zeroizing::new(token);
        if !(20..=256).contains(&token.trim().len())
            || !token
                .trim()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("Скопируй только токен GitHub.".into());
        }
        Ok(Self {
            token,
            http: ureq::Agent::config_builder()
                .max_redirects(0)
                .timeout_connect(Some(Duration::from_secs(15)))
                .timeout_global(Some(Duration::from_secs(180)))
                .build()
                .into(),
        })
    }
    pub fn check(&self, mode: Mode, destination: &str, tag: &str) -> Result<Plan> {
        check(self, mode, destination, tag)
    }
    pub fn publish(&self, plan: Plan, notes: &str, apk: &[u8]) -> Result<String> {
        publish(self, plan, notes, apk)
    }
}
impl Api for Client {
    fn call(&self, path: &str, call: Call<'_>) -> Result<Value> {
        let host = if matches!(call, Call::Upload(_)) {
            "uploads.github.com"
        } else {
            "api.github.com"
        };
        let url = format!("https://{host}{path}");
        let auth = Zeroizing::new(format!("Bearer {}", self.token.trim()));
        macro_rules! req {
            ($method:ident) => {
                self.http
                    .$method(&url)
                    .header("Authorization", auth.as_str())
                    .header("User-Agent", "APKForge-Android")
                    .header("Accept", "application/vnd.github+json")
            };
        }
        let mut r = match call {
            Call::Get => req!(get).call(),
            Call::Post(v) => req!(post).send_json(v),
            Call::Patch(v) => req!(patch).send_json(v),
            Call::Upload(bytes) => req!(post)
                .header("Content-Type", "application/vnd.android.package-archive")
                .send(bytes),
        }
        .map_err(|e| match e {
            ureq::Error::StatusCode(401) => "Токен отклонён или истёк.".to_owned(),
            ureq::Error::StatusCode(403) => {
                "GitHub запретил операцию. Проверь права токена и лимиты.".into()
            }
            ureq::Error::StatusCode(404) => {
                "Репозиторий или ветка недоступны. Проверь имя и доступ токена.".into()
            }
            ureq::Error::StatusCode(409) => {
                "Ветка ещё не готова. Проверь первый коммит в репозитории и повтори выпуск.".into()
            }
            ureq::Error::StatusCode(422) => {
                "Имя или тег уже заняты либо не приняты GitHub. Проверь релизы и ветку.".into()
            }
            ureq::Error::StatusCode(n) => format!("Ошибка GitHub HTTP {n}."),
            _ => "Нет ответа от GitHub. Проверь сеть и состояние релиза перед повтором.".into(),
        })?;
        if !r.status().is_success() {
            return Err("GitHub вернул перенаправление. Проверь адрес репозитория.".into());
        }
        let data = r
            .body_mut()
            .with_config()
            .limit(2 * 1024 * 1024)
            .read_to_vec()
            .map_err(|_| "Неполный ответ GitHub")?;
        serde_json::from_slice(&data).map_err(|_| "Неожиданный ответ GitHub".into())
    }
}
pub fn looks_secret(s: &str) -> bool {
    ["github_pat_", "ghp_", "gho_", "ghs_", "ghu_", "ghr_"]
        .iter()
        .any(|prefix| s.contains(prefix))
}
fn valid(s: &str) -> bool {
    if looks_secret(s) {
        return false;
    }
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with('.')
        && !s.ends_with('.')
        && !s.ends_with(".lock")
        && !s.contains("..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}
pub struct Plan {
    login: String,
    repo: String,
    private: bool,
    tag: String,
    id: Option<u64>,
}
impl Plan {
    pub fn login(&self) -> &str {
        &self.login
    }
    pub fn repo(&self) -> &str {
        &self.repo
    }
    pub fn private(&self) -> bool {
        self.private
    }
    pub fn tag(&self) -> &str {
        &self.tag
    }
    pub fn create(&self) -> bool {
        self.id.is_none()
    }
}
fn repository(v: &Value, repo: &str) -> Result<(u64, bool)> {
    if !v["full_name"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case(repo))
        || v["archived"] == true
        || v["disabled"] == true
        || v["permissions"]["push"] == false
    {
        return Err("Проверь имя репозитория и право записи.".into());
    }
    Ok((
        v["id"].as_u64().ok_or("Нет ID репозитория")?,
        v["private"].as_bool().ok_or("Неизвестная видимость")?,
    ))
}
pub fn destination(mode: Mode, text: &str) -> Result<String> {
    let dest = text.trim().trim_end_matches('/');
    let dest = dest.strip_prefix("https://github.com/").unwrap_or(dest);
    let dest = dest.strip_suffix(".git").unwrap_or(dest);
    if mode == Mode::Existing {
        if let Some((owner, name)) = dest.split_once('/')
            && valid(owner)
            && valid(name)
        {
            return Ok(dest.to_string());
        }
        return Err("Укажи владелец/репозиторий или полный HTTPS-адрес на GitHub.".into());
    }
    if valid(dest) {
        return Ok(dest.to_owned());
    }
    Err("Укажи имя нового репозитория латиницей без пробелов.".into())
}
fn available_tag(api: &impl Api, repo: &str, tag: &str) -> Result<()> {
    let tags = api.call(
        &format!("/repos/{repo}/git/matching-refs/tags/{tag}"),
        Call::Get,
    )?;
    let reference = format!("refs/tags/{tag}");
    if tags
        .as_array()
        .ok_or("Не удалось проверить теги.")?
        .iter()
        .any(|t| t["ref"] == reference)
    {
        return Err("Тег уже существует. Собери обновление или задай новый тег.".into());
    }
    Ok(())
}
fn check(api: &impl Api, mode: Mode, dest: &str, tag: &str) -> Result<Plan> {
    let dest = destination(mode, dest)?;
    let tag = tag.trim();
    if !valid(tag) || tag.starts_with('-') {
        return Err("Укажи тег, например v1.0.2.".into());
    }
    let existing = mode == Mode::Existing;
    let me = api.call("/user", Call::Get)?;
    let login = me["login"]
        .as_str()
        .filter(|s| valid(s))
        .ok_or("Не удалось определить аккаунт")?
        .to_owned();
    let repo = if existing {
        dest.to_owned()
    } else {
        format!("{login}/{dest}")
    };
    let (id, private) = if existing {
        let (id, p) = repository(&api.call(&format!("/repos/{repo}"), Call::Get)?, &repo)?;
        available_tag(api, &repo, tag)?;
        (Some(id), p)
    } else {
        (None, mode == Mode::Private)
    };
    Ok(Plan {
        login,
        repo,
        private,
        id,
        tag: tag.to_owned(),
    })
}
fn publish(api: &impl Api, p: Plan, notes: &str, apk: &[u8]) -> Result<String> {
    if looks_secret(notes) {
        return Err("В описании найден возможный токен. Удали его перед публикацией.".into());
    }
    if !apk.starts_with(b"PK\x03\x04") || apk.len() > 80 * 1024 * 1024 || notes.len() > 12000 {
        return Err("Проверь APK (до 80 МБ) и длину описания.".into());
    }
    let repo = &p.repo;
    let name = repo.split_once('/').unwrap().1;
    let base = format!("/repos/{repo}");
    let repo_info = if p.create() {
        api.call(
            "/user/repos",
            Call::Post(json!({"name":name,"private":p.private,"auto_init":true})),
        )?
    } else {
        api.call(&base, Call::Get)?
    };
    let (id, private) = repository(&repo_info, repo)?;
    if p.id.is_some_and(|prev| prev != id) || private != p.private {
        return Err("Репозиторий или видимость изменились. Повтори проверку.".into());
    }
    let tag = &p.tag;
    if p.id.is_some() {
        available_tag(api, repo, tag)?;
    }
    let expected = format!("sha256:{}", content_hash(apk));
    let unchanged = || -> Result<()> {
        let (current, visibility) = repository(&api.call(&base, Call::Get)?, repo)?;
        if current != id || visibility != p.private {
            return Err(
                "Адрес или видимость репозитория изменились. Публикация остановлена.".into(),
            );
        }
        Ok(())
    };
    let metadata = json!({"tag_name":tag,"name":format!("{name} {tag}"),"body":notes,"draft":true,"prerelease":false});
    let draft = api
        .call(&format!("{base}/releases"), Call::Post(metadata))
        .map_err(|e| {
            format!("{repo} уже существует. {e} Для повтора выбери существующий репозиторий.")
        })?;
    let rid = draft["id"]
        .as_u64()
        .filter(|_| draft["draft"] == true && draft["tag_name"] == *tag)
        .ok_or("Проверь черновики GitHub.")?;
    let path = format!("{base}/releases/{rid}");
    let asset = format!("{name}-{tag}.apk");
    let finish = || -> Result<String> {
        unchanged()?;
        let uploaded = api.call(&format!("{path}/assets?name={asset}"), Call::Upload(apk))?;
        if uploaded["state"] != "uploaded" || uploaded["size"].as_u64() != Some(apk.len() as u64) {
            return Err("Размер загрузки не подтверждён.".into());
        }
        if uploaded["digest"].as_str() != Some(expected.as_str()) || uploaded["name"] != asset {
            return Err(
                "GitHub не подтвердил имя и SHA-256 загруженного APK. Релиз оставлен в черновиках."
                    .into(),
            );
        }
        unchanged()?;
        let release = api.call(
            &path,
            Call::Patch(json!({"draft":false,"make_latest":"true"})),
        )?;
        if release["id"] != rid
            || release["draft"] != false
            || release["tag_name"] != *tag
            || release["prerelease"] != false
        {
            return Err("Публикация не подтверждена.".into());
        }
        Ok(format!("https://github.com/{repo}/releases/tag/{tag}"))
    };
    finish().map_err(|e| {
        format!("{e} Проверь релиз и черновики в разделе Releases репозитория {repo}.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Fake {
        private: bool,
        bad_size: bool,
        bad_digest: bool,
        changed_after_upload: bool,
        steps: RefCell<Vec<String>>,
    }
    impl Fake {
        fn new(private: bool) -> Self {
            Self {
                private,
                bad_size: false,
                bad_digest: false,
                changed_after_upload: false,
                steps: Default::default(),
            }
        }
    }
    const APK: &[u8] = b"PK\x03\x04test";
    impl Api for Fake {
        fn call(&self, path: &str, call: Call<'_>) -> Result<Value> {
            self.steps.borrow_mut().push(path.to_owned());
            let changed = self.changed_after_upload
                && self.steps.borrow().iter().any(|p| p.contains("/assets?"));
            let repo = json!({"id":12,"full_name":"dev/App","private":self.private ^ changed,"permissions":{"push":true}});
            Ok(match (path, call) {
                ("/user", Call::Get) => json!({"login":"dev"}),
                ("/user/repos", Call::Post(data)) => {
                    assert_eq!(
                        data,
                        json!({"auto_init":true,"private":self.private,"name":"App"})
                    );
                    repo
                }
                ("/repos/dev/App", Call::Get) => repo,
                ("/repos/dev/App/git/matching-refs/tags/v1.0.2", Call::Get) => json!([]),
                ("/repos/dev/App/git/matching-refs/tags/v1", Call::Get) => {
                    json!([{"ref":"refs/tags/v1"}])
                }
                ("/repos/dev/App/releases", Call::Post(data)) => {
                    assert_eq!(data["tag_name"], "v1.0.2");
                    assert_eq!(data["draft"], true);
                    assert_eq!(data["body"], "changes");
                    json!({"id":81,"tag_name":"v1.0.2","draft":true})
                }
                ("/repos/dev/App/releases/81/assets?name=App-v1.0.2.apk", Call::Upload(data)) => {
                    assert_eq!(data, APK);
                    json!({"size":if self.bad_size{0}else{APK.len()},"state":"uploaded","name":"App-v1.0.2.apk",
                      "digest":if self.bad_digest{"sha256:invalid".to_owned()}else{format!("sha256:{}",content_hash(data))}})
                }
                ("/repos/dev/App/releases/81", Call::Patch(data)) => {
                    assert_eq!(data, json!({"draft":false,"make_latest":"true"}));
                    json!({"id":81,"tag_name":"v1.0.2","draft":false,"prerelease":false})
                }
                _ => panic!("Unexpected GitHub request: {path}"),
            })
        }
    }
    #[test]
    fn private_and_public_creation() {
        for m in [Mode::Public, Mode::Private] {
            let api = Fake::new(m == Mode::Private);
            let plan = check(&api, m, "App", "v1.0.2").unwrap();
            assert_eq!(api.steps.borrow().len(), 1);
            assert_eq!(
                publish(&api, plan, "changes", APK).unwrap(),
                "https://github.com/dev/App/releases/tag/v1.0.2"
            );
            assert_eq!(api.steps.borrow().len(), 7)
        }
    }
    #[test]
    fn existing_does_not_change_visibility() {
        for private in [true, false] {
            let api = Fake::new(private);
            let plan = check(
                &api,
                Mode::Existing,
                "https://github.com/dev/App/",
                "v1.0.2",
            )
            .unwrap();
            assert_eq!(plan.private(), private);
            publish(&api, plan, "changes", APK).unwrap();
            assert!(!api.steps.borrow().iter().any(|p| p == "/user/repos"));
        }
    }
    #[test]
    fn changed_visibility_blocks_upload() {
        let mut api = Fake::new(true);
        let plan = check(&api, Mode::Existing, "dev/App", "v1.0.2").unwrap();
        api.private = false;
        assert!(publish(&api, plan, "changes", APK).is_err());
        assert_eq!(api.steps.borrow().len(), 4);
    }
    #[test]
    fn duplicate_tag_and_token_in_notes_block_writes() {
        let api = Fake::new(false);
        assert!(check(&api, Mode::Existing, "dev/App", "v1").is_err());
        let plan = check(&api, Mode::Public, "App", "v1.0.2").unwrap();
        assert!(publish(&api, plan, "github_pat_example", APK).is_err());
        assert_eq!(api.steps.borrow().len(), 4);
    }
    #[test]
    fn partial_upload_stays_draft() {
        let mut api = Fake::new(true);
        api.bad_size = true;
        let plan = check(&api, Mode::Private, "App", "v1.0.2").unwrap();
        assert!(publish(&api, plan, "changes", APK).is_err());
        assert_eq!(api.steps.borrow().len(), 5);
    }
    #[test]
    fn tampered_or_newly_public_upload_is_not_published() {
        for digest in [true, false] {
            let mut api = Fake::new(true);
            api.bad_digest = digest;
            api.changed_after_upload = !digest;
            let plan = check(&api, Mode::Private, "App", "v1.0.2").unwrap();
            assert!(publish(&api, plan, "changes", APK).is_err());
            assert!(
                !api.steps
                    .borrow()
                    .iter()
                    .any(|path| path == "/repos/dev/App/releases/81")
            );
        }
    }
    #[test]
    fn reject_bad_input_before_network() {
        let api = Fake::new(true);
        for s in [
            "../App",
            "dev/App?x",
            "dev/App#test",
            "https://evil.org/a/b",
            "dev/../x",
            "dev/",
        ] {
            assert!(check(&api, Mode::Existing, s, "v2").is_err())
        }
        assert!(check(&api, Mode::Private, "App", "x&name=bad").is_err());
        assert!(api.steps.borrow().is_empty())
    }
}
