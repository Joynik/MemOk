use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

#[test]
#[ignore = "requires a disposable PostgreSQL database with pgvector and a live Ollama model"]
fn postgres_indexes_searches_and_deletes() {
    let dsn = std::env::var("MEMOK_TEST_POSTGRES_URL").expect("disposable PostgreSQL database URL");
    let ollama =
        std::env::var("MEMOK_TEST_OLLAMA_URL").unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let model =
        std::env::var("MEMOK_TEST_OLLAMA_MODEL").unwrap_or_else(|_| "all-minilm:latest".into());
    let mut postgres = Client::connect(&dsn, NoTls).unwrap();
    let empty: bool = postgres
        .query_one("SELECT to_regnamespace('memok') IS NULL", &[])
        .unwrap()
        .get(0);
    assert!(
        empty,
        "the test requires a fresh database without a memok schema"
    );

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("vault");
    let config = home.path().join(".config/memok");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(
        root.join("plants.md"),
        "Томаты растут в теплице. Tomatoes need warm weather. [[soil]]",
    )
    .unwrap();
    fs::write(root.join("soil.md"), "Compost and soil preparation.").unwrap();
    let config_path = config.join("config.toml");
    fs::write(&config_path, format!(
        "vaults = [{:?}]\nauto_index = false\n[ollama]\nurl = {ollama:?}\nmodel = {model:?}\n[index]\nbackend = \"postgres\"\npostgres_url = {dsn:?}\nsearch_language = \"russian\"\n",
        root.to_str().unwrap()
    )).unwrap();

    assert!(run(home.path(), "reindex", None).contains("Indexed 2 notes"));
    let count: i64 = postgres
        .query_one("SELECT count(*) FROM memok.passages", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 2);
    for (mode, query) in [
        ("keyword", "томаты"),
        ("semantic", "tomatoes in a greenhouse"),
        ("hybrid", "tomatoes"),
    ] {
        let result = tool(
            home.path(),
            "search_vault",
            json!({
                "mode":mode,"query":query,"limit":1,"graph_expand":true,"vault":"vault"
            }),
        );
        assert!(result.contains("**plants.md**"), "{mode}: {result}");
        assert!(result.contains("**soil.md**"), "{mode}: {result}");
    }

    let stored: String = postgres
        .query_one("SELECT graph FROM memok.notes WHERE path='plants.md'", &[])
        .unwrap()
        .get(0);
    assert!(stored.contains("soil"));
    postgres
        .batch_execute("ALTER TABLE memok.notes DROP COLUMN graph")
        .unwrap();
    let legacy = tool(
        home.path(),
        "get_note_connections",
        json!({"filepath":"plants.md"}),
    );
    assert!(legacy.contains("soil.md"), "{legacy}");
    let before = tool(home.path(), "list_indexed_notes", json!({}));
    assert!(before.contains("2 notes indexed"), "{before}");
    fs::remove_file(root.join("plants.md")).unwrap();
    assert!(run(home.path(), "reindex", None).contains("Indexed 1 notes"));
    let count: i64 = postgres
        .query_one("SELECT count(*) FROM memok.passages", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 1);
    let after = tool(
        home.path(),
        "search_vault",
        json!({"mode":"keyword","query":"томаты"}),
    );
    assert!(after.contains("No matching"), "{after}");

    let other = home.path().join("nested/vault");
    fs::create_dir_all(&other).unwrap();
    for (vault, marker) in [(&root, "Alpha"), (&other, "Bravo")] {
        fs::write(
            vault.join("plants.md"),
            format!("Tomatoes. {marker}. [[soil]]"),
        )
        .unwrap();
        fs::write(vault.join("soil.md"), format!("Soil for {marker}")).unwrap();
    }
    let settings = fs::read_to_string(&config_path).unwrap();
    let (_, settings) = settings.split_once('\n').unwrap();
    fs::write(
        &config_path,
        format!("vaults = [{root:?}, {other:?}]\n{settings}"),
    )
    .unwrap();
    assert!(run(home.path(), "reindex", None).contains("Indexed 4 notes"));
    for mode in ["keyword", "semantic", "hybrid"] {
        let result = tool(
            home.path(),
            "search_vault",
            json!({"mode":mode,"query":"tomatoes","limit":2,"graph_expand":true}),
        );
        assert_eq!(
            result.matches("**vault/plants.md**").count(),
            2,
            "{mode}: {result}"
        );
        assert!(!result.contains("Soil for Alpha"), "{mode}: {result}");
        assert!(!result.contains("Soil for Bravo"), "{mode}: {result}");
    }

    let temporarily_unavailable = home.path().join("offline");
    fs::rename(&root, &temporarily_unavailable).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(
        other.join("new.md"),
        "This note was indexed during the outage",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .arg("reindex")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let count: i64 = postgres
        .query_one("SELECT count(*) FROM memok.notes", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        count, 5,
        "the healthy vault progressed and old notes were retained"
    );
    let report = run(home.path(), "status", None);
    assert!(report.contains("partial_error"), "{report}");
    assert!(report.contains(root.to_str().unwrap()), "{report}");

    fs::remove_dir(&root).unwrap();
    fs::rename(temporarily_unavailable, &root).unwrap();
    assert!(run(home.path(), "reindex", None).contains("Indexed 5 notes"));
    let report = run(home.path(), "status", None);
    assert!(report.contains("Index status: ready"), "{report}");
    assert!(!report.contains("partial_error"), "{report}");
    let notes = tool(home.path(), "list_indexed_notes", json!({}));
    assert!(notes.starts_with("**5 notes indexed**\n\n"), "{notes}");
    assert!(notes.contains("plants.md  _(indexed "), "{notes}");

    use std::os::unix::fs::PermissionsExt;
    let blocked = root.join("plants.md");
    let permissions = fs::metadata(&blocked).unwrap().permissions();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&blocked).is_err() {
        fs::write(root.join("zz-after-failure.md"), "Still indexed").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_memok"))
            .env("HOME", home.path())
            .arg("reindex")
            .output()
            .unwrap();
        assert!(!output.status.success());
        let report = run(home.path(), "status", None);
        assert!(report.contains("plants.md: Permission denied"), "{report}");
        let notes = tool(home.path(), "list_indexed_notes", json!({}));
        assert!(notes.contains("zz-after-failure.md"), "{notes}");
        let count: i64 = postgres
            .query_one("SELECT count(*) FROM memok.notes", &[])
            .unwrap()
            .get(0);
        assert_eq!(count, 6, "the unreadable note's old record remains indexed");
    }
    fs::set_permissions(blocked, permissions).unwrap();
}

fn tool(home: &std::path::Path, name: &str, arguments: Value) -> String {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    let output = run(home, "run", Some(&request.to_string()));
    let response: Value = serde_json::from_str(&output).unwrap();
    assert!(response["result"].get("isError").is_none(), "{response}");
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .into()
}

fn run(home: &std::path::Path, command: &str, input: Option<&str>) -> String {
    let mut process = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home)
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        writeln!(process.stdin.take().unwrap(), "{input}").unwrap();
    }
    let output = process.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
#[ignore = "requires disposable PostgreSQL and Qdrant instances and live Ollama models"]
fn migration_preserves_previous_index_until_verified() {
    let dsn = std::env::var("MEMOK_TEST_POSTGRES_URL").expect("disposable PostgreSQL URL");
    let qdrant = std::env::var("MEMOK_TEST_QDRANT_URL").expect("disposable Qdrant URL");
    let ollama =
        std::env::var("MEMOK_TEST_OLLAMA_URL").unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let model =
        std::env::var("MEMOK_TEST_OLLAMA_MODEL").unwrap_or_else(|_| "all-minilm:latest".into());
    let next_model = std::env::var("MEMOK_TEST_MIGRATION_MODEL")
        .unwrap_or_else(|_| "qwen3-embedding:0.6b".into());
    let mut postgres = Client::connect(&dsn, NoTls).unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("vault");
    let config = home.path().join(".config/memok");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(
        root.join("plants.md"),
        "Томаты растут в теплице. Tomatoes grow in warm weather.",
    )
    .unwrap();
    let path = config.join("config.toml");
    let original = format!(
        "# preserved comment\nvaults = [{:?}]\nauto_index = false\n[ollama]\nurl = {ollama:?}\nmodel = {model:?}\n[index]\nbackend = \"qdrant\"\nqdrant_url = {qdrant:?}\nqdrant_collection = \"migration_source\"\npostgres_url = {dsn:?}\n",
        root.to_str().unwrap()
    );
    fs::write(&path, &original).unwrap();
    assert!(run(home.path(), "reindex", None).contains("Indexed 1 notes"));
    let search = || {
        tool(
            home.path(),
            "search_vault",
            json!({"mode":"keyword","query":"tomatoes"}),
        )
    };
    let migrate = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_memok"))
            .env("HOME", home.path())
            .arg("migrate")
            .args(args)
            .output()
            .unwrap()
    };

    let preview = migrate(&[
        "--backend",
        "postgres",
        "--embedding-model",
        &next_model,
        "--dry-run",
    ]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(String::from_utf8_lossy(&preview.stdout).contains("Would rebuild 1 notes"));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let namespace_count: i64 = postgres
        .query_one(
            "SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'memok%'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(namespace_count, 0);

    let failure = migrate(&[
        "--backend",
        "postgres",
        "--embedding-model",
        "memok-missing-test-model:missing",
        "--yes",
    ]);
    assert!(!failure.status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(search().contains("plants.md"));
    let state_path = config.join("index-state.json");
    let state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(state["status"], "failed");

    let missing = home.path().join("unavailable-vault");
    let with_missing = original.replace(
        &format!("vaults = [{root:?}]"),
        &format!("vaults = [{missing:?}, {root:?}]"),
    );
    fs::write(&path, &with_missing).unwrap();
    let failure = migrate(&["--backend", "postgres", "--yes"]);
    assert!(!failure.status.success());
    assert_eq!(fs::read_to_string(&path).unwrap(), with_missing);
    let state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(state["status"], "failed");
    assert!(
        state["detail"]
            .as_str()
            .unwrap()
            .contains("unavailable-vault")
    );
    assert!(search().contains("plants.md"));
    fs::write(&path, &original).unwrap();

    let namespace_count: i64 = postgres
        .query_one(
            "SELECT count(*) FROM pg_namespace WHERE nspname LIKE 'memok_%'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        namespace_count, 0,
        "failed migration left a temporary schema"
    );

    let fallback = home.path().join("disconnected-vault");
    fs::rename(&root, &fallback).unwrap();
    fs::create_dir(&root).unwrap();
    let protected = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .arg("reindex")
        .output()
        .unwrap();
    assert!(!protected.status.success());
    assert!(search().contains("plants.md"));
    let protected_migration = migrate(&["--backend", "postgres", "--yes"]);
    assert!(!protected_migration.status.success());
    assert!(String::from_utf8_lossy(&protected_migration.stderr).contains("appears empty"));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(search().contains("plants.md"));
    fs::remove_dir(&root).unwrap();
    fs::rename(&fallback, &root).unwrap();

    let applied = migrate(&[
        "--backend",
        "postgres",
        "--embedding-model",
        &next_model,
        "--yes",
    ]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let text = fs::read_to_string(&path).unwrap();
    let active: toml::Table = toml::from_str(&text).unwrap();
    assert!(text.contains("# preserved comment"));
    assert_eq!(active["index"]["backend"].as_str(), Some("postgres"));
    assert_eq!(
        active["ollama"]["model"].as_str(),
        Some(next_model.as_str())
    );
    let schema = active["index"]["postgres_schema"].as_str().unwrap();
    assert!(schema.starts_with("memok_"));
    assert!(search().contains("plants.md"));

    let previous_schema = schema.to_owned();
    let applied = migrate(&["--embedding-model", &model, "--yes"]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let active: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(active["index"]["backend"].as_str(), Some("postgres"));
    assert_ne!(
        active["index"]["postgres_schema"].as_str(),
        Some(previous_schema.as_str())
    );
    assert_eq!(active["ollama"]["model"].as_str(), Some(model.as_str()));
    let previous_exists: bool = postgres
        .query_one(
            "SELECT to_regnamespace($1::text) IS NOT NULL",
            &[&previous_schema],
        )
        .unwrap()
        .get(0);
    assert!(previous_exists);
    assert!(search().contains("plants.md"));

    let qdrant_collections = || -> Value {
        ureq::get(format!("{qdrant}/collections"))
            .call()
            .unwrap()
            .body_mut()
            .read_json::<Value>()
            .unwrap()["result"]["collections"]
            .clone()
    };
    let before = qdrant_collections();
    let postgres_config = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        postgres_config.replace(
            &format!("vaults = [{root:?}]"),
            &format!("vaults = [{missing:?}, {root:?}]"),
        ),
    )
    .unwrap();
    assert!(!migrate(&["--backend", "qdrant", "--yes"]).status.success());
    assert_eq!(
        qdrant_collections(),
        before,
        "failed migration left a temporary collection"
    );
    fs::write(&path, postgres_config).unwrap();

    let applied = migrate(&["--backend", "qdrant", "--yes"]);
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let active: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(active["index"]["backend"].as_str(), Some("qdrant"));
    assert_ne!(
        active["index"]["qdrant_collection"].as_str(),
        Some("migration_source")
    );
    assert!(search().contains("plants.md"));

    fs::write(&path, original).unwrap();
    assert!(
        search().contains("plants.md"),
        "the previous Qdrant index must remain readable"
    );
}

#[test]
#[ignore = "requires a disposable PostgreSQL database with pgvector and a live Ollama model"]
fn postgres_rolls_back_a_late_passage_failure_and_retries_in_order() {
    let dsn = std::env::var("MEMOK_TEST_POSTGRES_URL").unwrap();
    let url =
        std::env::var("MEMOK_TEST_OLLAMA_URL").unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let model =
        std::env::var("MEMOK_TEST_OLLAMA_MODEL").unwrap_or_else(|_| "all-minilm:latest".into());
    let mut db = Client::connect(&dsn, NoTls).unwrap();
    let schema = format!("memok_batch_{}", uuid::Uuid::new_v4().simple());
    let home = tempfile::tempdir().unwrap();
    let vault = home.path().join("notes");
    let config = home.path().join(".config/memok");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir(&vault).unwrap();
    let note = vault.join("sample.md");
    fs::write(&note, "initial").unwrap();
    fs::write(config.join("config.toml"),format!(
        "vaults=[{vault:?}]\nauto_index=false\n[ollama]\nurl={url:?}\nmodel={model:?}\n[index]\nbackend='postgres'\npostgres_url={dsn:?}\npostgres_schema='{schema}'"
    )).unwrap();
    run(home.path(), "reindex", None);
    db.batch_execute(&format!(
        "ALTER TABLE {schema}.passages ADD CONSTRAINT test_late_failure CHECK (position < 64)"
    ))
    .unwrap();
    let large = "tomato garden ".repeat(5200) + "final marker";
    fs::write(&note, &large).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_memok"))
        .env("HOME", home.path())
        .arg("reindex")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("test_late_failure"), "{error}");
    let row=db.query_one(&format!("SELECT n.body, p.body FROM {schema}.notes n JOIN {schema}.passages p USING(vault,path)"),&[]).unwrap();
    assert_eq!(row.get::<_, String>(0), "initial");
    assert_eq!(row.get::<_, String>(1), "initial");
    db.batch_execute(&format!(
        "ALTER TABLE {schema}.passages DROP CONSTRAINT test_late_failure"
    ))
    .unwrap();
    run(home.path(), "reindex", None);
    let rows = db
        .query(
            &format!("SELECT position, body FROM {schema}.passages ORDER BY position"),
            &[],
        )
        .unwrap();
    assert!(rows.len() > 64);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.get::<_, i32>(0), i as i32);
    }
    assert!(
        rows.last()
            .unwrap()
            .get::<_, String>(1)
            .ends_with("final marker")
    );
    db.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .unwrap();
}
