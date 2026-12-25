use crate::{
    DEFAULT_CONFIG,
    clients::{self, Client},
    index,
};
use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};
use toml_edit::{DocumentMut, value};

pub fn run(path: &Path, args: &[String]) -> io::Result<()> {
    let old = clients::read_config(path)?;
    let mut config: DocumentMut = old
        .as_deref()
        .unwrap_or(DEFAULT_CONFIG)
        .parse()
        .map_err(io::Error::other)?;
    let defaults: DocumentMut = DEFAULT_CONFIG.parse().expect("valid bundled defaults");
    for (name, default) in defaults.as_table().iter() {
        match (config.get_mut(name), default.as_table_like()) {
            (None, _) => {
                config[name] = default.clone();
            }
            (Some(current), Some(values)) => {
                let table = current
                    .as_table_like_mut()
                    .ok_or_else(|| io::Error::other(format!("{name} must be a table")))?;
                for (key, value) in values.iter() {
                    if table.get(key).is_none() {
                        table.insert(key, value.clone());
                    }
                }
            }
            _ => {}
        }
    }
    let mut clients = Vec::new();
    let mut vaults = Vec::new();
    let mut dry_run = false;
    let mut check = false;
    let mut args = args.iter();
    let mut interactive = true;
    while let Some(option) = args.next() {
        interactive = false;
        match option.as_str() {
            "--dry-run" => dry_run = true,
            "--check" => check = true,
            "--vault" => vaults.push(vault(argument(option, args.next())?)?),
            "--backend" | "--database-backend" => {
                config["index"]["backend"] = value(backend(argument(option, args.next())?)?)
            }
            "--database-url" => {
                config["index"]["postgres_url"] = value(argument(option, args.next())?)
            }
            "--qdrant-url" => {
                config["index"]["qdrant_url"] = value(web_url(argument(option, args.next())?)?)
            }
            "--ollama-url" => {
                config["ollama"]["url"] = value(web_url(argument(option, args.next())?)?)
            }
            "--embedding-model" => {
                config["ollama"]["model"] = value(argument(option, args.next())?)
            }
            "--search-language" => {
                config["index"]["search_language"] = value(argument(option, args.next())?)
            }
            "--dashboard-port" => {
                config["dashboard"]["port"] = value(i64::from(
                    argument(option, args.next())?
                        .parse::<u16>()
                        .map_err(io::Error::other)?,
                ))
            }
            "--archive" => {
                let folder = argument(option, args.next())?;
                if folder == "-" {
                    return Err(io::Error::other(
                        "Specify an archive directory or use --clear-exclusions",
                    ));
                }
                update_exclusions(&mut config, folder)?;
            }
            "--clear-exclusions" => update_exclusions(&mut config, "-")?,
            "--include-archive" => config["excluded_directories"]
                .as_array_mut()
                .ok_or_else(|| io::Error::other("Invalid exclusions"))?
                .retain(|entry| entry.as_str() != Some("Archive")),
            "--client" | "--client-write" => clients.push((
                Client::parse(argument(option, args.next())?)?,
                option == "--client-write",
            )),
            _ => return Err(io::Error::other(format!("Unknown init option: {option}"))),
        }
    }
    if interactive {
        if !io::stdin().is_terminal() {
            return Err(io::Error::other(
                "Pass --vault PATH for non-interactive setup",
            ));
        }
        let ru = crate::menu::russian(path);
        let t = |en: &'static str, ru_label: &'static str| if ru { ru_label } else { en };
        println!("{}", t("MemOk setup", "Настройка MemOk"));
        loop {
            let input = prompt(
                t(
                    "Obsidian vault path (blank to finish)",
                    "Путь к хранилищу Obsidian (Enter для завершения)",
                ),
                "",
            )?;
            if input.is_empty() {
                break;
            }
            vaults.push(vault(&input)?);
        }
        let database = prompt(
            t(
                "Index backend (sqlite, qdrant, postgres)",
                "База данных (sqlite, qdrant, postgres)",
            ),
            config["index"]["backend"]
                .as_str()
                .ok_or_else(|| io::Error::other("Expected a string for index.backend"))?,
        )?;
        let database = backend(&database)?;
        config["index"]["backend"] = value(database);
        if database != "sqlite" {
            let url_key = if database == "qdrant" {
                "qdrant_url"
            } else {
                "postgres_url"
            };
            let entered = prompt(
                t(
                    "Database URL (blank to keep current URL)",
                    "Адрес базы данных (Enter сохранит текущий)",
                ),
                "",
            )?;
            let url = if entered.is_empty() {
                config["index"][url_key]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            } else {
                entered
            };
            if database == "qdrant" {
                web_url(&url)?;
            }
            config["index"][url_key] = value(url);
        }
        config["ollama"]["model"] = value(prompt(
            t(
                "Embedding model (Ollama name, local:minilm, local:e5-small or SQLite none)",
                "Модель поиска (имя Ollama, local:minilm, local:e5-small или none для SQLite)",
            ),
            config["ollama"]["model"].as_str().unwrap_or_default(),
        )?);
        if crate::ollama::uses_ollama(config["ollama"]["model"].as_str().unwrap_or_default()) {
            let ollama = prompt(
                t("Ollama URL", "Адрес Ollama"),
                config["ollama"]["url"].as_str().unwrap_or_default(),
            )?;
            config["ollama"]["url"] = value(web_url(&ollama)?);
        }
        if database == "postgres" {
            config["index"]["search_language"] = value(prompt(
                t("PostgreSQL search language", "Язык поиска PostgreSQL"),
                config["index"]["search_language"]
                    .as_str()
                    .unwrap_or("russian"),
            )?);
        }
        let port = prompt(
            t("Dashboard port", "Порт дашборда"),
            &config["dashboard"]["port"]
                .as_integer()
                .unwrap_or(8765)
                .to_string(),
        )?;
        config["dashboard"]["port"] =
            value(i64::from(port.parse::<u16>().map_err(io::Error::other)?));
        println!(
            "{}: {}",
            t("Excluded directories", "Исключённые папки"),
            config["excluded_directories"]
        );
        let archive = prompt(
            t(
                "New exclusion (blank to keep all exclusions, - to clear)",
                "Исключить папку (Enter сохранит список, - очистит его)",
            ),
            "",
        )?;
        update_exclusions(&mut config, &archive)?;
        check = yes(t(
            "Check the embedding model and database now?",
            "Проверить модель и базу данных сейчас?",
        ))?;
        for client in Client::ALL {
            let question = if ru {
                format!("Подключить {client}?")
            } else {
                format!("Connect {client}?")
            };
            if yes(&question)? {
                clients.push((
                    client,
                    yes(&if ru {
                        format!("Разрешить {client} изменять заметки Obsidian?")
                    } else {
                        format!("Allow {client} to modify Obsidian notes?")
                    })?,
                ));
            }
        }
    }
    let configured = config["vaults"]
        .as_array_mut()
        .ok_or_else(|| io::Error::other("vaults must be an array"))?;
    for vault in vaults {
        let path = vault
            .to_str()
            .ok_or_else(|| io::Error::other("Vault paths must be UTF-8"))?;
        if !configured
            .iter()
            .any(|existing| existing.as_str() == Some(path))
        {
            configured.push(path);
        }
    }
    if configured.is_empty() {
        return Err(io::Error::other(
            "Set at least one Obsidian vault with --vault PATH",
        ));
    }

    let configured_count = configured.len();
    let text = config.to_string();
    let settings: index::Config = toml::from_str(&text).map_err(io::Error::other)?;
    settings.validate_model()?;
    if settings.index.backend == "sqlite" {
        index::sqlite::check_profile(&settings.index, &settings.ollama.model)?;
    }
    if check {
        let dimension = settings.dimension()?;
        if settings.index.backend == "postgres" {
            let (_, extension, _) = index::postgres::Store::connect(&settings.index)?.versions()?;
            if extension.is_none() {
                println!(
                    "PostgreSQL is reachable. Enable the vector extension before indexing if the MemOk role cannot install it."
                );
            }
        } else if settings.index.backend == "sqlite" {
            index::sqlite::check()?;
        } else {
            let _ = index::Qdrant::connect(&settings.index)?.exists()?;
        }
        if settings.text_only() {
            println!("SQLite ready for text search")
        } else {
            println!("Model returned {dimension} embedding dimensions; database reached");
        }
    }
    if dry_run {
        println!(
            "Would save {} vaults using {}",
            configured_count, settings.index.backend
        );
    } else if old.as_deref() != Some(text.as_str()) {
        crate::config_directory(path)?;
        clients::replace_config(path, old.as_deref(), &text)?;
        println!("Saved {}", path.display());
    }
    let mut errors = Vec::new();
    for (client, write) in clients {
        if let Err(error) = client.apply(Some(write), false, dry_run) {
            errors.push(format!("{client}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("\n")))
    }
}

fn argument<'a>(option: &str, argument: Option<&'a String>) -> io::Result<&'a str> {
    argument
        .map(String::as_str)
        .filter(|argument| !argument.trim().is_empty() && !argument.starts_with("--"))
        .ok_or_else(|| io::Error::other(format!("Pass a value after {option}")))
}

fn backend(input: &str) -> io::Result<&str> {
    match input {
        "sqlite" => Ok("sqlite"),
        "qdrant" => Ok("qdrant"),
        "postgres" | "postgresql" => Ok("postgres"),
        _ => Err(io::Error::other("Choose qdrant, postgres or sqlite")),
    }
}

fn web_url(url: &str) -> io::Result<&str> {
    let valid = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .and_then(|location| location.split('/').next())
        .is_some_and(|origin| !origin.is_empty());
    if valid && !url.chars().any(char::is_whitespace) {
        Ok(url)
    } else {
        Err(io::Error::other("Expected an HTTP or HTTPS URL"))
    }
}

fn vault(input: &str) -> io::Result<PathBuf> {
    let path = if let Some(path) = input.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?)
            .join(path)
    } else {
        PathBuf::from(input)
    }
    .canonicalize()?;
    if !path.join(".obsidian").is_dir() {
        return Err(io::Error::other(format!(
            "Missing .obsidian directory in {}",
            path.display()
        )));
    }
    Ok(path)
}

fn prompt(label: &str, default: &str) -> io::Result<String> {
    if default.is_empty() {
        eprint!("{label}: ")
    } else {
        eprint!("{label} [{default}]: ")
    }
    io::stderr().flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Setup input ended",
        ));
    }
    if line.trim().is_empty() {
        return Ok(default.into());
    }
    Ok(line.trim().into())
}

fn yes(label: &str) -> io::Result<bool> {
    Ok(matches!(
        prompt(label, "y/N")?.to_lowercase().as_str(),
        "y" | "yes" | "д" | "да"
    ))
}

fn update_exclusions(config: &mut DocumentMut, name: &str) -> io::Result<()> {
    let dirs = config["excluded_directories"]
        .as_array_mut()
        .ok_or_else(|| io::Error::other("excluded_directories must be an array"))?;
    if name == "-" {
        dirs.clear();
    } else if !name.is_empty() && !dirs.iter().any(|dir| dir.as_str() == Some(name)) {
        dirs.push(name);
    }
    Ok(())
}

#[test]
fn setup_keeps_exclusions_until_explicitly_cleared() {
    let mut doc: DocumentMut = r#"excluded_directories = ["Archive", "Private"]"#.parse().unwrap();
    for input in ["", "Private", "Personal"] {
        update_exclusions(&mut doc, input).unwrap();
    }
    assert_eq!(doc["excluded_directories"].as_array().unwrap().len(), 3);
    update_exclusions(&mut doc, "-").unwrap();
    assert!(doc["excluded_directories"].as_array().unwrap().is_empty());
}
