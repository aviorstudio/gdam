use crate::Result;
use anyhow::{bail, ensure};
use reqwest::{
    Url,
    blocking::{Client, Response},
    header,
};
use serde_json::Value;
use std::{
    io::Read,
    time::{Duration, Instant},
};
pub struct Network {
    client: Client,
    github_token: String,
    pub github: Url,
    deadline: Instant,
}
fn origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}
fn response_bytes(response: Response, limit: u64) -> Result<Vec<u8>> {
    ensure!(
        response.content_length().is_none_or(|n| n <= limit),
        "response exceeds {limit}-byte limit"
    );
    let mut bytes = Vec::new();
    response.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "response exceeds {limit}-byte limit"
    );
    Ok(bytes)
}
impl Network {
    /// GitHub API client. `GITHUB_TOKEN` or `GH_TOKEN` is used as a bearer token when set;
    /// `GITHUB_API_URL` (set by GitHub Actions and GitHub Enterprise) overrides the API origin.
    pub fn new(timeout: Duration) -> Result<Self> {
        let var = |key: &str| std::env::var(key).ok().filter(|s| !s.trim().is_empty());
        Self::with_bases(
            &var("GITHUB_API_URL").unwrap_or_else(|| "https://api.github.com".into()),
            var("GITHUB_TOKEN")
                .or_else(|| var("GH_TOKEN"))
                .unwrap_or_default(),
            timeout,
        )
    }
    pub fn with_bases(github: &str, token: String, timeout: Duration) -> Result<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .build()?;
        let u = Url::parse(&format!("{}/", github.trim().trim_end_matches('/')))?;
        ensure!(
            ["https", "http"].contains(&u.scheme())
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none(),
            "invalid API base URL"
        );
        let token = token.trim();
        let token = if token.is_empty()
            || token.to_ascii_lowercase().starts_with("bearer ")
            || token.to_ascii_lowercase().starts_with("token ")
        {
            token.into()
        } else {
            format!("Bearer {token}")
        };
        Ok(Self {
            client,
            github_token: token,
            github: u,
            deadline: Instant::now() + timeout,
        })
    }
    pub fn check_deadline(&self) -> Result<()> {
        ensure!(Instant::now() < self.deadline, "gdam operation timed out");
        Ok(())
    }
    fn url(base: &Url, parts: &[&str]) -> Result<Url> {
        let mut u = base.clone();
        u.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("API URL cannot hold path segments"))?
            .pop_if_empty()
            .extend(parts);
        Ok(u)
    }
    fn request(&self, mut url: Url, accept: &str) -> Result<Response> {
        let original = url.clone();
        for redirects in 0..=5 {
            self.check_deadline()?;
            let remaining = self
                .deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(120));
            let mut req = self
                .client
                .get(url.clone())
                .header(header::ACCEPT, accept)
                .header(header::USER_AGENT, "gdam")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .timeout(remaining);
            if !self.github_token.is_empty() && origin(&url, &original) {
                req = req.header(header::AUTHORIZATION, &self.github_token);
            }
            let response = req.send()?;
            if response.status().is_redirection() {
                ensure!(redirects < 5, "excessive API redirect");
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .ok_or_else(|| anyhow::anyhow!("redirect has no location"))?
                    .to_str()?;
                url = url.join(location)?;
                ensure!(
                    ["http", "https"].contains(&url.scheme()),
                    "unsupported download redirect scheme"
                );
                continue;
            }
            if !response.status().is_success() {
                let status = response.status().as_u16();
                let raw = response_bytes(response, 32 << 10)?;
                let mut text = String::from_utf8_lossy(&raw).trim().to_owned();
                if !self.github_token.is_empty() {
                    text = text.replace(&self.github_token, "[redacted]");
                }
                bail!("github request failed ({status}): {text}");
            }
            return Ok(response);
        }
        bail!("github download exceeded 5 redirects")
    }
    pub fn github_json(&self, parts: &[&str]) -> Result<Value> {
        self.github_json_query(parts, &[])
    }
    pub fn github_json_query(&self, parts: &[&str], query: &[(&str, &str)]) -> Result<Value> {
        let mut url = Self::url(&self.github, parts)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(serde_json::from_slice(&response_bytes(
            self.request(url, "application/vnd.github+json")?,
            4 << 20,
        )?)?)
    }
    pub fn github_download(&self, parts: &[&str]) -> Result<Response> {
        self.request(Self::url(&self.github, parts)?, "application/octet-stream")
    }
}
