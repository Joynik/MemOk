use crate::vault::Vaults;
use dialoguer::{
    Input, Select,
    console::{Key, Term},
};
use std::{fs, io, path::Path};
type Text = [&'static str; 2];
type Command = (&'static [&'static str], Text, Text);
const COMMANDS: &[Command] = &[
    (
        &["init"],
        ["Set up MemOk", "Настроить MemOk"],
        [
            "Choose vaults, storage and search model.",
            "Выберите хранилища, базу и модель поиска.",
        ],
    ),
    (
        &["language"],
        ["Language", "Язык"],
        [
            "Press Enter to switch to Russian.",
            "Нажмите Enter для перехода на английский.",
        ],
    ),
    (
        &["theme"],
        ["Theme", "Тема"],
        [
            "Enter switches between dark and light.",
            "Enter меняет тёмную тему на светлую и обратно.",
        ],
    ),
    (
        &["vaults"],
        ["List vaults", "Хранилища"],
        ["Show configured folders.", "Показать подключённые папки."],
    ),
    (
        &["open"],
        ["Open note", "Открыть заметку"],
        [
            "Open a Markdown file in Obsidian.",
            "Открыть файл Markdown в Obsidian.",
        ],
    ),
    (
        &["migrate"],
        ["Search model", "Модель поиска"],
        [
            "Changing the model rebuilds the index.",
            "Смена модели запустит переиндексацию.",
        ],
    ),
    (
        &["reindex"],
        ["Reindex vaults", "Обновить индекс"],
        [
            "Scan all notes. This can take a while.",
            "Проверить все заметки. Это займёт время.",
        ],
    ),
    (
        &["dashboard"],
        ["Open dashboard", "Открыть дашборд"],
        [
            "View activity in your browser.",
            "Посмотреть статистику в браузере.",
        ],
    ),
    (
        &["dashboard", "stop"],
        ["Stop dashboard", "Остановить дашборд"],
        [
            "Stop the local dashboard server.",
            "Остановить локальный сервер дашборда.",
        ],
    ),
    (
        &["run"],
        ["Start MCP", "Запустить MCP"],
        [
            "Run the server in this terminal.",
            "Запустить сервер в этом терминале.",
        ],
    ),
    (
        &["stop"],
        ["Stop MCP", "Остановить MCP"],
        [
            "Disconnect all running MCP sessions.",
            "Завершить все сеансы MCP.",
        ],
    ),
    (
        &["connect"],
        ["Connect client", "Подключить клиент"],
        [
            "Grant a client access to MemOk.",
            "Открыть клиенту доступ к MemOk.",
        ],
    ),
    (
        &["disconnect"],
        ["Disconnect client", "Отключить клиент"],
        [
            "Remove MemOk from client settings.",
            "Удалить MemOk из настроек клиента.",
        ],
    ),
    (
        &["skill", "install"],
        ["Install agent skill", "Установить скилл"],
        [
            "Install in ~/.agents/skills/memok.",
            "Установить в ~/.agents/skills/memok.",
        ],
    ),
    (
        &["status"],
        ["Service status", "Состояние сервиса"],
        [
            "Check vaults, model and index.",
            "Проверить хранилища, модель и индекс.",
        ],
    ),
    (
        &["logs"],
        ["Show logs", "Журнал событий"],
        [
            "Read recent service events.",
            "Показать последние события сервиса.",
        ],
    ),
    (
        &["config", "edit"],
        ["Edit configuration", "Изменить конфигурацию"],
        [
            "Open config.toml in your editor.",
            "Открыть config.toml в редакторе.",
        ],
    ),
    (
        &["update"],
        ["Check for updates", "Проверить обновления"],
        [
            "Check for a newer release online.",
            "Проверить наличие новой версии в сети.",
        ],
    ),
    (
        &["version"],
        ["Show version", "Версия"],
        [
            "Show the installed version.",
            "Показать установленную версию.",
        ],
    ),
    (
        &["help"],
        ["Help", "Справка"],
        [
            "List command line options.",
            "Показать параметры командной строки.",
        ],
    ),
    (&[], ["Quit", "Выход"], ["Close the menu.", "Закрыть меню."]),
];

#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
struct Preferences {
    russian: bool,
    light: bool,
    last: String,
}
impl Preferences {
    fn t(&self, pair: Text) -> &'static str {
        pair[usize::from(self.russian)]
    }
    fn load(path: &Path) -> Self {
        crate::clients::read_config(&path.with_file_name("menu.json"))
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default()
    }
    fn save(&self, path: &Path) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        serde_json::to_writer(&mut file, self)?;
        file.persist(path.with_file_name("menu.json"))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
pub fn russian(path: &Path) -> bool {
    Preferences::load(path).russian
}

struct Screen {
    running: Option<bool>,
    storage: String,
    color: bool,
}
impl Screen {
    fn new(path: &Path) -> Self {
        let storage = fs::read_to_string(path)
            .ok()
            .and_then(|s| toml::from_str::<crate::config::Config>(&s).ok())
            .map(|c| {
                let model = match c.ollama.model.as_str() {
                    "local:e5-small" => "E5 Small",
                    m => m,
                };
                format!("{} · {}", c.index.backend, model)
                    .chars()
                    .filter(|c| c.is_ascii_graphic() || matches!(c, ' ' | '·'))
                    .take(42)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            running: crate::runtime::mcp_running(path).ok(),
            storage,
            color: std::env::var_os("NO_COLOR").is_none()
                && std::env::var("TERM").as_deref() != Ok("dumb"),
        }
    }
    fn render(&self, p: &Preferences, pos: usize, rows: usize, cols: usize) -> String {
        let w = cols.saturating_sub(1).min(108);
        let wide = w >= 76 && rows >= 12;
        let n = rows
            .saturating_sub(if wide { 3 } else { 6 })
            .clamp(1, COMMANDS.len());
        let start = pos.saturating_sub(n / 2).min(COMMANDS.len() - n);
        let theme = if p.light {
            [
                "30;107",
                "38;2;0;105;104;107",
                "97;48;2;0;105;104",
                "32;107",
                "38;2;153;78;0;107",
            ]
        } else {
            [
                "37;48;2;16;21;33",
                "1;38;2;101;227;218;48;2;16;21;33",
                "1;38;2;101;227;218;48;2;22;61;67",
                "92;48;2;16;21;33",
                "93;48;2;16;21;33",
            ]
        };
        let paint = |text: &str, width: usize, k: usize| {
            let line = format!("{text:<width$.width$}");
            if self.color {
                format!("\x1b[{}m{line}\x1b[0m", theme[k])
            } else {
                line
            }
        };
        let mut lines = Vec::new();
        let status = match self.running {
            Some(true) => p.t(["● MCP running", "● MCP запущен"]),
            Some(false) => p.t(["○ MCP stopped", "○ MCP остановлен"]),
            None => "MCP ?",
        };
        lines.push(format!(
            "{}{}",
            paint(" MemOk", 9.min(w), 1),
            paint(
                status,
                w.saturating_sub(9),
                if self.running == Some(true) { 3 } else { 4 }
            )
        ));
        let (cmd, title, hint) = COMMANDS[pos];
        if rows >= 8 {
            let group = match cmd {
                ["init" | "language" | "theme"] | ["config", "edit"] => {
                    p.t(["Settings", "Настройки"])
                }
                ["vaults" | "open" | "migrate" | "reindex"] => p.t(["Memory", "Память"]),
                ["update" | "version" | "help"] | [] => p.t(["About", "О программе"]),
                _ => p.t(["Services", "Сервисы"]),
            };
            lines.push(paint(
                &format!(" {group}  ·  {}/{}", pos + 1, COMMANDS.len()),
                w,
                1,
            ));
        }
        let warning = matches!(cmd, ["stop"] | ["migrate"] | ["reindex"] | ["disconnect"]);
        let detail = p.t(hint);
        let split = if wide { 29 } else { w };
        let wrap = |text: &str, width: usize| {
            let mut parts = Vec::new();
            let mut line = String::new();
            for word in text.split_whitespace() {
                if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
                    parts.push(line);
                    line = String::new();
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            parts.push(line);
            parts
        };
        let hint_lines = wrap(detail, if wide { w - split - 3 } else { w });
        let info = [p.t(title), "", &self.storage, ""];
        let value = |args: &[&str]| match args {
            ["language"] => p.t(["English", "Русский"]),
            ["theme"] => {
                if p.light {
                    p.t(["Light", "Светлая"])
                } else {
                    p.t(["Dark", "Тёмная"])
                }
            }
            _ => "",
        };
        for (i, (args, name, _)) in COMMANDS.iter().enumerate().skip(start).take(n) {
            let mark = if pos == i { "❯" } else { " " };
            let mut line = paint(
                &format!(" {mark} {} {}", p.t(*name), value(args)),
                split,
                if pos == i { 2 } else { 0 },
            );
            if wide {
                let j = i - start;
                let text = info
                    .get(j)
                    .copied()
                    .or_else(|| hint_lines.get(j.checked_sub(4)?).map(String::as_str))
                    .unwrap_or_default();
                line += &paint(" │ ", 3, 1);
                line += &paint(
                    text,
                    w - split - 3,
                    match j {
                        0 => 1,
                        4.. if warning => 4,
                        _ => 0,
                    },
                );
            }
            lines.push(line);
        }
        if !wide && rows >= 6 {
            lines.push(paint(&self.storage, w, 1));
            for line in hint_lines.iter().take(rows.saturating_sub(lines.len() + 1)) {
                lines.push(paint(line, w, if warning { 4 } else { 0 }));
            }
        }
        let keys = if w < 50 {
            " ↑↓  Enter  Esc  q"
        } else {
            p.t([
                " ↑↓ Move   Enter Select   Esc Quit   ? Help",
                " ↑↓ Выбор   Enter Открыть   Esc Выход   ? Справка",
            ])
        };
        lines.push(paint(keys, w, 1));
        lines.truncate(rows);
        lines.join("\r\n")
    }
}

fn pick(path: &Path, p: &mut Preferences) -> io::Result<Option<usize>> {
    let term = Term::stderr();
    let screen = Screen::new(path);
    let mut pos = COMMANDS
        .iter()
        .position(|c| c.0.join(" ") == p.last && !p.last.is_empty())
        .unwrap_or(0);
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            eprint!("\x1b[0m\x1b[?25h\x1b[?1049l");
        }
    }
    let _restore = Restore;
    eprint!("\x1b[?1049h\x1b[?25l");
    loop {
        let (rows, cols) = term.size();
        eprint!(
            "\x1b[H\x1b[2J{}",
            screen.render(p, pos, rows.into(), cols.into())
        );
        let len = COMMANDS.len();
        match term.read_key_raw()? {
            Key::Escape | Key::CtrlC | Key::Char('q') => return Ok(None),
            Key::Home => pos = 0,
            Key::End => pos = len - 1,
            Key::ArrowDown => pos = (pos + 1) % len,
            Key::ArrowUp => pos = (pos + len - 1) % len,
            Key::Char('?') => pos = COMMANDS.iter().position(|c| c.0 == ["help"]).unwrap(),
            Key::Enter => {
                let cmd = COMMANDS[pos].0;
                if cmd.is_empty() {
                    return Ok(None);
                }
                p.last = cmd.join(" ");
                match cmd {
                    ["language"] => p.russian = !p.russian,
                    ["theme"] => p.light = !p.light,
                    _ => {
                        let _ = p.save(path);
                        return Ok(Some(pos));
                    }
                }
                p.save(path)?;
            }
            _ => {}
        }
    }
}

pub fn choose(path: &Path) -> io::Result<Option<Vec<String>>> {
    let mut prefs = Preferences::load(path);
    let Some(pos) = pick(path, &mut prefs)? else {
        return Ok(None);
    };
    let command = COMMANDS[pos].0;
    let mut args: Vec<_> = command.iter().map(|arg| (*arg).into()).collect();
    match command {
        [] => return Ok(None),
        ["connect"] | ["disconnect"] => {
            let mut clients = crate::clients::Client::ALL.map(|c| c.to_string()).to_vec();
            clients.push(prefs.t(["All clients", "Все клиенты"]).into());
            let Some(client) = select(
                prefs.t(["Choose an MCP client", "Выберите клиент MCP"]),
                &clients,
            )?
            else {
                return Ok(None);
            };
            args.push(
                crate::clients::Client::ALL
                    .get(client)
                    .map_or("all", |c| c.id())
                    .into(),
            );
            if command == ["connect"] {
                let Some(mode) = select(
                    prefs.t(["MCP tools", "Инструменты MCP"]),
                    &[prefs.t(["Compact", "Лёгкий"]), prefs.t(["Full", "Полный"])],
                )?
                else {
                    return Ok(None);
                };
                if mode == 1 {
                    args.push("--full".into());
                }
                let Some(access) = select(
                    prefs.t(["Access", "Доступ"]),
                    &[
                        prefs.t(["Read only", "Только чтение"]),
                        prefs.t(["Read and write", "Чтение и запись"]),
                    ],
                )?
                else {
                    return Ok(None);
                };
                if access == 1 {
                    args.push("--allow-write".into());
                }
            }
        }
        ["migrate"] => args.extend([
            "--embedding-model".into(),
            prompt(prefs.t(["New embedding model", "Новая модель поиска"]))?,
        ]),
        ["open"] => {
            let vaults: Vaults =
                toml::from_str(&fs::read_to_string(path)?).map_err(io::Error::other)?;
            let roots: Vec<_> = vaults
                .roots()
                .iter()
                .map(|root| root.display().to_string())
                .collect();
            let root = match roots.as_slice() {
                [] => prompt(prefs.t([
                    "Absolute path to the Obsidian vault",
                    "Полный путь к хранилищу Obsidian",
                ]))?,
                [root] => root.clone(),
                _ => {
                    let Some(index) =
                        select(prefs.t(["Choose a vault", "Выберите хранилище"]), &roots)?
                    else {
                        return Ok(None);
                    };
                    roots[index].clone()
                }
            };
            args.extend([
                "--vault".into(),
                root,
                "--".into(),
                prompt(prefs.t([
                    "Markdown note path relative to the vault",
                    "Путь к заметке от корня хранилища",
                ]))?,
            ]);
        }
        _ => {}
    }
    Ok(Some(args))
}

fn select(prompt: &str, items: &[impl std::fmt::Display]) -> io::Result<Option<usize>> {
    Select::new()
        .with_prompt(prompt)
        .items(items)
        .default(0)
        .interact_opt()
        .map_err(io::Error::other)
}

fn prompt(label: &str) -> io::Result<String> {
    Input::new()
        .with_prompt(label)
        .interact_text()
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preferences_are_local_and_default_to_english() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "vaults = []").unwrap();
        let mut p = Preferences::load(&path);
        assert!(!p.russian && !p.light);
        p.russian = true;
        p.light = true;
        p.last = "dashboard stop".into();
        p.save(&path).unwrap();
        let saved = Preferences::load(&path);
        assert!(saved.russian && saved.light);
        assert_eq!(saved.last, "dashboard stop");
        assert_eq!(fs::read_to_string(path).unwrap(), "vaults = []");
    }
    #[test]
    fn all_commands_fit_and_remain_visible_when_scrolling() {
        let screen = Screen {
            running: Some(true),
            storage: "sqlite · E5 Small".into(),
            color: false,
        };
        for russian in [true, false] {
            let p = Preferences {
                russian,
                ..Default::default()
            };
            for (pos, (_, name, _)) in COMMANDS.iter().enumerate() {
                for (rows, cols) in [(6, 32), (10, 42), (24, 64), (12, 77), (24, 100)] {
                    let frame = screen.render(&p, pos, rows, cols);
                    assert_eq!(frame.contains('│'), cols >= 77);
                    assert!(frame.contains(&format!("❯ {}", p.t(*name))), "{frame}");
                    assert!(frame.lines().count() <= rows);
                    assert!(frame.lines().all(|s| s.chars().count() < cols));
                    assert!(!frame.contains('\x1b'));
                }
            }
        }
    }
}
