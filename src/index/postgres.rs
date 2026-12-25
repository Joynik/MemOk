use crate::{
    index::{Hit, IndexedNote, Search, Settings, SyncReport, passages, sync_vaults},
    ollama,
    vault::Vaults,
};
use postgres::{Client, error::SqlState};

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    time::Duration,
};

const INDEX_LOCK: i64 = 0x4d454d4f4b;
const HAS_GRAPH: &str = "SELECT EXISTS (SELECT FROM information_schema.columns
    WHERE table_schema=$1 AND table_name='notes' AND column_name='graph')";
const SCHEMA: &str = "
    CREATE EXTENSION IF NOT EXISTS vector;
    CREATE SCHEMA IF NOT EXISTS {schema};
    CREATE TABLE IF NOT EXISTS {schema}.profile (
        singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
        model text NOT NULL,
        dimension integer NOT NULL CHECK (dimension > 0),
        language regconfig NOT NULL
    );
    ALTER TABLE {schema}.profile ADD COLUMN IF NOT EXISTS signature text;
    CREATE TABLE IF NOT EXISTS {schema}.notes (
        vault text NOT NULL,
        path text NOT NULL,
        body text NOT NULL,
        hash bytea NOT NULL,
        graph text,
        lexemes tsvector NOT NULL,
        indexed_at timestamptz NOT NULL DEFAULT now(),
        PRIMARY KEY (vault, path)
    );

    CREATE TABLE IF NOT EXISTS {schema}.passages (
        vault text NOT NULL,
        path text NOT NULL,
        position integer NOT NULL CHECK (position >= 0),
        body text NOT NULL,
        embedding vector NOT NULL,
        lexemes tsvector NOT NULL,
        PRIMARY KEY (vault, path, position),
        FOREIGN KEY (vault, path) REFERENCES {schema}.notes(vault, path) ON DELETE CASCADE
    );
    CREATE INDEX IF NOT EXISTS memok_notes_lexemes ON {schema}.notes USING gin (lexemes);
";

pub struct Store {
    client: Client,
    language: String,
    schema: String,
}

impl Store {
    pub fn connect(settings: &Settings) -> io::Result<Self> {
        let schema = &settings.postgres_schema;
        if !schema.starts_with("memok")
            || schema.len() > 63
            || !schema
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(io::Error::other("Invalid index.postgres_schema"));
        }
        let url = settings
            .postgres_url
            .as_deref()
            .ok_or_else(|| io::Error::other("Set index.postgres_url in config.toml"))?;
        let mut config: postgres::Config = url.parse().map_err(db)?;
        config.connect_timeout(Duration::from_secs(5));
        let mut client = config
            .connect(tokio_postgres_rustls::MakeRustlsConnect::with_webpki_roots())
            .map_err(db)?;
        client
            .batch_execute("SET statement_timeout = '45s'; SET lock_timeout = '5s';")
            .map_err(db)?;
        Ok(Self {
            client,
            language: settings.search_language.clone(),
            schema: schema.clone(),
        })
    }

    fn initialize(&mut self, settings: &ollama::Settings, dimension: i32) -> io::Result<()> {
        let model = &settings.model;
        let signature = settings.profile(dimension as usize);
        let mut tx = self.client.transaction().map_err(db)?;
        tx.batch_execute(&schema_sql(&self.schema, SCHEMA))
            .map_err(db)?;
        if !tx
            .query_one(HAS_GRAPH, &[&self.schema])
            .map_err(db)?
            .get::<_, bool>(0)
        {
            tx.batch_execute(&schema_sql(
                &self.schema,
                "ALTER TABLE {schema}.notes ADD COLUMN IF NOT EXISTS graph text",
            ))
            .map_err(db)?;
        }
        tx.execute(
            &schema_sql(&self.schema, "INSERT INTO {schema}.profile(model,dimension,language,signature) VALUES ($1,$2,$3::text::regconfig,$4)
                    ON CONFLICT (singleton) DO NOTHING"),
            &[model, &dimension, &self.language,&signature],
        )
        .map_err(db)?;
        let profile = tx
            .query_one(
                &schema_sql(
                    &self.schema,
                    "SELECT model, dimension,signature, language = $1::text::regconfig FROM {schema}.profile",
                ),
                &[&self.language],
            )
            .map_err(db)?;
        check_profile(&profile, settings, dimension)?;
        if !profile.get::<_, bool>(3) {
            tx.execute(&schema_sql(&self.schema, "UPDATE {schema}.notes SET lexemes = setweight(to_tsvector($1::text::regconfig,body),'A')
                || setweight(to_tsvector('simple',body),'B')"), &[&self.language]).map_err(db)?;
            tx.execute(&schema_sql(&self.schema, "UPDATE {schema}.passages SET lexemes = setweight(to_tsvector($1::text::regconfig,body),'A')
                || setweight(to_tsvector('simple',body),'B')"), &[&self.language]).map_err(db)?;
            tx.execute(
                &schema_sql(
                    &self.schema,
                    "UPDATE {schema}.profile SET language = $1::text::regconfig",
                ),
                &[&self.language],
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)
    }

    pub fn sync(
        &mut self,
        vaults: &Vaults,
        settings: &ollama::Settings,
        force: bool,
        dimension: usize,
        journal: &mut super::Journal,
    ) -> io::Result<SyncReport> {
        let locked: bool = self
            .client
            .query_one("SELECT pg_try_advisory_lock($1)", &[&INDEX_LOCK])
            .map_err(db)?
            .get(0);
        if !locked {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "PostgreSQL index already running",
            ));
        }
        let result = self.sync_locked(vaults, settings, force, dimension, journal);
        let unlock = self
            .client
            .execute("SELECT pg_advisory_unlock($1)", &[&INDEX_LOCK])
            .map_err(db);
        result.and_then(|count| unlock.map(|_| count))
    }

    fn sync_locked(
        &mut self,
        vaults: &Vaults,
        settings: &ollama::Settings,
        force: bool,
        dimension: usize,
        journal: &mut super::Journal,
    ) -> io::Result<SyncReport> {
        let mut encoder = super::encoder::Encoder::new(settings, dimension, force);
        let dimension = i32::try_from(dimension).map_err(io::Error::other)?;
        self.initialize(settings, dimension)?;
        Ok(sync_vaults(vaults, |root, vault, changed| {
            let mut existing: BTreeMap<String, (Vec<u8>, bool)> = self
                .client
                .query(
                    &schema_sql(
                        &self.schema,
                        "SELECT path, hash, graph IS NULL FROM {schema}.notes WHERE vault = $1",
                    ),
                    &[&vault],
                )
                .map_err(db)?
                .into_iter()
                .map(|row| (row.get(0), (row.get(1), row.get(2))))
                .collect();
            let previously_indexed = !existing.is_empty();
            let hashes = super::journal::scan(
                vaults,
                root,
                previously_indexed,
                force,
                |path, body, hash| {
                    let previous = existing.remove(path);
                    if !force
                        && previous
                            .as_ref()
                            .is_some_and(|(h, missing)| !missing && h.as_slice() == hash)
                    {
                        return Ok(());
                    }
                    let body = body.load()?;
                    let body = body.as_str();
                    let hash = hash.as_slice();
                    let graph = || {
                        serde_json::to_string(&crate::index::GraphNote::from(body))
                            .map_err(io::Error::other)
                    };
                    if let Some((previous, missing_graph)) = previous
                        && previous.as_slice() == hash
                        && !force
                    {
                        if missing_graph {
                            self.client
                            .execute(
                                &schema_sql(
                                    &self.schema,
                                    "UPDATE {schema}.notes SET graph=$3 WHERE vault=$1 AND path=$2",
                                ),
                                &[&vault, &path, &graph()?],
                            )
                            .map_err(db)?;
                        }
                        return Ok(());
                    }
                    let parts = passages(body);
                    let mut tx = self.client.transaction().map_err(db)?;
                    tx.execute(
                    &schema_sql(
                        &self.schema,
                        "INSERT INTO {schema}.notes(vault,path,body,hash,graph,lexemes)
                    VALUES ($1,$2,$3,$4,$6,setweight(to_tsvector($5::text::regconfig,$3),'A') ||
                        setweight(to_tsvector('simple',$3),'B'))
                    ON CONFLICT (vault,path) DO UPDATE SET body = excluded.body,
                        hash = excluded.hash, graph = excluded.graph, lexemes = excluded.lexemes, indexed_at = now()",
                    ),
                    &[&vault, &path, &body, &hash, &self.language, &graph()?],
                )
                .map_err(db)?;
                    tx.execute(
                        &schema_sql(
                            &self.schema,
                            "DELETE FROM {schema}.passages WHERE vault=$1 AND path=$2",
                        ),
                        &[&vault, &path],
                    )
                    .map_err(db)?;
                    let statement = tx.prepare(&schema_sql(&self.schema, "INSERT INTO {schema}.passages(vault,path,position,body,embedding,lexemes)
                    VALUES ($1,$2,$3,$4,$5::text::vector,setweight(to_tsvector($6::text::regconfig,$4),'A')
                        || setweight(to_tsvector('simple',$4),'B'))")).map_err(db)?;
                    for (start, batch) in parts.chunks(super::PASSAGE_BATCH).enumerate() {
                        let vectors = encoder.encode(batch)?;
                        if vectors
                            .iter()
                            .any(|vector| vector.len() != dimension as usize)
                        {
                            return Err(io::Error::other(
                                "Ollama changed vector dimension during indexing",
                            ));
                        }
                        for (offset, (part, vector)) in batch.iter().zip(&vectors).enumerate() {
                            let position = start * super::PASSAGE_BATCH + offset;
                            let position = i32::try_from(position).map_err(io::Error::other)?;
                            tx.execute(
                                &statement,
                                &[
                                    &vault,
                                    &path,
                                    &position,
                                    part,
                                    &vector_literal(vector),
                                    &self.language,
                                ],
                            )
                            .map_err(db)?;
                        }
                    }
                    tx.commit().map_err(db)?;
                    *changed += 1;
                    Ok(())
                },
            )?;
            if !existing.is_empty() {
                let removed: Vec<_> = existing.into_keys().collect();
                self.client
                    .execute(
                        &schema_sql(
                            &self.schema,
                            "DELETE FROM {schema}.notes WHERE vault=$1 AND path = ANY($2)",
                        ),
                        &[&vault, &removed],
                    )
                    .map_err(db)?;
            }
            journal.save(root, hashes)
        }))
    }

    pub fn drop_schema(&mut self) -> io::Result<()> {
        if !self.exists()? {
            return Ok(());
        }
        // RESTRICT protects external dependents. A nonempty schema also
        // aborts the transaction, rolling back the individual table drops.
        let mut tx = self.client.transaction().map_err(db)?;
        tx.batch_execute(&schema_sql(
            &self.schema,
            "DROP TABLE {schema}.passages, {schema}.notes, {schema}.profile RESTRICT;
             DROP SCHEMA {schema} RESTRICT",
        ))
        .map_err(db)?;
        tx.commit().map_err(db)
    }

    pub fn exists(&mut self) -> io::Result<bool> {
        self.client
            .query_one(
                "SELECT to_regnamespace($1::text) IS NOT NULL",
                &[&self.schema],
            )
            .map(|row| row.get(0))
            .map_err(db)
    }

    pub fn verify_saved(&mut self, settings: &ollama::Settings) -> io::Result<()> {
        let row = self
            .client
            .query_one(
                &schema_sql(
                    &self.schema,
                    "SELECT model, dimension,to_jsonb(p)->>'signature' FROM {schema}.profile p",
                ),
                &[],
            )
            .map_err(db)?;
        check_profile(&row, settings, row.get(1))
    }

    pub fn note_count(&mut self) -> io::Result<usize> {
        let sql = schema_sql(&self.schema, "SELECT count(*) FROM {schema}.notes");
        let row = self.client.query_one(&sql, &[]).map_err(db)?;
        usize::try_from(row.get::<_, i64>(0)).map_err(io::Error::other)
    }

    pub fn prune(&mut self, paths: &BTreeMap<String, BTreeSet<String>>) -> io::Result<usize> {
        if !self.exists()? {
            return Ok(0);
        }
        let sql = schema_sql(
            &self.schema,
            "DELETE FROM {schema}.notes WHERE vault = $1 AND path <> ALL($2)",
        );
        let mut tx = self.client.transaction().map_err(db)?;
        let mut count = 0;
        for (vault, existing) in paths {
            let existing: Vec<_> = existing.iter().collect();
            count += tx.execute(&sql, &[vault, &existing]).map_err(db)?;
        }
        tx.commit().map_err(db)?;
        usize::try_from(count).map_err(io::Error::other)
    }

    pub fn versions(&mut self) -> io::Result<(String, Option<String>, i64)> {
        let row = self
            .client
            .query_one(
                "SELECT current_setting('server_version'),
             (SELECT extversion FROM pg_extension WHERE extname='vector'),
             pg_database_size(current_database())",
                &[],
            )
            .map_err(db)?;
        Ok((row.get(0), row.get(1), row.get(2)))
    }

    pub fn inventory(&mut self) -> io::Result<Vec<IndexedNote>> {
        let sql = schema_sql(
            &self.schema,
            "SELECT vault,path,to_char(indexed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM {schema}.notes",
        );
        match self.client.query(&sql, &[]) {
            Ok(rows) => Ok(rows
                .into_iter()
                .map(|row| IndexedNote {
                    vault: row.get(0),
                    path: row.get(1),
                    indexed_at: row.get(2),
                })
                .collect()),
            Err(error) if missing_relation(&error) => Ok(vec![]),
            Err(error) => Err(db(error)),
        }
    }

    pub fn graph_notes(&mut self) -> io::Result<crate::index::GraphNotes> {
        let has_graph: bool = self
            .client
            .query_one(HAS_GRAPH, &[&self.schema])
            .map_err(db)?
            .get(0);
        let sql = schema_sql(
            &self.schema,
            if has_graph {
                "SELECT vault,path,graph,CASE WHEN graph IS NULL THEN body END FROM {schema}.notes"
            } else {
                "SELECT vault,path,NULL::text,body FROM {schema}.notes"
            },
        );
        use postgres::fallible_iterator::FallibleIterator;
        match self.client.query_raw(&sql, std::iter::empty::<&str>()) {
            Ok(mut rows) => {
                let mut notes = BTreeMap::new();
                while let Some(row) = rows.next().map_err(db)? {
                    let graph = match row.get::<_, Option<&str>>(2) {
                        Some(data) => serde_json::from_str(data).map_err(io::Error::other)?,
                        None => crate::index::GraphNote::from(row.get::<_, &str>(3)),
                    };
                    notes.insert((row.get(0), row.get(1)), graph);
                }
                Ok(notes)
            }
            Err(error) if missing_relation(&error) => Ok(BTreeMap::new()),
            Err(error) => Err(db(error)),
        }
    }

    pub fn search_hits(
        &mut self,
        settings: &ollama::Settings,
        search: &Search<'_>,
    ) -> io::Result<Vec<Hit>> {
        let profile = match self.client.query_opt(
            &schema_sql(
                &self.schema,
                "SELECT model, dimension,to_jsonb(p)->>'signature' FROM {schema}.profile p",
            ),
            &[],
        ) {
            Ok(Some(profile)) => profile,
            Ok(None) => return Ok(vec![]),
            Err(error) if missing_relation(&error) => {
                return Ok(vec![]);
            }
            Err(error) => return Err(db(error)),
        };
        let limit = search.limit as i64;
        let rows = if search.mode == "keyword" {
            self.client.query(&schema_sql(&self.schema, "
                WITH terms AS (SELECT plainto_tsquery(language,$1) || plainto_tsquery('simple',$1) AS q FROM {schema}.profile)
                SELECT path, body, 0::integer, ts_rank(lexemes,q)::float8 AS score, vault
                FROM {schema}.notes CROSS JOIN terms
                WHERE vault = ANY($2) AND lexemes @@ q AND ts_rank(lexemes,q)::float8 >= $3
                ORDER BY score DESC, path, vault LIMIT $4"),
                &[&search.query,&search.roots,&search.minimum,&limit]).map_err(db)?
        } else {
            let embedding = ollama::Ollama::new(settings).embed(&[search.query], true)?;
            let dimension = i32::try_from(embedding[0].len()).map_err(io::Error::other)?;
            check_profile(&profile, settings, dimension)?;
            self.client.query(&schema_sql(&self.schema, "
                WITH terms AS (SELECT plainto_tsquery(language,$1) || plainto_tsquery('simple',$1) AS q FROM {schema}.profile),
                scored AS (
                    SELECT p.vault,p.path,p.position,
                        CASE WHEN $2 THEN 0.7 * (1 - (embedding <=> $3::text::vector)) + 0.3 * ts_rank(lexemes,q)
                             ELSE 1 - (embedding <=> $3::text::vector) END AS score
                    FROM {schema}.passages p CROSS JOIN terms WHERE p.vault = ANY($4)
                ), best AS (
                    SELECT DISTINCT ON (vault,path) vault,path,position,score
                    FROM scored WHERE score >= $5 AND score <= 2
                    ORDER BY vault,path,score DESC,position
                )
                SELECT best.path,n.body,best.position,best.score,best.vault FROM best
                JOIN {schema}.notes n USING (vault,path)
                ORDER BY best.score DESC,best.path,best.vault LIMIT $6"),
                &[&search.query,&(search.mode=="hybrid"),&vector_literal(&embedding[0]),
                    &search.roots,&search.minimum,&limit]).map_err(db)?
        };
        let mut hits = Vec::new();
        for row in rows {
            let text: &str = row.get(1);
            let position: i32 = row.get(2);
            if let Some(preview) = search.preview(text, position as usize) {
                hits.push(Hit {
                    vault: row.get(4),
                    path: row.get(0),
                    preview,
                    score: row.get(3),
                });
            }
        }
        Ok(hits)
    }
}

fn schema_sql(schema: &str, sql: &str) -> String {
    sql.replace("{schema}", schema)
}

fn vector_literal(vector: &[f32]) -> String {
    let values = vector
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!("[{values}]")
}

fn check_profile(
    profile: &postgres::Row,
    settings: &ollama::Settings,
    dimension: i32,
) -> io::Result<()> {
    let model = settings.model.as_str();
    if ollama::uses_ollama(model)
        && profile.get::<_, Option<String>>(2).as_deref()
            != Some(&settings.profile(dimension as usize))
    {
        return Err(io::Error::other(
            "PostgreSQL embedding origin changed. Run Safe Rebuild.",
        ));
    }
    if profile.get::<_, String>(0) != model || profile.get::<_, i32>(1) != dimension {
        return Err(io::Error::other(
            "PostgreSQL index embedding model or dimension differs from the configured model",
        ));
    }
    Ok(())
}

fn missing_relation(error: &postgres::Error) -> bool {
    matches!(
        error.code(),
        Some(&SqlState::UNDEFINED_TABLE | &SqlState::INVALID_SCHEMA_NAME)
    )
}

fn db(error: postgres::Error) -> io::Error {
    if let Some(error) = error.as_db_error() {
        return io::Error::other(error.message().to_owned());
    }
    io::Error::other(error)
}

#[test]
#[ignore = "requires a disposable PostgreSQL database"]
fn cleanup_preserves_unrelated_objects_and_external_dependencies() {
    let dsn = std::env::var("MEMOK_TEST_POSTGRES_URL").unwrap();
    let schema = format!("memok_{}", uuid::Uuid::new_v4().simple());
    let mut store = Store {
        client: Client::connect(&dsn, postgres::NoTls).unwrap(),
        language: "simple".into(),
        schema: schema.clone(),
    };
    store
        .client
        .batch_execute(&format!(
            "CREATE SCHEMA {schema};
        CREATE TABLE {schema}.profile(model text);
        CREATE TABLE {schema}.notes(body text);
        CREATE TABLE {schema}.passages(body text);
        CREATE TABLE {schema}.extra(id int)"
        ))
        .unwrap();
    assert!(store.drop_schema().is_err());
    assert_eq!(store.note_count().unwrap(), 0);
    store
        .client
        .batch_execute(&format!(
            "DROP TABLE {schema}.extra; CREATE TEMP VIEW dependent AS SELECT * FROM {schema}.notes"
        ))
        .unwrap();
    assert!(store.drop_schema().is_err());
    store
        .client
        .batch_execute("SELECT * FROM dependent; DROP VIEW dependent")
        .unwrap();
    store.drop_schema().unwrap();
    assert!(!store.exists().unwrap());
}
