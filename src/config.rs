//! Environment + `.env` configuration, validated once at startup.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

/// A value that never prints itself (Debug/Display/Serialize all emit `***`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret<T>(pub T);

impl<T> Secret<T> {
    pub fn expose(&self) -> &T {
        &self.0
    }
}
impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}
impl<T> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}
impl<T> serde::Serialize for Secret<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("***")
    }
}
impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Secret<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(Secret)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Openai,
    Gemini,
    Anthropic,
    Compatible,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct ProviderConfig {
    pub name: String,
    pub kind: ProviderKind,
    #[serde(skip)]
    pub api_key: Secret<String>,
    #[serde(skip)]
    pub base_url: String,
    pub model: String,
    pub max_concurrency: u32,
    pub timeout_ms: u64,
    pub max_retries: u32,
    pub max_output_tokens: u32,
    pub max_input_tokens: u32,
    pub tokens_per_page: u32,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Multipliers {
    pub pdf: f64,
    pub ooxml: f64,
    pub xlsx: f64,
    pub text: f64,
    pub image: f64,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Always set unless `no_auth`.
    pub access_key: Option<Secret<String>>,
    /// No access key is checked: every caller is trusted.
    pub no_auth: bool,
    pub bind: String,
    pub data_dir: PathBuf,
    pub database_url: Secret<String>,
    pub encryption_key: Secret<[u8; 32]>,
    pub memory_budget: u64,
    pub queue_depth: usize,
    pub max_concurrent_jobs: usize,
    pub max_input_bytes: u64,
    pub max_result_bytes: u64,
    pub max_inline_text_bytes: usize,
    pub max_body_bytes: usize,
    pub max_pdf_pages: u32,
    pub max_decoded_pixels: u64,
    pub max_archive_ratio: u64,
    pub max_archive_bytes: u64,
    pub job_timeout: Duration,
    pub shutdown_grace: Duration,
    pub llm_per_request_concurrency: usize,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub default_provider: Option<String>,
    pub provider_upload_threshold: u64,
    pub cache_ttl: Duration,
    pub result_retention: Duration,
    pub history_retention: Duration,
    pub reject_log_per_sec: u32,
    pub log_level: String,
    pub log_format: String,
    pub multipliers: Multipliers,
    pub webhook_retry_base: Duration,
    /// The browser container's DevTools endpoint (`http://browser:9222`); rendering is off without it.
    pub browser_url: Option<String>,
    pub browser_concurrency: usize,
    /// Where crawled sites are kept (`s3://bucket/prefix/`, or an absolute local folder); `crawl` is off without it.
    pub crawl_store: Option<String>,
    /// Crawls running at once (each fetches at most 2 pages at a time).
    pub max_crawls: usize,
}

/// Variables the configuration is read from (the process environment in production).
pub type Vars = BTreeMap<String, String>;

fn var(vars: &Vars, name: &str) -> Option<String> {
    vars.get(&format!("DOC2MD_{name}")).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Settings were named `DOCVISION_*` before, and the access key `DOC2MD_TOKEN`. One that is still
/// set under its old name only would be ignored (a lost encryption key makes stored jobs
/// unreadable), so it stops startup.
fn reject_old_names(vars: &Vars) -> Result<(), String> {
    let old: Vec<String> = vars
        .iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .filter_map(|(k, _)| {
            let new = match k.strip_prefix("DOCVISION_") {
                Some("TOKEN") => "DOC2MD_ACCESS_KEY".into(),
                Some(name) => format!("DOC2MD_{name}"),
                None if k == "DOC2MD_TOKEN" => "DOC2MD_ACCESS_KEY".into(),
                None => return None,
            };
            (!vars.contains_key(&new)).then(|| format!("{k} to {new}"))
        })
        .collect();
    if old.is_empty() { Ok(()) } else { Err(format!("some settings have a new name; rename {}", old.join(", "))) }
}

/// The default SQLite file. One from before the rename (`docvision.sqlite`) is taken over.
fn sqlite_file(data_dir: &std::path::Path) -> Result<PathBuf, String> {
    let (old, new) = (data_dir.join("docvision.sqlite"), data_dir.join("doc2md.sqlite"));
    if !old.exists() {
        return Ok(new);
    }
    if new.exists() {
        return Err(format!(
            "both {} (the name before the rename) and {} exist; keep the one to use as doc2md.sqlite and move the other away",
            old.display(),
            new.display()
        ));
    }
    // The main file goes last, so an interrupted move is finished on the next start.
    for suffix in ["-wal", "-shm", ""] {
        let from = data_dir.join(format!("docvision.sqlite{suffix}"));
        if from.exists() {
            std::fs::rename(&from, data_dir.join(format!("doc2md.sqlite{suffix}")))
                .map_err(|e| format!("cannot rename {} to doc2md.sqlite{suffix}: {e}", from.display()))?;
        }
    }
    Ok(new)
}

/// `DOC2MD_CRAWL_STORE`: an `s3://` location, or a folder (relative paths are resolved from
/// the working directory). A folder is created now, so a bad one stops startup with a clear message.
fn crawl_store(vars: &Vars) -> Result<Option<String>, String> {
    let Some(v) = var(vars, "CRAWL_STORE") else { return Ok(None) };
    if v.starts_with("s3://") {
        return Ok(Some(v));
    }
    if v.contains("://") {
        return Err("DOC2MD_CRAWL_STORE must be an s3:// location or a folder".into());
    }
    let dir = std::env::current_dir().map_err(|e| format!("DOC2MD_CRAWL_STORE: {e}"))?.join(&v);
    std::fs::create_dir_all(&dir).map_err(|e| {
        format!("DOC2MD_CRAWL_STORE: cannot create {} ({e}); use a folder this process can write to, such as ./data/crawls", dir.display())
    })?;
    let dir = std::fs::canonicalize(&dir).map_err(|e| format!("DOC2MD_CRAWL_STORE: {e}"))?;
    Ok(Some(dir.display().to_string()))
}

/// `DOC2MD_ENCRYPTION_KEY`, which has no default: the error offers a new random key to copy.
fn encryption_key(vars: &Vars) -> Result<[u8; 32], String> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let given = var(vars, "ENCRYPTION_KEY");
    if let Some(key) = given.as_ref().and_then(|k| b64.decode(k).ok()).and_then(|b| b.try_into().ok()) {
        return Ok(key);
    }
    let mut new = [0u8; 32];
    getrandom::getrandom(&mut new).map_err(|e| format!("cannot create an encryption key: {e}"))?;
    Err(format!(
        "DOC2MD_ENCRYPTION_KEY {}. Here is a new random one to copy into your settings (keep it secret, and keep the same one from then on):\n\nDOC2MD_ENCRYPTION_KEY={}\n",
        if given.is_some() { "must be 32 bytes, base64-encoded" } else { "is required" },
        b64.encode(new)
    ))
}

pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().map_err(|_| format!("invalid duration `{s}`"))?;
    let secs = match unit.trim() {
        "ms" => n / 1000.0,
        "" | "s" => n,
        "m" => n * 60.0,
        "h" => n * 3600.0,
        "d" => n * 86400.0,
        _ => return Err(format!("invalid duration unit in `{s}`")),
    };
    Ok(Duration::from_secs_f64(secs))
}

pub fn parse_bytes(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().map_err(|_| format!("invalid size `{s}`"))?;
    let mul: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "kb" => 1e3,
        "kib" | "k" => 1024.0,
        "mb" => 1e6,
        "mib" | "m" => 1024.0 * 1024.0,
        "gb" => 1e9,
        "gib" | "g" => 1024.0 * 1024.0 * 1024.0,
        _ => return Err(format!("invalid size unit in `{s}`")),
    };
    Ok((n * mul) as u64)
}

fn get<T>(vars: &Vars, name: &str, default: T, parse: impl Fn(&str) -> Result<T, String>) -> Result<T, String> {
    match var(vars, name) {
        Some(v) => parse(&v).map_err(|e| format!("DOC2MD_{name}: {e}")),
        None => Ok(default),
    }
}

fn num<T: std::str::FromStr>(s: &str) -> Result<T, String> {
    s.parse().map_err(|_| format!("invalid number `{s}`"))
}

/// Memory limit of the container (cgroup v2/v1), falling back to physical memory.
pub fn memory_limit() -> u64 {
    let read = |p: &str| std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse::<u64>().ok());
    if let Some(v) = read("/sys/fs/cgroup/memory.max") {
        return v;
    }
    if let Some(v) = read("/sys/fs/cgroup/memory/memory.limit_in_bytes").filter(|v| *v < (1 << 60)) {
        return v;
    }
    if let Ok(m) = std::fs::read_to_string("/proc/meminfo")
        && let Some(kb) =
            m.lines().find(|l| l.starts_with("MemTotal:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok())
    {
        return kb * 1024;
    }
    1 << 30
}

/// The default LLM, from `DOC2MD_LLM_*` (same names as the request's `llm_*` options).
/// `DOC2MD_LLM_PROVIDER` defaults to `openai`; `openai` and `gemini` use their public
/// endpoints, any other name is an OpenAI-compatible API and needs `DOC2MD_LLM_BASE_URL`.
/// The LLM is configured once `DOC2MD_LLM_MODEL` has a value.
fn load_providers(vars: &Vars) -> Result<BTreeMap<String, ProviderConfig>, String> {
    let p = |f: &str| var(vars, &format!("LLM_{f}"));
    let mut out = BTreeMap::new();
    let Some(model) = p("MODEL") else { return Ok(out) };
    let name = p("PROVIDER").unwrap_or_else(|| "openai".into()).to_ascii_lowercase();
    let kind = match name.as_str() {
        "openai" => ProviderKind::Openai,
        "gemini" => ProviderKind::Gemini,
        "anthropic" => ProviderKind::Anthropic,
        _ => ProviderKind::Compatible,
    };
    let base_url = p("BASE_URL").unwrap_or_else(|| match kind {
        ProviderKind::Openai => "https://api.openai.com/v1".into(),
        ProviderKind::Gemini => "https://generativelanguage.googleapis.com/v1beta".into(),
        ProviderKind::Anthropic => "https://api.anthropic.com/v1".into(),
        ProviderKind::Compatible => String::new(),
    });
    if base_url.is_empty() {
        return Err(format!(
            "DOC2MD_LLM_BASE_URL is required for provider `{name}` (only openai, gemini and anthropic have a built-in endpoint)"
        ));
    }
    let n32 = |f: &str, d: u32| -> Result<u32, String> {
        p(f).map(|v| v.parse().map_err(|_| format!("DOC2MD_LLM_{f}: invalid number"))).unwrap_or(Ok(d))
    };
    out.insert(
        name.clone(),
        ProviderConfig {
            name,
            kind,
            api_key: Secret(p("API_KEY").unwrap_or_default()),
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            max_concurrency: n32("MAX_CONCURRENCY", 64)?.max(1),
            timeout_ms: 300_000,
            max_retries: n32("MAX_RETRIES", 3)?,
            max_output_tokens: n32("MAX_OUTPUT_TOKENS", 16384)?,
            max_input_tokens: 128_000,
            tokens_per_page: 800,
        },
    );
    Ok(out)
}

impl Config {
    /// Load `.env` (real env vars win) then validate everything.
    pub fn from_env() -> Result<Config, String> {
        let _ = dotenvy::dotenv();
        Self::from_current_env()
    }

    pub fn from_current_env() -> Result<Config, String> {
        Self::from_vars(&std::env::vars().collect())
    }

    pub fn from_vars(vars: &Vars) -> Result<Config, String> {
        reject_old_names(vars)?;
        let no_auth = get(vars, "NO_AUTH", false, |s| match s.to_ascii_lowercase().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!("must be true or false, not `{s}`")),
        })?;
        let access_key = var(vars, "ACCESS_KEY");
        if access_key.is_none() && !no_auth {
            return Err("DOC2MD_ACCESS_KEY is required (run scripts/setup-env.sh), or set DOC2MD_NO_AUTH=true on a private network".into());
        }
        if access_key.as_ref().is_some_and(|k| k.len() < 6) {
            return Err("DOC2MD_ACCESS_KEY must be at least 6 characters".into());
        }
        let data_dir = PathBuf::from(var(vars, "DATA_DIR").unwrap_or_else(|| "./data".into()));
        let database_url = match var(vars, "DATABASE_URL") {
            Some(url) => url,
            None => format!("sqlite://{}?mode=rwc", sqlite_file(&data_dir)?.display()),
        };
        let encryption_key = encryption_key(vars)?;
        let mem_default = memory_limit() * 6 / 10;
        let memory_budget = match var(vars, "MEMORY_BUDGET") {
            Some(v) if v.ends_with('%') => {
                let pct: f64 = num(v.trim_end_matches('%'))?;
                (memory_limit() as f64 * pct / 100.0) as u64
            }
            Some(v) => parse_bytes(&v).map_err(|e| format!("DOC2MD_MEMORY_BUDGET: {e}"))?,
            None => mem_default,
        };
        let max_input_bytes = get(vars, "MAX_INPUT_BYTES", 200 << 20, parse_bytes)?;
        let result_retention = get(vars, "RESULT_RETENTION", Duration::from_secs(86400), parse_duration)?;
        let providers = load_providers(vars)?;
        let default_provider = providers.keys().next().cloned();
        let cfg = Config {
            access_key: access_key.map(Secret),
            no_auth,
            bind: var(vars, "BIND").unwrap_or_else(|| "0.0.0.0:4242".into()),
            data_dir,
            database_url: Secret(database_url),
            encryption_key: Secret(encryption_key),
            memory_budget,
            queue_depth: get(vars, "QUEUE_DEPTH", 1024, num)?,
            max_concurrent_jobs: get(vars, "MAX_CONCURRENT_JOBS", 512, num)?,
            max_input_bytes,
            job_timeout: get(vars, "JOB_TIMEOUT", Duration::from_secs(900), parse_duration)?,
            providers,
            default_provider,
            result_retention,
            history_retention: get(vars, "HISTORY_RETENTION", Duration::from_secs(30 * 86400), parse_duration)?,
            log_level: var(vars, "LOG_LEVEL").unwrap_or_else(|| "info".into()),
            log_format: var(vars, "LOG_FORMAT").unwrap_or_else(|| "json".into()),
            // Fixed internal limits: sensible for every deployment, not configurable.
            max_result_bytes: max_input_bytes.max(100 << 20),
            max_inline_text_bytes: 4 << 20,
            max_body_bytes: 256 << 10,
            max_pdf_pages: 2000,
            max_decoded_pixels: 100_000_000,
            max_archive_ratio: 100,
            max_archive_bytes: 1 << 30,
            shutdown_grace: Duration::from_secs(30),
            llm_per_request_concurrency: 16,
            provider_upload_threshold: 8 << 20,
            cache_ttl: result_retention,
            reject_log_per_sec: 50,
            multipliers: Multipliers { pdf: 2.5, ooxml: 4.0, xlsx: 8.0, text: 3.0, image: 1.4 },
            webhook_retry_base: Duration::from_secs(30),
            browser_url: var(vars, "BROWSER_URL"),
            browser_concurrency: get(vars, "BROWSER_CONCURRENCY", 4, num)?,
            crawl_store: crawl_store(vars)?,
            max_crawls: get(vars, "MAX_CRAWLS", 2, num)?,
        };
        if cfg.browser_concurrency == 0 || cfg.max_crawls == 0 {
            return Err("DOC2MD_BROWSER_CONCURRENCY and DOC2MD_MAX_CRAWLS must be > 0".into());
        }
        if cfg.queue_depth == 0 || cfg.max_concurrent_jobs == 0 {
            return Err("DOC2MD_QUEUE_DEPTH and DOC2MD_MAX_CONCURRENT_JOBS must be > 0".into());
        }
        if cfg.memory_budget < (1 << 20) {
            return Err("DOC2MD_MEMORY_BUDGET must be at least 1 MiB".into());
        }
        Ok(cfg)
    }

    pub fn provider(&self, name: Option<&str>) -> Option<&ProviderConfig> {
        let name = name.map(|s| s.to_ascii_lowercase()).or_else(|| self.default_provider.clone())?;
        self.providers.get(&name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    #[test]
    fn parses_units() {
        assert_eq!(parse_duration("10ms").unwrap(), Duration::from_millis(10));
        assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86400));
        assert_eq!(parse_duration("30").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_bytes("4MiB").unwrap(), 4 << 20);
        assert_eq!(parse_bytes("8MB").unwrap(), 8_000_000);
        assert!(parse_bytes("8XB").is_err());
    }
    #[test]
    fn default_llm() {
        let mut v = Vars::new();
        v.insert("DOC2MD_ACCESS_KEY".into(), "0123456789abcdef0".into());
        v.insert("DOC2MD_ENCRYPTION_KEY".into(), KEY.into());
        v.insert("DOC2MD_LLM_API_KEY".into(), "k".into());
        assert!(Config::from_vars(&v).unwrap().providers.is_empty(), "no model -> no LLM");
        v.insert("DOC2MD_LLM_MODEL".into(), "m".into());
        let c = Config::from_vars(&v).unwrap();
        assert_eq!(c.default_provider.as_deref(), Some("openai"));
        assert_eq!(c.providers["openai"].base_url, "https://api.openai.com/v1");
        v.insert("DOC2MD_LLM_PROVIDER".into(), "ollama".into());
        assert!(Config::from_vars(&v).unwrap_err().contains("BASE_URL"));
        v.insert("DOC2MD_LLM_BASE_URL".into(), "http://x/v1".into());
        let c = Config::from_vars(&v).unwrap();
        assert_eq!(c.providers["ollama"].kind, ProviderKind::Compatible);
    }

    #[test]
    fn old_names() {
        let dir = std::env::temp_dir().join(format!("doc2md-config-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut v = Vars::new();
        v.insert("DOC2MD_ACCESS_KEY".into(), "0123456789abcdef0".into());
        v.insert("DOC2MD_ENCRYPTION_KEY".into(), KEY.into());
        v.insert("DOC2MD_DATA_DIR".into(), dir.to_str().unwrap().into());
        v.insert("DOCVISION_TOKEN".into(), "secret-old-value".into());
        assert!(Config::from_vars(&v).is_ok(), "set under both names");
        v.insert("DOCVISION_ENCRYPTION_KEY".into(), "secret-old-value".into());
        v.remove("DOC2MD_ENCRYPTION_KEY");
        let e = Config::from_vars(&v).unwrap_err();
        assert!(e.contains("DOCVISION_ENCRYPTION_KEY to DOC2MD_ENCRYPTION_KEY"), "{e}");
        assert!(!e.contains("DOCVISION_TOKEN") && !e.contains("secret-old"), "{e}");
        v.remove("DOCVISION_ENCRYPTION_KEY");
        v.insert("DOC2MD_ENCRYPTION_KEY".into(), KEY.into());
        // The access key had two earlier names.
        let key = v.remove("DOC2MD_ACCESS_KEY").unwrap();
        v.insert("DOC2MD_TOKEN".into(), "secret-old-value".into());
        let e = Config::from_vars(&v).unwrap_err();
        assert!(e.contains("DOC2MD_TOKEN to DOC2MD_ACCESS_KEY") && e.contains("DOCVISION_TOKEN to DOC2MD_ACCESS_KEY"), "{e}");
        v.insert("DOC2MD_ACCESS_KEY".into(), key);

        // The database from before the rename is taken over, with its write-ahead log.
        std::fs::write(dir.join("docvision.sqlite"), "db").unwrap();
        std::fs::write(dir.join("docvision.sqlite-wal"), "wal").unwrap();
        assert!(Config::from_vars(&v).unwrap().database_url.0.contains("doc2md.sqlite"));
        assert_eq!(std::fs::read(dir.join("doc2md.sqlite")).unwrap(), b"db");
        assert_eq!(std::fs::read(dir.join("doc2md.sqlite-wal")).unwrap(), b"wal");
        assert!(!dir.join("docvision.sqlite").exists() && !dir.join("docvision.sqlite-wal").exists());
        // Two databases: never guess.
        std::fs::write(dir.join("docvision.sqlite"), "other").unwrap();
        assert!(Config::from_vars(&v).unwrap_err().contains("both"));
        assert_eq!(std::fs::read(dir.join("doc2md.sqlite")).unwrap(), b"db");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_auth() {
        let mut v = Vars::new();
        v.insert("DOC2MD_ENCRYPTION_KEY".into(), KEY.into());
        for off in [None, Some("false"), Some("")] {
            off.map(|o| v.insert("DOC2MD_NO_AUTH".into(), o.into()));
            assert!(Config::from_vars(&v).unwrap_err().contains("DOC2MD_ACCESS_KEY is required"), "{off:?}");
        }
        v.insert("DOC2MD_NO_AUTH".into(), "yes please".into());
        assert!(Config::from_vars(&v).unwrap_err().contains("true or false"));
        v.insert("DOC2MD_NO_AUTH".into(), "true".into());
        let c = Config::from_vars(&v).unwrap();
        assert!(c.no_auth && c.access_key.is_none());
        v.insert("DOC2MD_ACCESS_KEY".into(), "abc".into());
        assert!(Config::from_vars(&v).unwrap_err().contains("at least 6"), "a short access key is still refused");
    }

    #[test]
    fn encryption_key_is_required() {
        let mut v = Vars::new();
        v.insert("DOC2MD_ACCESS_KEY".into(), "0123456789abcdef0".into());
        let suggested = |v: &Vars| {
            let e = Config::from_vars(v).unwrap_err();
            (e.lines().find_map(|l| l.strip_prefix("DOC2MD_ENCRYPTION_KEY=")).expect("a key to copy").to_string(), e)
        };
        let (key, e) = suggested(&v);
        assert!(e.contains("is required"), "{e}");
        assert_ne!(key, suggested(&v).0, "random every time");
        v.insert("DOC2MD_ENCRYPTION_KEY".into(), "too-short".into());
        let (_, e) = suggested(&v);
        assert!(e.contains("32 bytes") && !e.contains("too-short"), "{e}");
        // The suggested key works, and the access key plays no part in it.
        v.insert("DOC2MD_ENCRYPTION_KEY".into(), key);
        let a = Config::from_vars(&v).unwrap();
        v.insert("DOC2MD_ACCESS_KEY".into(), "another-access-key".into());
        assert_eq!(Config::from_vars(&v).unwrap().encryption_key.0, a.encryption_key.0);
    }

    #[test]
    fn crawl_store_folders() {
        let mut v = Vars::new();
        v.insert("DOC2MD_ACCESS_KEY".into(), "0123456789abcdef0".into());
        v.insert("DOC2MD_ENCRYPTION_KEY".into(), KEY.into());
        let rel = format!("target/crawl-store-test-{}", std::process::id());
        v.insert("DOC2MD_CRAWL_STORE".into(), rel.clone());
        let c = Config::from_vars(&v).unwrap();
        let dir = c.crawl_store.unwrap();
        assert!(dir.starts_with('/') && dir.ends_with(&rel) && std::path::Path::new(&dir).is_dir(), "{dir}");
        let _ = std::fs::remove_dir(&dir);
        v.insert("DOC2MD_CRAWL_STORE".into(), "/proc/no/such/place".into());
        assert!(Config::from_vars(&v).unwrap_err().contains("cannot create"));
        v.insert("DOC2MD_CRAWL_STORE".into(), "s3://bucket/crawls/".into());
        assert_eq!(Config::from_vars(&v).unwrap().crawl_store.as_deref(), Some("s3://bucket/crawls/"));
    }

    #[test]
    fn secret_redacts() {
        let s = Secret("hunter2".to_string());
        assert_eq!(format!("{s:?} {s}"), "*** ***");
        assert_eq!(serde_json::to_string(&s).unwrap(), "\"***\"");
    }
}
