use serde::Deserialize;
use serde_json::json;
use std::{io, thread, time::Duration};

#[derive(Clone, Deserialize)]
pub struct Settings {
    pub url: String,
    pub model: String,
    pub rerank_model: Option<String>,
    #[serde(default = "default_rerank_candidates")]
    pub rerank_candidates: usize,
    #[serde(default = "default_batch_size")]
    pub batch_size: usize,
    #[serde(default = "default_workers")]
    pub workers: usize,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}

impl Settings {
    pub fn profile(&self, dim: usize) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"passage-v1");
        let endpoint = if uses_ollama(&self.model) {
            self.url.trim_end_matches('/')
        } else {
            ""
        };
        for s in [self.model.as_str(), endpoint] {
            digest.update(s.len().to_le_bytes());
            digest.update(s.as_bytes());
        }
        digest.update(dim.to_le_bytes());
        crate::hex_digest(&digest.finalize())
    }
}

fn default_batch_size() -> usize {
    16
}

fn default_workers() -> usize {
    1
}

fn default_timeout() -> u64 {
    30
}

fn default_rerank_candidates() -> usize {
    20
}

pub fn uses_ollama(model: &str) -> bool {
    model != "none" && !model.starts_with("local:")
}

pub struct Ollama<'a> {
    settings: &'a Settings,
    http: ureq::Agent,
}

#[derive(Deserialize)]
struct Embeddings {
    embeddings: Vec<Vec<f32>>,
}

impl<'a> Ollama<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(settings.timeout_seconds.max(1))))
            .build()
            .into();
        Self { settings, http }
    }

    pub fn dimension(&self) -> io::Result<usize> {
        let vectors = self.embed(&["dimension probe"], false)?;
        Ok(vectors[0].len())
    }

    pub fn relevance(&self, model: &str, query: &str, document: &str) -> f64 {
        let url = format!("{}/api/generate", self.settings.url.trim_end_matches('/'));
        let excerpt: String = document.chars().take(400).collect();
        let prompt = format!(
            "Score how relevant the document is to the query. Output only a single decimal number between 0.0 and 1.0. Nothing else.\n\nQuery: {query}\n\nDocument: {excerpt}\n\nScore:"
        );
        let result = self
            .http
            .post(&url)
            .send_json(json!({"model": model, "prompt": prompt, "stream": false}))
            .and_then(|mut response| response.body_mut().read_json::<serde_json::Value>());
        match result {
            Ok(body) => body["response"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .filter_map(|token| token.parse::<f64>().ok())
                .find(|score| score.is_finite())
                .map_or(0., |score| score.clamp(0., 1.)),
            Err(error) => {
                eprintln!("memok: Ollama reranking failed: {error}");
                0.
            }
        }
    }

    pub fn embed_passages(&self, passages: &[&str]) -> io::Result<Vec<Vec<f32>>> {
        let batches: Vec<_> = passages
            .chunks(self.settings.batch_size.clamp(1, 256))
            .collect();
        if self.settings.workers <= 1 || !uses_ollama(&self.settings.model) {
            return batches
                .into_iter()
                .try_fold(Vec::new(), |mut vectors, batch| {
                    vectors.extend(self.embed_batch(batch)?);
                    Ok(vectors)
                });
        }
        let results = ordered_map(&batches, self.settings.workers, |batch| {
            self.embed_batch(batch)
        });
        results
            .into_iter()
            .try_fold(Vec::new(), |mut vectors, batch| {
                vectors.extend(batch?);
                Ok(vectors)
            })
    }

    fn embed_batch(&self, passages: &[&str]) -> io::Result<Vec<Vec<f32>>> {
        let texts: Vec<_> = passages
            .iter()
            .map(|text| if text.trim().is_empty() { " " } else { *text })
            .collect();
        if !uses_ollama(&self.settings.model) {
            return self.embed(&texts, false);
        }
        self.embed(&texts, false).or_else(|error| {
            if texts.len() == 1 {
                return Err(error);
            }
            texts
                .iter()
                .map(|text| {
                    self.embed(&[*text], false)
                        .map(|mut vectors| vectors.remove(0))
                })
                .collect()
        })
    }

    pub fn embed(&self, inputs: &[&str], query: bool) -> io::Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(vec![]);
        }

        let inputs: Vec<_> = inputs
            .iter()
            .map(|text| model_input(text, &self.settings.model, query))
            .collect();
        if !uses_ollama(&self.settings.model) {
            return validate(
                Embeddings {
                    embeddings: crate::local_model::embed(&self.settings.model, &inputs)?,
                },
                inputs.len(),
            );
        }
        let url = format!("{}/api/embed", self.settings.url.trim_end_matches('/'));
        let mut delay = Duration::from_secs(1);
        for attempt in 0..3 {
            let result = self
                .http
                .post(&url)
                .send_json(json!({"model":self.settings.model, "input":inputs}))
                .map_err(io::Error::other)
                .and_then(|mut response| {
                    response
                        .body_mut()
                        .read_json::<Embeddings>()
                        .map_err(io::Error::other)
                })
                .and_then(|response| validate(response, inputs.len()));
            match result {
                Ok(vectors) => return Ok(vectors),
                Err(error) if attempt == 2 => return Err(error),
                Err(_) => {
                    thread::sleep(delay);
                    delay *= 2;
                }
            }
        }
        unreachable!("three attempts")
    }
}

pub fn ordered_map<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let workers = workers.clamp(1, 32).min(items.len());
    if workers <= 1 {
        return items.iter().map(work).collect();
    }
    thread::scope(|scope| {
        let work = &work;
        let jobs: Vec<_> = items
            .chunks(items.len().div_ceil(workers))
            .map(|chunk| scope.spawn(move || chunk.iter().map(work).collect::<Vec<_>>()))
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().expect("Ollama worker panicked"))
            .collect()
    })
}

fn validate(response: Embeddings, count: usize) -> io::Result<Vec<Vec<f32>>> {
    let vectors = response.embeddings;
    let dimension = vectors.first().map_or(0, Vec::len);
    if vectors.len() != count
        || dimension == 0
        || vectors.iter().any(|vector| {
            vector.len() != dimension || vector.iter().any(|value| !value.is_finite())
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Model returned invalid embeddings",
        ));
    }
    Ok(vectors)
}

fn model_input(text: &str, model: &str, query: bool) -> String {
    let input: String = text.chars().take(2000).collect();
    if model == "local:e5-small" {
        return format!("{}: {input}", if query { "query" } else { "passage" });
    }
    match (model.split(':').next(), query) {
        (Some("nomic-embed-text-v2-moe"), true) => format!("search_query: {input}"),
        (Some("nomic-embed-text-v2-moe"), false) => format!("search_document: {input}"),
        (Some("qwen3-embedding"), true) => format!(
            "Instruct: Given a search query, retrieve relevant passages from personal Obsidian notes.\nQuery: {input}"
        ),
        _ => input,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_embedding_batches_run_concurrently_and_preserve_passage_order() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let settings = toml::from_str::<Settings>(&format!(
            "url = \"http://{}\"\nmodel = \"embedding\"\nbatch_size = 2\nworkers = 2\ntimeout_seconds = 5\n",
            server.server_addr()
        )).unwrap();
        let service = thread::spawn(move || {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let mut request = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.url(), "/api/embed");
                let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                let vectors = body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|input| vec![input.as_str().unwrap().parse::<f32>().unwrap()])
                    .collect::<Vec<_>>();
                requests.push((request, vectors));
            }
            requests.sort_by(|(_, left), (_, right)| right[0][0].total_cmp(&left[0][0]));
            let sizes: Vec<_> = requests.iter().map(|(_, vectors)| vectors.len()).collect();
            assert_eq!(sizes, [1, 2]);
            for (request, vectors) in requests {
                request
                    .respond(tiny_http::Response::from_string(
                        json!({"embeddings": vectors}).to_string(),
                    ))
                    .unwrap();
            }
        });
        assert_eq!(
            Ollama::new(&settings)
                .embed_passages(&["1", "2", "3"])
                .unwrap(),
            [vec![1.], vec![2.], vec![3.]]
        );
        service.join().unwrap();
    }

    #[test]
    fn applies_model_profiles_and_truncates_by_character() {
        assert_eq!(
            model_input("abc", "nomic-embed-text-v2-moe:latest", false),
            "search_document: abc"
        );
        assert!(model_input("abc", "qwen3-embedding:0.6b", true).ends_with("\nQuery: abc"));
        assert_eq!(
            model_input(&"界".repeat(2001), "other", false),
            "界".repeat(2000)
        );
    }

    #[test]
    fn rejects_missing_empty_and_inconsistent_vectors() {
        for embeddings in [
            vec![],
            vec![vec![]],
            vec![vec![1.], vec![1., 2.]],
            vec![vec![f32::NAN], vec![1.]],
        ] {
            assert!(validate(Embeddings { embeddings }, 2).is_err());
        }
        assert_eq!(
            validate(
                Embeddings {
                    embeddings: vec![vec![1.], vec![2.]]
                },
                2
            )
            .unwrap(),
            vec![vec![1.], vec![2.]]
        );
    }
}
