# Разработка APKForge

Хост написан на Rust. Интерфейс использует NativeActivity и egui. Системные окна ввода, браузер, буфер обмена и установщик доступны через JNI. В корне APK нет `classes.dex`. Шаблон для создаваемых пользователем HTML-приложений содержит собственную Activity с системным WebView.

Публичная линия `org.apkforge.mobile.preview` продолжает версии 1.8.7 и 1.8.8. Для этого сохранены имена сценария сборки, профиля Cargo и ключа с суффиксом Preview. В интерфейсе версия 2.0.1 называется APKForge. Для исторической установки `org.apkforge.mobile` действует [отдельный контракт](../docs/release-contract.md).

## Проверки из каталога native

```sh
cargo fmt --all -- --check
cargo test --locked --workspace --exclude apkforge-android --features apkforge-packager/project-keygen
mkdir -p ../dist
rustc --edition 2024 --test crates/apkforge-android/src/insets_cache.rs -o ../dist/test-insets
../dist/test-insets
python3 -m unittest discover -s ci
python3 ci/check_release.py
```

Команда `python3 ci/check_release.py --strict` проверяет именно перенос исторического пакета. До проверки оригинальной подписи, переноса данных и работы на физическом Android 16 она должна завершаться ошибкой. Обычная сборка публичной линии использует отдельную проверку артефакта.

## Подготовка сборки ARM64

Проверенное окружение включает Linux x86_64, Rust 1.100 с целью `aarch64-linux-android`, JDK 17, Android SDK 35, build-tools 34 и NDK r29. Для сценариев нужны Python 3.11 или новее, Bash, GNU Make и утилиты сборки с autotools, curl, dpkg-deb, readelf, zip, unzip и sha256sum. Java должна быть доступна через PATH.

Задайте `ANDROID_JAR` (путь к `platforms/android-35/android.jar`), `ANDROID_BUILD_TOOLS` (каталог с aapt, aapt2, zipalign и apksigner) и `ANDROID_NDK_HOME` (корень NDK). Для кэша можно задать `APKFORGE_DEB_CACHE`. Сохраните эту папку после успешной сборки. Старые версии пакетов могут исчезнуть с зеркал.

Сценарии [prepare-tools.py](../scripts/prepare-tools.py) и [codex-android.py](../scripts/codex-android.py) проверяют SHA-256 исходных пакетов. В [toolchain-packages.json](../scripts/toolchain-packages.json) перечислены версии пакетов Termux. Сборка включает клиент Codex с библиотеками OpenSSL, Node.js, QuickJS, Qwen Code, rustc с sysroot для Android, LLD и ARM64-библиотеки. libxml2 собирается из исходников с NDK. Скрипты адаптируют имена библиотек, зависимости и RUNPATH для каталога `nativeLibraryDir`. Debian устанавливается отдельно.

## Подпись и проверка

Нужен каталог `APKFORGE_PREVIEW_SIGNING` с закрытыми правами, хранилищем `preview.p12`, псевдонимом `apkforge-preview` и файлом пароля `store.pass`. [Публичный отпечаток](../docs/preview-cert.sha256) относится к ключу релизов. Для своей сборки используйте отдельный ключ и его отпечаток в своей локальной копии. Устанавливайте такую сборку в чистом профиле или на эмуляторе. Она не обновит официальный APK. Никогда не добавляйте ключ или пароль в Git, APK и логи.

Из корня репозитория выполните следующие команды.

```sh
bash scripts/build-preview.sh
python3 scripts/notices.py
python3 scripts/verify-release.py dist/APKForge-2.0.1-arm64-v8a.apk
(cd dist && sha256sum APKForge-2.0.1-arm64-v8a.apk APKForge-2.0.1-notices.zip >SHA256SUMS && sha256sum -c SHA256SUMS)
```

Проверка выполняется и во время сборки. Она сверяет пакет, версию, подписи v2 и v3, сертификат, SDK, манифест, CRC, наличие ресурсов и архитектуру всех ELF-файлов. Для каждого файла проверяются зависимости, отсутствие старого пути библиотек Termux и совместимость сегментов LOAD со страницами 16 КиБ. Для несжатых библиотек в ZIP проверяется смещение данных по локальному заголовку. В Android SDK build-tools 35 и новее можно также выполнить `zipalign -c -P 16 -v 4 path/to/app.apk`. Установку и запуск необходимо дополнительно проверять на Android.

Три дополнительных теста используют фактические ресурсы из APK и загрузку Debian по HTTPS. Выполните из корня репозитория после сборки.

```sh
mkdir -p dist/test-assets
unzip -jo dist/APKForge-2.0.1-arm64-v8a.apk assets/rust-arm64.tar.gz assets/qwen-code.tar.gz -d dist/test-assets
export APKFORGE_RUST_ASSET="$PWD/dist/test-assets/rust-arm64.tar.gz"
export APKFORGE_QWEN_ASSET="$PWD/dist/test-assets/qwen-code.tar.gz"
(cd native && cargo test --locked -p apkforge-runtime -- --ignored --test-threads=1)
```

Для обновления HTML-шаблона используйте `python3 scripts/rebuild-html-runtime.py` с JDK 17 и теми же путями к Android SDK. Сценарий проверяет в DEX определения скомпилированных классов, включая `WebActivity$1`.

Перед новым выпуском увеличьте versionCode и versionName в манифесте и версию apkforge-android в Cargo.toml и Cargo.lock. Проверьте установку поверх предыдущей публичной версии с тестовым проектом и повторную установку созданного в ней APK с прежним ключом. [Отчёт для 2.0.1](../docs/release-2.0.1.md).

## Отдельная проверка Debian на Android ARM64

Сценарий `scripts/build-device-probe.sh` создаёт внутренний пакет `org.apkforge.mobile.verify` с отдельным тестовым ключом. Запускайте на чистом тестовом профиле ARM64 с Android 16. Выберите один из двух режимов. Команды выполняются из корня репозитория с теми же переменными SDK и NDK, что и выше.

### Установка через сеть

```sh
bash scripts/build-device-probe.sh --download-debian
adb install -r dist/device-probe-download.apk
```

Этот вариант при запуске загружает Debian и выполняет тот же план установки, что и **Linux → Установить Debian**. Он проверяет размер архива, SHA-256, распаковку, запуск гостевой программы и версию Debian. Для теста нужна сеть.

### Установка из архива

```sh
APKFORGE_TEST_DEBIAN=/path/to/base-debian-arm64.tar.gz bash scripts/build-device-probe.sh
adb install -r dist/device-probe.apk
```

Второй вариант содержит архив прежнего формата, который поддерживает импорт из Android. SHA-256 проверяется до сборки и на устройстве. Для теста не нужна сеть.

### Запуск и результат

```sh
adb shell am start -n org.apkforge.mobile.verify/android.app.NativeActivity
adb logcat --pid="$(adb shell pidof -s org.apkforge.mobile.verify | tr -d '\r')" | grep AF_PROBE
```

Оба варианта создают и подписывают тестовый HTML-проект, затем проверяют Debian. Успешный запуск содержит `/usr/bin/true OK`, вывод оболочки с архитектурой и версией Debian, а также `AF_PROBE PASS`. Ошибка выводится как `AF_PROBE FAIL`. Варианты используют отдельные папки, чтобы готовые файлы одной проверки не влияли на другую. При повторном запуске с уже существующей системой проверка установки останавливается.

Тестовые APK не предназначены для GitHub Releases. Не используйте ключ публичной версии для тестовой подписи.

## Проверка обработки ответа Codex

Внутренний пакет запускает настоящий `codex exec` с локальным тестовым сервером. Установите его в отдельном тестовом профиле, переведите устройство в авиарежим и выключите Wi-Fi. Аккаунт, ключ API и внешняя сеть при запуске не нужны. При первой сборке тестового пакета на компьютере нужен доступ к архивам Codex и OpenSSL.

```sh
bash scripts/build-device-probe.sh --codex-local
adb install -r dist/device-probe-codex.apk
adb shell am start -n org.apkforge.mobile.verify/android.app.NativeActivity
adb logcat --pid="$(adb shell pidof -s org.apkforge.mobile.verify | tr -d '\r')" | grep AF_PROBE
```

В приложении создаётся тестовый проект из двух файлов. Одноразовый сервер на `127.0.0.1` проверяет наличие выбранного файла и отсутствие содержимого второго. Сервер возвращает заранее подготовленный ответ. Проверка сравнивает исходники до подтверждения, применяет изменение, собирает обновление APK с прежним сертификатом и восстанавливает старый файл в отдельной копии проекта. Итоговые строки содержат `Codex review, apply, signed update` и `AF_PROBE PASS`. Вход в сервис и качество ответов модели проверяются отдельно.

## Сверка тестовых APK с публичным

Из корня репозитория укажите собранные тестовые APK через `--probe`. Каждая проверка сверяет идентификатор, код версии, целевой SDK, наличие отдельной подписи и SHA-256 исполняемых файлов и зависимостей в уже упакованных приложениях. Сам модуль интерфейса с тестовым запуском отличается. Тестовые архивы, маркеры режимов проверки и тестовый ключ в публичный APK не входят.

```sh
python3 scripts/verify-release.py dist/APKForge-2.0.1-arm64-v8a.apk \
  --probe dist/device-probe-codex.apk \
  --probe dist/device-probe-download.apk \
  --probe dist/device-probe.apk
```
