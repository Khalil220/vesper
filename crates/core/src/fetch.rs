
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, RETRY_AFTER};
use tokio::time::sleep;

#[async_trait]
pub trait Fetcher: Send + Sync {
    async fn get(&self, url: &str) -> Result<String>;

    async fn post(&self, _url: &str, _form_body: &str) -> Result<String> {
        bail!("POST is not supported by this fetch tier")
    }
}

#[derive(Debug, Clone)]
pub struct NotFound {
    pub url: String,
    pub status: u16,
}

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} returned HTTP {} (not found)", self.url, self.status)
    }
}

impl std::error::Error for NotFound {}

pub fn is_not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.is::<NotFound>())
}

fn status_error(method: &str, url: &str, status: impl std::fmt::Display, body: &str) -> anyhow::Error {
    if body.contains("challenges.cloudflare.com") {
        anyhow!(
            "{method} {url} was stopped by a Cloudflare browser check, which Vesper can't pass. \
             It may clear up on its own; if it doesn't, try another site that has the novel."
        )
    } else {
        anyhow!("{method} {url} returned HTTP {status}")
    }
}

pub(crate) const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct FetchConfig {
    pub base_delay: Duration,
    pub max_delay: Duration,
    pub max_retries: u32,
}

impl FetchConfig {
    pub fn new(base_delay: Duration) -> Self {
        let max_delay = std::cmp::max(base_delay.saturating_mul(16), Duration::from_secs(30));
        Self {
            base_delay,
            max_delay,
            max_retries: 4,
        }
    }
}

pub struct ReqwestFetcher {
    client: reqwest::Client,
    config: FetchConfig,
    host_delay: Mutex<HashMap<String, Duration>>,
}

impl ReqwestFetcher {
    pub fn new(base_delay: Duration) -> Result<Self> {
        Self::with_config(FetchConfig::new(base_delay))
    }

    pub fn with_config(config: FetchConfig) -> Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(DEFAULT_UA)
            .default_headers(browser_headers())
            .timeout(Duration::from_secs(30))
            .build()
            .context("building HTTP client")?;
        Ok(Self {
            client,
            config,
            host_delay: Mutex::new(HashMap::new()),
        })
    }

    fn current_delay(&self, host: &str) -> Duration {
        let map = self.host_delay.lock().expect("host_delay poisoned");
        map.get(host).copied().unwrap_or(self.config.base_delay)
    }

    fn bump_delay(&self, host: &str) {
        let mut map = self.host_delay.lock().expect("host_delay poisoned");
        let cur = map.get(host).copied().unwrap_or(self.config.base_delay);
        let next = std::cmp::min(self.config.max_delay, cur.saturating_mul(2));
        map.insert(host.to_string(), next);
    }

    fn relax_delay(&self, host: &str) {
        let mut map = self.host_delay.lock().expect("host_delay poisoned");
        let cur = map.get(host).copied().unwrap_or(self.config.base_delay);
        if cur > self.config.base_delay {
            let relaxed = std::cmp::max(self.config.base_delay, cur.mul_f64(0.85));
            map.insert(host.to_string(), relaxed);
        }
    }
}

#[async_trait]
impl Fetcher for ReqwestFetcher {
    async fn get(&self, url: &str) -> Result<String> {
        let host = host_of(url).unwrap_or_default();
        let mut attempt = 0u32;

        loop {
            let spacing = self.current_delay(&host);
            sleep(spacing + jitter(spacing)).await;

            match self.client.get(url).send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        self.relax_delay(&host);
                        return resp
                            .text()
                            .await
                            .with_context(|| format!("reading body of {url}"));
                    }
                    if is_retryable_status(status.as_u16()) && attempt < self.config.max_retries {
                        let wait = resp
                            .headers()
                            .get(RETRY_AFTER)
                            .and_then(|v| v.to_str().ok())
                            .and_then(parse_retry_after)
                            .unwrap_or_else(|| {
                                backoff_delay(self.config.base_delay, attempt, self.config.max_delay)
                            });
                        self.bump_delay(&host);
                        attempt += 1;
                        eprintln!(
                            "  (throttled HTTP {} on {url}; backing off {:.1}s, retry {}/{})",
                            status.as_u16(),
                            wait.as_secs_f64(),
                            attempt,
                            self.config.max_retries
                        );
                        sleep(wait).await;
                        continue;
                    }
                    let code = status.as_u16();
                    if code == 404 || code == 410 {
                        return Err(anyhow!(NotFound { url: url.to_string(), status: code }));
                    }
                    let body = resp.text().await.unwrap_or_default();
                    return Err(status_error("GET", url, status, &body));
                }
                Err(e) => {
                    let transient = e.is_timeout() || e.is_connect() || e.is_request();
                    if transient && attempt < self.config.max_retries {
                        let wait =
                            backoff_delay(self.config.base_delay, attempt, self.config.max_delay);
                        attempt += 1;
                        eprintln!(
                            "  (network error on {url}: {e}; retry {}/{} in {:.1}s)",
                            attempt,
                            self.config.max_retries,
                            wait.as_secs_f64()
                        );
                        sleep(wait).await;
                        continue;
                    }
                    return Err(anyhow!(e).context(format!("GET {url}")));
                }
            }
        }
    }
}

pub struct CurlFetcher {
    config: FetchConfig,
}

impl CurlFetcher {
    pub fn new(base_delay: Duration) -> Self {
        Self {
            config: FetchConfig::new(base_delay),
        }
    }
}

async fn run_curl(mut cmd: tokio::process::Command) -> Result<std::process::Output> {
    cmd.output().await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!(
                "`curl` was not found on PATH. It is required by the freewebnovel, \
                 royalroad and scribblehub sources (macOS and Windows 10+ ship it; on Linux \
                 install it, e.g. `sudo apt install curl` or `sudo dnf install curl`)."
            )
        } else {
            anyhow::Error::new(e).context("running curl")
        }
    })
}

#[async_trait]
impl Fetcher for CurlFetcher {
    async fn get(&self, url: &str) -> Result<String> {
        let mut attempt = 0u32;
        loop {
            sleep(self.config.base_delay + jitter(self.config.base_delay)).await;

            let mut cmd = tokio::process::Command::new("curl");
            cmd.args([
                "-sS",
                "--compressed",
                "--http1.1",
                "--max-time",
                "30",
                "-A",
                DEFAULT_UA,
                "-H",
                "Accept: text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
                "-H",
                "Accept-Language: en-US,en;q=0.9",
                "-H",
                "Upgrade-Insecure-Requests: 1",
                "-H",
                "Sec-Fetch-Dest: document",
                "-H",
                "Sec-Fetch-Mode: navigate",
                "-H",
                "Sec-Fetch-Site: none",
                "-H",
                "Sec-Fetch-User: ?1",
                "-H",
                "sec-ch-ua: \"Chromium\";v=\"126\", \"Google Chrome\";v=\"126\", \"Not.A/Brand\";v=\"24\"",
                "-H",
                "sec-ch-ua-mobile: ?0",
                "-H",
                "sec-ch-ua-platform: \"Windows\"",
                "-w",
                "\n%{http_code}",
            ])
            .arg("-H")
            .arg(format!(
                "Referer: {}",
                host_of(url).map(|h| format!("https://{h}/")).unwrap_or_default()
            ))
            .arg(url);
            let out = run_curl(cmd).await?;

            let stdout = String::from_utf8_lossy(&out.stdout);
            let (body, status) = stdout.rsplit_once('\n').unwrap_or((stdout.as_ref(), ""));
            let code: u16 = status.trim().parse().unwrap_or(0);

            if code / 100 == 2 {
                return Ok(body.to_string());
            }

            let retryable = code == 0 || is_retryable_status(code);
            if retryable && attempt < self.config.max_retries {
                let wait = backoff_delay(self.config.base_delay, attempt, self.config.max_delay);
                attempt += 1;
                let what = if code == 0 {
                    format!("error: {}", String::from_utf8_lossy(&out.stderr).trim())
                } else {
                    format!("HTTP {code}")
                };
                eprintln!(
                    "  (curl {what} on {url}; retry {}/{} in {:.1}s)",
                    attempt,
                    self.config.max_retries,
                    wait.as_secs_f64()
                );
                sleep(wait).await;
                continue;
            }

            if code == 0 {
                bail!(
                    "curl failed for {url}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            if code == 404 || code == 410 {
                return Err(anyhow!(NotFound { url: url.to_string(), status: code }));
            }
            return Err(status_error("GET", url, code, body));
        }
    }

    async fn post(&self, url: &str, form_body: &str) -> Result<String> {
        let referer = host_of(url)
            .map(|h| format!("https://{h}/"))
            .unwrap_or_default();
        let mut attempt = 0u32;
        loop {
            sleep(self.config.base_delay + jitter(self.config.base_delay)).await;

            let mut cmd = tokio::process::Command::new("curl");
            cmd.args([
                "-sS",
                "--compressed",
                "--http1.1",
                "--max-time",
                "30",
                "-A",
                DEFAULT_UA,
                "-H",
                "Accept: */*",
                "-H",
                "Accept-Language: en-US,en;q=0.9",
                "-H",
                "Content-Type: application/x-www-form-urlencoded; charset=UTF-8",
                "-H",
                "X-Requested-With: XMLHttpRequest",
                "-H",
                "Sec-Fetch-Dest: empty",
                "-H",
                "Sec-Fetch-Mode: cors",
                "-H",
                "Sec-Fetch-Site: same-origin",
                "-H",
                "sec-ch-ua: \"Chromium\";v=\"126\", \"Google Chrome\";v=\"126\", \"Not.A/Brand\";v=\"24\"",
                "-H",
                "sec-ch-ua-mobile: ?0",
                "-H",
                "sec-ch-ua-platform: \"Windows\"",
            ])
            .arg("-H")
            .arg(format!("Referer: {referer}"))
            .arg("--data")
            .arg(form_body)
            .args(["-X", "POST", "-w", "\n%{http_code}", url]);
            let out = run_curl(cmd).await?;

            let stdout = String::from_utf8_lossy(&out.stdout);
            let (body, status) = stdout.rsplit_once('\n').unwrap_or((stdout.as_ref(), ""));
            let code: u16 = status.trim().parse().unwrap_or(0);

            if code / 100 == 2 {
                return Ok(body.to_string());
            }
            let retryable = code == 0 || is_retryable_status(code);
            if retryable && attempt < self.config.max_retries {
                let wait = backoff_delay(self.config.base_delay, attempt, self.config.max_delay);
                attempt += 1;
                sleep(wait).await;
                continue;
            }
            if code == 0 {
                bail!(
                    "curl POST failed for {url}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            return Err(status_error("POST", url, code, body));
        }
    }
}

fn browser_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
        ),
    );
    h.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));
    h.insert("Upgrade-Insecure-Requests", HeaderValue::from_static("1"));
    h.insert("Sec-Fetch-Dest", HeaderValue::from_static("document"));
    h.insert("Sec-Fetch-Mode", HeaderValue::from_static("navigate"));
    h.insert("Sec-Fetch-Site", HeaderValue::from_static("none"));
    h.insert("Sec-Fetch-User", HeaderValue::from_static("?1"));
    h.insert(
        "sec-ch-ua",
        HeaderValue::from_static("\"Chromium\";v=\"126\", \"Google Chrome\";v=\"126\", \"Not.A/Brand\";v=\"24\""),
    );
    h.insert("sec-ch-ua-mobile", HeaderValue::from_static("?0"));
    h.insert("sec-ch-ua-platform", HeaderValue::from_static("\"Windows\""));
    h
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(str::to_string)
}

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 429 | 500 | 502 | 503 | 504)
}

fn backoff_delay(base: Duration, attempt: u32, max: Duration) -> Duration {
    let shift = (attempt + 1).min(16);
    let factor = 1u32 << shift;
    std::cmp::min(max, base.saturating_mul(factor))
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

fn jitter(base: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let frac = (nanos % 1000) as f64 / 1000.0;
    base.mul_f64(0.4 * frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_host() {
        assert_eq!(
            host_of("https://chikari.moe/novels/x").as_deref(),
            Some("chikari.moe")
        );
        assert_eq!(host_of("not a url"), None);
    }

    #[test]
    fn detects_not_found_through_context() {
        let bare: anyhow::Error = anyhow!(NotFound { url: "https://x/c/190".into(), status: 404 });
        assert!(is_not_found(&bare));
        let wrapped = bare.context("fetching chapter 190");
        assert!(is_not_found(&wrapped));
        assert!(!is_not_found(&anyhow!("GET x returned HTTP 503")));
    }

    fn serve(responses: usize, status: &'static str, body: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}/page", listener.local_addr().expect("local address"));
        std::thread::spawn(move || {
            for stream in listener.incoming().take(responses) {
                let mut stream = stream.expect("accept");
                let mut buf = [0u8; 8192];
                let mut request = Vec::new();
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf).expect("read") {
                        0 => break,
                        n => request.extend_from_slice(&buf[..n]),
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .expect("write");
            }
        });
        url
    }

    async fn errors_from_every_tier(status: &'static str, body: &'static str) -> [String; 3] {
        let url = serve(3, status, body);
        let curl = CurlFetcher::new(Duration::ZERO);
        let reqwest = ReqwestFetcher::new(Duration::ZERO).expect("client");
        [
            reqwest.get(&url).await.expect_err("reqwest get").to_string(),
            curl.get(&url).await.expect_err("curl get").to_string(),
            curl.post(&url, "").await.expect_err("curl post").to_string(),
        ]
    }

    #[tokio::test]
    async fn a_cloudflare_check_is_named_in_the_error() {
        let page = "<title>Just a moment...</title>\n<script src=\"https://challenges.cloudflare.com/x\"></script>\n";
        for msg in errors_from_every_tier("403 Forbidden", page).await {
            assert!(msg.contains("Cloudflare browser check"), "{msg}");
        }
    }

    #[tokio::test]
    async fn an_ordinary_refusal_keeps_its_status() {
        for msg in errors_from_every_tier("403 Forbidden", "no").await {
            assert!(msg.contains("returned HTTP 403"), "{msg}");
            assert!(!msg.contains("Cloudflare"), "{msg}");
        }
    }

    #[tokio::test]
    async fn missing_curl_binary_gives_actionable_error() {
        let cmd = tokio::process::Command::new("vesper-no-such-binary-zzq");
        let err = run_curl(cmd).await.expect_err("spawning a missing binary must fail");
        let msg = err.to_string();
        assert!(msg.contains("curl"), "should mention curl: {msg}");
        for site in ["freewebnovel", "royalroad", "scribblehub"] {
            assert!(msg.contains(site), "should name {site}: {msg}");
        }
        assert!(
            msg.contains("install") || msg.contains("PATH"),
            "should be actionable: {msg}"
        );
    }

    #[test]
    fn retryable_statuses() {
        for code in [429, 500, 502, 503, 504] {
            assert!(is_retryable_status(code), "{code} should retry");
        }
        for code in [200, 301, 400, 403, 404] {
            assert!(!is_retryable_status(code), "{code} should not retry");
        }
    }

    #[test]
    fn backoff_grows_and_caps() {
        let base = Duration::from_millis(1000);
        let max = Duration::from_secs(30);
        assert_eq!(backoff_delay(base, 0, max), Duration::from_secs(2));
        assert_eq!(backoff_delay(base, 1, max), Duration::from_secs(4));
        assert_eq!(backoff_delay(base, 2, max), Duration::from_secs(8));
        assert_eq!(backoff_delay(base, 20, max), max);
    }

    #[test]
    fn parses_retry_after_seconds() {
        assert_eq!(parse_retry_after("30"), Some(Duration::from_secs(30)));
        assert_eq!(parse_retry_after("  5 "), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
    }

    #[test]
    fn jitter_stays_within_bounds() {
        let base = Duration::from_millis(1000);
        for _ in 0..100 {
            let j = jitter(base);
            assert!(j <= base.mul_f64(0.4), "jitter {j:?} exceeded 40%");
        }
    }
}
