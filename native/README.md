# Разработка APKForge Preview

В каталоге crates находятся интерфейс NativeActivity и egui, хранилище проектов, модуль упаковки, локальный предпросмотр, инструменты Linux и агент Qwen. Android-приложение написано на Rust. Системный WebView используется в генерируемых HTML-приложениях.

## Проверка из каталога native

```sh
cargo fmt --all -- --check
cargo test --locked --workspace --exclude apkforge-android --features apkforge-packager/project-keygen
python3 -m unittest discover -s ci
python3 ci/check_release.py --strict
```

Последняя команда проверяет готовность к обновлению исторического пакета org.apkforge.mobile. Она должна блокировать его выпуск при незакрытых критериях. Для отдельной тестовой линии используется только идентификатор org.apkforge.mobile.preview.

## Сборка тестовой линии

Проверенное окружение — Linux x86_64, Rust 1.100 с целью aarch64-linux-android, JDK 17, Android SDK 35, build-tools 34, NDK r29, Python 3 и zip. Задайте ANDROID_JAR, ANDROID_BUILD_TOOLS и ANDROID_NDK_HOME. Java должна быть в PATH.

Из корня репозитория выполните `bash scripts/build-preview.sh` и `python3 scripts/notices.py`. Сценарий создаёт отдельный манифест, проверяет имя пакета, версию, архитектуру и сертификат. Файлы выпуска находятся в dist. Для локальной подписи нужен защищённый каталог APKFORGE_PREVIEW_SIGNING с preview.p12, псевдонимом apkforge-preview и store.pass. Эталонный отпечаток хранится в docs/preview-cert.sha256. Ключ не следует помещать в Git, в APK или в журнал сборки.

При следующем выпуске увеличьте versionCode в манифесте и версию apkforge-android в Cargo.toml и Cargo.lock. Подписывайте тем же ключом Preview. Проверьте установку поверх предыдущей Preview с тестовым проектом.

Для обновления HTML-шаблона используйте `python3 scripts/rebuild-html-runtime.py` с JDK 17 и теми же путями к Android SDK. Скрипт проверяет в DEX определения всех скомпилированных классов, включая WebActivity$1.


### Android CLI в Preview 1.8.8

При сборке нужны также Python 3.11+, curl, dpkg-deb и readelf. Скрипт scripts/codex-android.py принимает пакеты с SHA-256 из подписанного индекса Termux от 26.12.2026. При отсутствии в кэше файлы загружаются с packages.termux.dev. Для воспроизводимости сохраните исходные пакеты в APKFORGE_DEB_CACHE. Скрипт scripts/android-libnames.py адаптирует имена библиотек и RUNPATH в строковой таблице ELF для упаковки в nativeLibraryDir. Содержимое ARM64-архивов не добавляется в Git.

Сертификаты в codex-ca.crt взяты из Termux ca-certificates 1:2026.12.03, SHA-256 архива 88f0589eed0543064cf74b3c327e5dfe17a83dd00081e285c778872fddce7540. Данные о лицензиях находятся в release-assets/licenses/codex. Для проверки Debian выполните в native команду `cargo test -p apkforge-runtime test_live_debian -- --ignored`.
