use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};

#[derive(Clone, Default, Deserialize, Serialize)]
struct Counts {
    requests: u64,
    results: u64,
    errors: u64,
    duration_ms: f64,
}

#[derive(Deserialize, Serialize)]
struct Bucket {
    hour: i64,
    backend: String,
    mode: String,
    outcome: String,
    #[serde(flatten)]
    counts: Counts,
}

fn hour() -> i64 {
    jiff::Timestamp::now().as_second().div_euclid(3600)
}

fn read(path: &Path) -> io::Result<Vec<Bucket>> {
    match fs::read(path.with_file_name("search-metrics.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(error) => Err(error),
    }
}

pub fn record(
    path: &Path,
    backend: &str,
    mode: &str,
    results: Option<usize>,
    elapsed: Duration,
) -> io::Result<()> {
    if !matches!(backend, "qdrant" | "postgres" | "sqlite")
        || !matches!(mode, "hybrid" | "semantic" | "keyword")
    {
        return Ok(());
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_file_name("search-metrics.lock"))?;
    lock.lock()?;
    let current = hour();
    let outcome = if results.is_some() {
        "success"
    } else {
        "error"
    };
    let mut rows = read(path)?;
    rows.retain(|row| (current - 23..=current).contains(&row.hour));
    let position = rows.iter().position(|row| {
        row.hour == current && row.backend == backend && row.mode == mode && row.outcome == outcome
    });
    let index = position.unwrap_or(rows.len());
    if position.is_none() {
        rows.push(Bucket {
            hour: current,
            backend: backend.into(),
            mode: mode.into(),
            outcome: outcome.into(),
            counts: Counts::default(),
        });
    }
    let counts = &mut rows[index].counts;
    counts.requests = counts.requests.saturating_add(1);
    counts.results = counts
        .results
        .saturating_add(results.unwrap_or_default() as u64);
    counts.errors = counts.errors.saturating_add(u64::from(results.is_none()));
    counts.duration_ms += elapsed.as_secs_f64() * 1000.;

    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("Configuration path has no parent"))?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut file, &rows)?;
    file.flush()?;
    file.persist(path.with_file_name("search-metrics.json"))
        .map_err(io::Error::other)?;
    Ok(())
}

pub fn snapshot(path: &Path) -> Value {
    let rows = read(path);
    let available = rows.is_ok();
    let current = hour();
    let mut series = std::collections::BTreeMap::<_, Counts>::new();
    let mut total = Counts::default();
    for row in rows
        .unwrap_or_default()
        .into_iter()
        .filter(|row| (current - 23..=current).contains(&row.hour))
    {
        if !matches!(row.backend.as_str(), "qdrant" | "postgres" | "sqlite")
            || !matches!(row.mode.as_str(), "hybrid" | "semantic" | "keyword")
            || !matches!(row.outcome.as_str(), "success" | "error")
        {
            continue;
        }
        let counts = series
            .entry((row.backend, row.mode, row.outcome))
            .or_default();
        for target in [counts, &mut total] {
            target.requests = target.requests.saturating_add(row.counts.requests);
            target.results = target.results.saturating_add(row.counts.results);
            target.errors = target.errors.saturating_add(row.counts.errors);
            target.duration_ms += row.counts.duration_ms;
        }
    }
    let series: Vec<_> = series
        .into_iter()
        .map(|((backend, mode, outcome), counts)| {
            json!({"backend":backend,"mode":mode,"outcome":outcome,"requests":counts.requests,
            "duration_ms":counts.duration_ms,"results":counts.results,"errors":counts.errors})
        })
        .collect();
    json!({"available":available,"requests":total.requests,"duration_ms":total.duration_ms,
        "results":total.results,"errors":total.errors,"series":series})
}

pub fn prometheus(path: &Path) -> String {
    let snapshot = snapshot(path);
    let mut output = String::new();
    use std::fmt::Write as _;
    for (name, key, divisor) in [
        ("requests", "requests", 1.),
        ("duration_seconds", "duration_ms", 1000.),
        ("results", "results", 1.),
        ("errors", "errors", 1.),
    ] {
        let _ = writeln!(output, "# TYPE memok_search_{name} gauge");
        let series = snapshot["series"].as_array().expect("series array");
        if series.is_empty() {
            let _ = writeln!(output, "memok_search_{name} 0");
        }
        for row in series {
            let value = row[key].as_f64().unwrap_or_default() / divisor;
            let _ = writeln!(
                output,
                "memok_search_{name}{{backend={},mode={},outcome={}}} {value}",
                row["backend"], row["mode"], row["outcome"]
            );
        }
    }
    let _ = writeln!(
        output,
        "# TYPE memok_search_metrics_available gauge\nmemok_search_metrics_available {}",
        u8::from(snapshot["available"] == true)
    );
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_store_only_bounded_aggregate_dimensions() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        record(
            &path,
            "postgres",
            "keyword",
            Some(3),
            Duration::from_millis(500),
        )
        .unwrap();
        record(
            &path,
            "postgres",
            "keyword",
            None,
            Duration::from_millis(10),
        )
        .unwrap();
        record(&path, "invalid", "keyword", Some(9), Duration::from_secs(1)).unwrap();
        let snapshot = snapshot(&path);
        assert_eq!(snapshot["requests"], 2);
        assert_eq!(snapshot["results"], 3);
        assert_eq!(snapshot["errors"], 1);
        assert!(prometheus(&path).contains("memok_search_duration_seconds{backend=\"postgres\",mode=\"keyword\",outcome=\"success\"} 0.5"));
    }
}
