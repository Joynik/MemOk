use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

struct Dashboard(Child);

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn dashboard_validates_host_origin_and_mutation_token() {
    let home = tempfile::tempdir().unwrap();
    let mut process = Dashboard(
        Command::new(env!("CARGO_BIN_EXE_memok"))
            .env("HOME", home.path())
            .args(["dashboard", "serve", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(process.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let base = line.trim().strip_prefix("Dashboard running at ").unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut page = agent.get(base).call().unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(page.headers()["x-frame-options"], "DENY");
    assert_eq!(page.headers()["cache-control"], "no-store");
    let html = page.body_mut().read_to_string().unwrap();
    let token = html
        .split_once("name=\"memok-token\" content=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    assert_eq!(token.len(), 32);
    assert!(html.contains("MemOk — Dashboard"));
    assert!(html.contains(r#"<script type="module" src="/dashboard.js"></script>"#));
    for (path, declaration) in [
        ("/dashboard.js", r#"from "./i18n.js""#),
        ("/i18n.js", "export function t("),
    ] {
        let mut script = agent.get(format!("{base}{path}")).call().unwrap();
        assert_eq!(
            script.headers()["content-type"],
            "text/javascript; charset=utf-8"
        );
        assert!(
            script
                .body_mut()
                .read_to_string()
                .unwrap()
                .contains(declaration)
        );
    }
    let health: Value = agent
        .get(format!("{base}/api/health"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(health["ok"], true);
    assert_ne!(health["instance"], token);

    std::fs::write(
        home.path().join(".config/memok/index-state.json"),
        r#"{"status":"partial_error","updated_at":"2026-12-07T12:00:00Z","detail":"1 notes updated","failures":{"/offline/vault":"disk unavailable"}}"#,
    ).unwrap();
    let stats: Value = agent
        .get(format!("{base}/api/stats"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert!(
        stats["index_state"]
            .as_str()
            .unwrap()
            .contains("partial_error")
    );
    assert_eq!(
        stats["index_failures"]["/offline/vault"],
        "disk unavailable"
    );
    assert!(html.contains("id=\"index-failures\""));

    let route = format!("{base}/api/reindex");
    let request = || agent.post(&route);
    assert_eq!(request().send_empty().unwrap().status(), 401);
    assert_eq!(
        request()
            .header("Authorization", "Bearer wrong")
            .send_empty()
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        request()
            .header("Host", "third-party.example")
            .send_empty()
            .unwrap()
            .status(),
        403
    );
    let authorization = format!("Bearer {token}");
    assert_eq!(
        request()
            .header("Authorization", &authorization)
            .header("Origin", "https://third-party.example")
            .send_empty()
            .unwrap()
            .status(),
        403
    );
    let mut accepted = request()
        .header("Authorization", &authorization)
        .header("Origin", base)
        .send_empty()
        .unwrap();
    assert_eq!(accepted.status(), 400);
    let body: Value = accepted.body_mut().read_json().unwrap();
    assert_eq!(body["message"], "No vault configured");

    let config_path = home.path().join(".config/memok/config.toml");
    let vault = home.path().join("vault");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("first.md"), "first").unwrap();
    let mut config: toml::Table =
        toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    config.insert(
        "vaults".into(),
        toml::Value::Array(vec![toml::Value::String(vault.display().to_string())]),
    );
    std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
    let inventory = || -> Value {
        agent
            .get(format!("{base}/api/stats"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    };
    assert_eq!(inventory()["vault_file_count"], 1);
    std::fs::write(vault.join("second.md"), "second").unwrap();
    assert_eq!(
        inventory()["vault_file_count"],
        1,
        "dashboard should reuse its recent inventory"
    );
}
