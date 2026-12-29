# LauncherPrestarter

![Окно престартера](docs/screenshot.png)

Это престартер для GravitLauncher, написанный на языке Rust с использованием [tauri](https://v2.tauri.app/)

Он устанавливает **только Java 27** (Liberica JRE с JavaFX) и скачивает её **только с вашего сервера**.

## Java на сервере

LaunchServer сам раздаёт по HTTP всё из папки `updates/`. Из его рабочей папки выполните:

```bash
python3 publish-java.py --from-folder updates/jre-27.0.1.1-winX64 updates/java27
```

Скрипт лежит в `scripts/publish-java.py`, нужен Python 3.8+. Он упаковывает вашу распакованную Java (саму папку не изменяет), определяет платформу по файлу `release` и кладёт в `updates/java27` архив и файл `<платформа>.json`. Для каждой платформы нужна своя папка с Java и отдельный запуск.

Без `--from-folder` скрипт скачивает Liberica 27 с JavaFX у BellSoft для всех платформ.

После обновления Java запустите скрипт ещё раз. Старые архивы можно удалить вручную.

**Важно:** нужна сборка Java с JavaFX (архив Liberica с `-full` в названии), без неё лаунчер не запускается.

## Язык

Престартер и лаунчер могут использовать общий файл `C:\Games\Haswell.Test\language.txt` с кодом языка (`ru`, `en`, `uk`, `be`, `pl`). Окно престартера показывается при каждом запуске не меньше 3 секунд. Престартер читает файл при открытии окна и записывает при нажатии `RU / EN`. LauncherRuntime поддерживает этот файл начиная с v6.

## Подпись файлов Java (по желанию)

С ней престартер установит только ту Java, которую подписали вы, даже если сервер взломают.

```bash
pip install cryptography
python sign-java.py keygen prestarter-signing.key      # один раз, выведет публичный ключ
python sign-java.py sign prestarter-signing.key updates/java27
```

Соберите престартер с этим ключом: поле `public_key` при запуске сборки или переменная `PRESTARTER_PUBLIC_KEY`. Закрытый ключ не кладите в `updates` и никому не передавайте. Подписывайте заново после каждой смены Java (LaunchServer при `build` переписывает `windows-amd64.json`). Без подписи престартер с ключом новую Java не поставит.

## Запасной сервер (по желанию)

В `PRESTARTER_JAVA_URL` можно указать несколько адресов через пробел: следующий используется, если предыдущий недоступен. На нём должны лежать те же файлы.

## Логи

Все логи и отчёты находятся в `C:\Games\Haswell.Test\logs`: `prestarter.log` (ошибки престартера), `prestarter-launcher.log` и `prestarter-launcher.previous.log` (вывод лаунчера в этом и прошлом запуске). Кнопка открытия логов также открывает этот каталог. Логи старых версий переносятся туда при следующем запуске, не перезаписывая существующие файлы; при невозможности записи ошибка также сохраняется рядом с executable престартера.

## Где лежит Java у игрока

Windows: `C:\Games\Haswell.Test\updates\jre-<версия>-winX64` (например, `jre-27.0.1.1-winX64`), на ARM — `-winArm64`. Лаунчер запускает этот существующий runtime напрямую; престартер не создаёт вторую копию `jre-own-*`. Если полная Java 27 уже лежит рядом с `updates` в старой папке `jre-own-<pid>` и текущего манифеста нет, престартер использует её повторно, не удаляет и не создаёт для неё манифест. Если манифест устарел или содержит другой SHA-256, но фактическая версия Java в `updates` совпадает с предлагаемой сервером, она также используется повторно; более новая версия с сервера устанавливается как обычно. Папку `C:\Games\Haswell.Test` лаунчер использует для своих файлов. Престартер создаёт отсутствующий каталог автоматически. Если Windows запрещает запись в корень `C:\`, он пробует папку `Haswell.Test` рядом с текущим executable, затем per-user каталог `%APPDATA%\Haswell.Test`. Для постоянного использования `C:\Games` нужно предоставить пользователю права на запись или выполнить установку с повышенными правами. Java в `updates` престартер не удаляет произвольно: при ошибке запуска удаляется только та установка, которую его собственный манифест называет текущей, а runtime без этого манифеста остаётся нетронутым.

Linux и macOS: папка `GravitLauncherStore/updates` в пользовательских данных.

## Адрес сервера

Адрес задаётся при сборке переменной `PRESTARTER_JAVA_URL`, например `https://launcher.example.com/java27`. В GitHub Actions по умолчанию используется `https://haswell.tech/v27/java27`; можно переопределить его переменной репозитория `PRESTARTER_JAVA_URL` или полем `java_url` при ручном запуске. Для `http://` дополнительно нужна `PRESTARTER_ALLOW_HTTP=1`, но это небезопасно: при перехвате трафика можно подменить и Java, и контрольную сумму.

## Подключение к LaunchServer

Положите собранный `Prestarter.exe` в рабочую папку LaunchServer, выполните `modules load Prestarter` и `build`.

## Автоматические релизы

При обычном push в ветку `arena/**` workflow собирает все платформы и после успешных проверок публикует следующий релиз `vN`. Версия обновляется в `package.json`, `Cargo.toml`, `Cargo.lock` и `tauri.conf.json`. **Не добавляйте `[skip ci]` к коммитам с обычными изменениями:** GitHub тогда не запустит workflow, и релиз не появится. `[skip ci]` используется только для служебного commit версии, который создаёт сам workflow, чтобы не запускать новый релиз рекурсивно. Ручной `workflow_dispatch` по-прежнему доступен для сборки без релиза или с явным `release_tag`; для последнего все четыре версии должны быть заранее подготовлены командой `python3 scripts/prepare-release.py`, иначе сборка остановится до публикации.

## Клонирование репозитория

```bash
git clone -b rust/5.7.x https://github.com/Max-Haswell/LauncherPrestarter-Java27.git
```

## Подготовка окружения (Windows)

- Установите [Visual Studio](https://visualstudio.microsoft.com/) (не Vistal Studio Code) с компонентом "Разработка приложений на C++"
- Следуйте [инструкции](https://rust-lang.org/tools/install/) и по установке окружения для разработки на Rust
- Установите [NodeJS](https://nodejs.org/en/download/current)
- Установите yarn с помощью npm
```bash
npm install --global yarn
```
- Откройте папку с престартером в консоли и выполните следующую команду:
```
yarn
```

## Отладка и сборка

Выполните `yarn tauri dev`, чтобы запустить престартер в режиме отладки.

Выполните `yarn tauri build` для сборки итогового exe файла. Он будет лежать в `src-tauri/target/release`

## Редактирование дизайна

### Настройка IDE

[VS Code](https://code.visualstudio.com/) + [Svelte](https://marketplace.visualstudio.com/items?itemName=svelte.svelte-vscode) + [Tauri](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer).

### Архитектура проекта

В папке `src` находится исходный код фронтенда(по сути, проект на Svelte который собирается в html/css/js с помощью vite)

В папке `src-tauri` находится исходный код бекенда(явдяющийся Rust приложением)

Полезные ссылки:

- [Svelte](https://svelte.dev/)
- [Tauri](https://v2.tauri.app/)
- [Rust](https://rust-lang.org/)
- [CSS](https://developer.mozilla.org/en-US/docs/Web/CSS)
- [HTML](https://developer.mozilla.org/en-US/docs/Web/HTML)
- [JavaScript](https://developer.mozilla.org/en-US/docs/Web/JavaScript)

### Смена иконки

Логотип, отображаемый внутри приложения находится в `src/lib/assets/images/logo.png`

Для замены лого в панели задач выполните команду

```bash
yarn tauri icon PATH_TO_ICON_PNG
```
