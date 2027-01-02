<div lang="ru">

# Hookah

[English](../../README.md)

Hookah запускает настроенные инструменты проекта после правки файла и при попытке агента
завершить ход. Короткий отчёт передаётся через интеграцию агента.

## Как агент получает результат

На схеме показано, в какой момент агент может получить замечания. Настроенные проверки
в CI и ревью остаются частью процесса.

<!-- hookah:start workflow -->

<!-- hookah:start lane -->

### Проверки после передачи правок

1. Агент правит файлы.
2. Агент завершает ход.
3. Разработчик или CI запускает проверки.
4. Разработчик разбирает замечания.

<!-- hookah:end lane -->

<!-- hookah:start hookah-lane -->

### Проверки во время работы агента

1. Агент правит файлы.
2. Hookah запускает настроенные проверки.
3. Агент может получить замечания и вернуться к правке.
4. Агент может завершить ход.

<!-- hookah:end hookah-lane -->

<!-- hookah:end workflow -->

## Когда запускаются проверки

<!-- hookah:start timeline -->

1. **Начало сессии.** Hookah может запустить фоновую проверку, чтобы запомнить уже известные
   замечания.
2. **После правки.** Для изменённого файла запускаются настроенные инструменты
   форматирования, линтинга, проверки типов и архитектуры.
3. **При завершении хода.** Hookah проверяет изменённые файлы, запускает настроенный поиск
   неиспользуемого кода и связанные лёгкие тесты. Если правка теста укладывается в лимит,
   возможна и мутационная проверка.

<!-- hookah:start outcomes -->

- **Проверки пройдены.** Интеграция может завершить ход.
- **Есть замечания.** Интеграция может передать их агенту для следующей правки.

<!-- hookah:end outcomes -->

<!-- hookah:end timeline -->

В каком виде приходит отчёт и можно ли задержать завершение хода, зависит от
[интеграции агента](../../README.md#supported-agent-harnesses). О перезаписи файла форматтером
Hookah сообщает отдельно.

```text
hookah: 1 problem. Fix before continuing.
src/lib.rs:28:5: cannot find function `sum_all` in this scope [E0425]
```

## Что показывает мутационный тест

Возьмём функцию на Python, которая проверяет достижение 18 лет. Тест ожидает `True`
при `age = 25`.

<!-- hookah:start mutation -->

- **Исходное условие.** `age >= 18` Тест проходит.
- **Изменённое условие.** `age > 18` Тот же тест проходит.
- **Мутация выжила.** Hookah может сообщить о пропущенном изменении. Проверка, которая ожидает
  `True` при `age = 18`, различит два условия.

<!-- hookah:end mutation -->

## Анализатор нейрослопа (Evidence Vector v2)

Помимо внешних линтеров и тестов, в Hookah встроен нативный **анализатор нейрослопа** на
чистом Rust. Он измеряет структурные горячие точки, дублирование кода и места для ревью
без запуска компиляторов и рантаймов. Вместо единого сводного балла отчёт строится на
**Evidence Vector v2** (три независимые группы метрик с человекочитаемыми подписями в
дашборде и раскрываемой статистикой). В хуках он работает в неблокирующем режиме `warn` по
умолчанию и проверяет регрессии по структурному превышению относительно бейзлайна сессии.

<!-- hookah:start slop -->

- **Структура** `CC > 10 · вложенность > 4 · параметры > 6 · SLOC функции/файла`
  Считает точное превышение порогов по каждой функции и файлу и кормит структурный регрессионный гейт.
- **Дублирование** `клоны Type-2 · Baker prev() · по языкам и ролям`
  Находит точные и параметризованные копии кода (даже при переименовании переменных) без смешивания prod и test.
- **Места для ревью** `catch/except · заглушки · подавления линтеров · комментарии`
  Подсвечивает проглоченные ошибки, `todo!()`/заглушки, `#[allow]`/`NOLINT`/`@SuppressWarnings` и комментарии-пересказы.
- **Сравнение веток и внешние анализаторы** `hookah slop --base main · pyscn · polyscan`
  Сравнивает затронутые файлы ветки до/после (`Branch diff` в `hookah ui`, Orca, T3 Code и VS Code/Cursor) и отображает результаты локально установленных `pyscn` и `polyscan` рядом с нативными метриками.
- **7 языков без внешних зависимостей** `чистый Rust · warn по умолчанию · hookah slop · hookah ui`
  Поддерживает Rust, TypeScript/JavaScript (JSX/TSX), Python, Java, PHP, C/C++, C# и Swift.

<!-- hookah:end slop -->

Подробный разбор Evidence Vector v2, сравнения веток, внешних анализаторов и флагов CLI:
[Sloppiness analysis](../slop/index.md).

## Поддерживаемые агенты и панели

Hookah подключается через нативные хуки или плагины каждого агента, а для оркестраторов
предоставляет живые панели мониторинга.

| Интеграция | Как подключается | Настройка |
|---|---|---|
| Claude Code | `PostToolUse`, `Stop` | [Claude Code](../setup/hooks/cli/claude-code.md) |
| Codex CLI | `PostToolUse`, `Stop` в `config.toml` / `hooks.json` | [Codex CLI](../setup/hooks/cli/codex.md) |
| Cursor | `afterFileEdit`, `stop`, `sessionStart` | [Cursor](../setup/hooks/ide/cursor.md) |
| Qoder | `PostToolUse`, `Stop` в `.qoder/settings.json` | [Qoder](../setup/hooks/cli/qoder.md) |
| ZCode | `SessionStart`, `PostToolUse`, `Stop` | [ZCode](../setup/hooks/zcode.md) |
| Kimi Code | `PostToolUse` в `config.toml` (beta) | [Kimi Code](../setup/hooks/cli/kimi.md) |
| Antigravity CLI | `SessionStart`, `PostToolUse`, `PreInvocation`, `Stop` | [Antigravity CLI](../setup/hooks/cli/antigravity/index.md) |
| opencode | встроенный плагин (`hookah plugin opencode`) | [opencode](../setup/plugins/opencode.md) |
| Hermes Agent | встроенный плагин (`hookah setup hermes`) | [Hermes Agent](../setup/assistants/hermes.md) |
| Pi | встроенное расширение (`hookah plugin pi`) | [Pi](../setup/plugins/pi.md) |
| OpenClaw | встроенный плагин (`hookah plugin openclaw`) | [OpenClaw](../setup/assistants/openclaw.md) |
| Orca | боковая панель и статус-бар (`hookah plugin orca`) + хуки агентов | [Orca](../setup/plugins/orca.md) |
| T3 Code | локальный веб-дашборд в Browser-панели (`hookah ui --install-t3`) + хуки агентов | [T3 Code](../setup/plugins/t3code.md) |
| VS Code / Cursor | встроенная боковая панель 1-в-1 (`hookah ui --install-vscode` / `--install-cursor`) + статус-бар | [VS Code и Cursor](../setup/editors/vscode.md) |

Во всех 11 поддерживаемых харнессах работает сверхбыстрый неблокирующий детектор обхода
write-tool через терминал ([Shell guard](../shell-guard/index.md), `[shell_guard]`, < 20 мкс): он
игнорирует документацию, конфиги и прозу, не запускает проверки сам, а при записи в файлы кода
через редиректы, `sed -i`, `python -c`, `git apply` и т.п. возвращает однострочное требование
прогнать `hookah check` вручную.

## Поддерживаемые проекты

Hookah поддерживает восемь экосистем и определяет инструменты по манифестам и конфигурации проекта.

| Проект | Статические проверки | Тесты | Мутации |
|---|---|---|---|
| TypeScript и JavaScript | Biome, Prettier, ESLint, `tsc`, dependency-cruiser, Knip | Vitest, Jest | Stryker |
| Python | Ruff, Black, ty или mypy, import-linter, Unref или Vulture | pytest | mutmut |
| Rust | rustfmt, Clippy | `cargo test` | cargo-mutants |
| Java (Maven и Gradle) | Spotless, Checkstyle, PMD, SpotBugs, `javac`, ArchUnit | JUnit | PIT |
| PHP (Composer и Mago) | Mago, Pint, PHP-CS-Fixer, ECS, PHPCS/PHPCBF, PHPStan, Psalm, Mago Guard, Deptrac | Pest, PHPUnit | Infection |
| C и C++ (CMake, Meson) | `clang-format`, `clang-tidy`, `clang -fsyntax-only` (opt-in) | CMake + CTest (build barrier) | Нет |
| C# / .NET | CSharpier, компилятор и анализаторы Roslyn, BannedApiAnalyzers | `dotnet test` (VSTest или Microsoft.Testing.Platform), NetArchTest.Rules, ArchUnitNET | Stryker.NET |
| Swift (SwiftPM) | SwiftFormat, `swift format`, SwiftLint, `swift build --target`, Periphery | `swift test` (Swift Testing и XCTest) | Muter |

[Описание инструментов и условий их запуска](../ecosystems.md).
Если проект только начинается и в нём ещё нет линтеров или тестов, запустите `hookah recommend`
или откройте [Starting fresh?](../guides/starting-fresh/index.md). При старте сессии Hookah
также выдаст однострочную подсказку (отключается через `HOOKAH_NO_HINTS=1` или `[hints] enabled = false`).

## Бенчмарки

Последовательные замеры на **Apple M1 Pro** (10 ядер, 16 ГБ RAM, macOS 26.5.2, остановленный
Docker, без искусственного троттлинга) на **1,06 млн SLOC** в четырёх реальных кодовых базах
(три обезличенных промышленных репозитория и сам `hookah`):

| Кодовая база | Объём (SLOC / файлов) | Edit (`hookah` vs полный lint+fmt) | Stop (`hookah --changed` vs полный прогон) | `hookah slop` (1 файл / вся база) |
|---|---|---|---|---|
| **Monorepo A** (Python 3.14 12 пакетов + TS/React 19) | 458.7k / 1 858 | Py `90 мс` vs `91 мс` (кеш Ruff); TS `1.02 с` | Py **`0.38 с`** vs **`149.2 с`** (**394×**) | `6.6 мс` / **`439 мс`** (1 044 kLOC/s) |
| **Service Pair B** (Python 3.12 + TS/React 19, все 7 видов проверок) | 221.2k / 2 810 | FE TS **`3.64 с`** vs **`11.83 с`** (**3.2×**) | BE Py **`4.95 с`** vs **`264.6 с`** (**53.5×**); FE `23.0 с` vs `35.5 с` (**1.5×**) | `6.0 мс` / BE `241 мс`, FE `54 мс` |
| **Polyglot Monorepo C** (Java 17 9 модулей Maven + Py 3.11 + TS 18) | 303.4k / 1 885 | Java `1.60 с`; TS **`1.70 с`** vs **`10.26 с`** (**6.0×**) | Java **`2.87 с`** vs **`71.4 с`** (**24.9×**); Py **`0.39 с`** vs **`139.2 с`** (**356×**) | `6.5–8.0 мс` / **`630 мс`** (482 kLOC/s) |
| **`hookah`** (Rust, 7 крейтов, 6 222 мутанта) | 77.7k / 351 | **`187 мс`** vs **`674 мс`** (**3.6×**) | Без тестов **`4.61 с`** vs **`14.55 с`** (**3.2×**); Scoped-мутанты **`3.67 с`** vs **`360 с`** за 1 крейт (**98×**) | `6.6 мс` / **`78 мс`** (991 kLOC/s) |

Компактный формат вывода дополнительно сокращает объём контекста для модели в **5.4×–148×**.
Полная методология, стенд, распределения и оговорки: [Benchmarks](../benchmarks/index.md).

## Ограничения и фильтр по модели

Лимиты по умолчанию для каждого проекта: 25 целей для связанных тестов, три изменённых
файла кода и 150 строк правки для мутационной проверки. Превышение лимита, таймаут или внутренняя
ошибка дают предупреждение, с которым агент может продолжить работу. Полный набор проверок
можно запускать отдельно в CI. [Настройка лимитов](../configuration.md#budgets).

Чтобы хуки срабатывали для выбранных моделей, задайте список в `.hookah.toml` проекта:

```toml
models = ["claude-sonnet-*", "gpt-5*"]
```

При активном фильтре хук пропускается, если модель неизвестна или не подходит под шаблон.
Ручной `hookah check` остаётся доступен. Команда `hookah config --model gpt-5` показывает
решение для конкретной модели. [Приоритет настроек и поддержка по агентам](../configuration.md#filtering-by-model-models).

## Место в процессе разработки

Это пример последовательности. В конкретном проекте CI и ревью могут идти параллельно.

<!-- hookah:start pipeline -->

1. **Инструкции репозитория.** Файлы `AGENTS.md` и `CLAUDE.md` описывают правила работы.
2. **Правки агента.** Агент меняет код и тесты.
3. **Hookah.** Настроенные проверки могут вернуть замечания во время работы агента.
4. **Хуки Git.** Запускают проверки при соответствующих операциях Git.
5. **CI.** Запускает проверки, предусмотренные командой.
6. **Ревью.** Разработчики оценивают изменения и результаты проверок.

<!-- hookah:end pipeline -->

## Из чего состоит Hookah

<!-- hookah:start architecture -->

- **Интеграции агентов.** Например, Claude Code, Codex, Cursor и opencode вызывают Hookah
  через свои хуки или плагины.
- **CLI.** Обрабатывает команды и связывает компоненты.
- **Интеграции и ввод-вывод.**
  - **Harness.** Принимает события агента и возвращает результат.
  - **Adapters.** Запускает инструменты, читает Git/кеш и подключает чистый Rust-крейт **Slop** (анализатор нейрослопа).
  - **Setup.** Настраивает хуки при установке.
- **Ядро.**
  - **Application.** Описывает сценарии проверок и интерфейсы для адаптеров.
  - **Domain.** Хранит правила проверок, лимиты и модели результата.

<!-- hookah:end architecture -->

[Архитектура и зависимости между компонентами](../architecture.md#layers).

## Установка

[Команды установки для Linux, macOS и Windows](../../README.md#install).
После установки `hookah setup --detect` покажет обнаруженных агентов. Для настройки выберите
свою интеграцию, например:

```sh
hookah setup --detect
hookah setup claude
hookah detect src/main.rs
hookah check src/main.rs
hookah recommend
hookah slop --changed
hookah slop --base main
hookah ui --open          # или --install-t3 / --install-vscode / --install-cursor
```

Полезные разделы: [настройка для агентов](../setup/agents.md),
[конфигурация](../configuration.md), [обновление](../setup/update.md),
[удаление](../setup/uninstall.md).

</div>
