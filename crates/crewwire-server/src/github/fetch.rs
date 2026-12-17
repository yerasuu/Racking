//! The sync's only way out to the network: GET on an allow-list of hosts, redirects followed by hand
//! so each hop is checked against the same list, every body read under a size cap.

use std::time::Duration;

/// How many redirects one download may follow: GitHub sends one, from `github.com` to the
/// storage host.
const MAX_HOPS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// One request, body included: a 32 MiB binary over a slow uplink still fits.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// The `Accept` of the release list; assets are asked for as `application/octet-stream`.
pub const API_ACCEPT: &str = "application/vnd.github+json";
/// The `User-Agent` GitHub's API requires: generic, it names no owner nor machine.
const USER_AGENT: &str = "crewwire-server";

/// The scheme and exact hosts (with the port, when one is used) a URL may point at.
#[derive(Clone, Debug)]
pub struct Origins {
    scheme: &'static str,
    hosts: Vec<String>,
}

impl Origins {
    pub fn github_api() -> Self {
        Self {
            scheme: "https",
            hosts: vec!["api.github.com".to_owned()],
        }
    }

    /// Where `browser_download_url` points (`github.com`) and where it redirects, the storage hosts.
    pub fn github_downloads() -> Self {
        Self {
            scheme: "https",
            hosts: [
                "github.com",
                "objects.githubusercontent.com",
                "release-assets.githubusercontent.com",
            ]
            .map(str::to_owned)
            .to_vec(),
        }
    }

    /// Plain HTTP to one address, for tests that serve a fake GitHub on loopback.
    pub fn local(host: String) -> Self {
        Self {
            scheme: "http",
            hosts: vec![host],
        }
    }

    /// Whether `url` is `SCHEME://HOST/...` with HOST one of the list, exactly: no user info, no
    /// other port, no whitespace or backslash that a parser could read another way.
    pub fn allows(&self, url: &str) -> bool {
        if url.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'\\') {
            return false;
        }
        let Some(rest) = url.strip_prefix(self.scheme).and_then(|r| r.strip_prefix("://")) else {
            return false;
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        path.starts_with('/') && self.hosts.iter().any(|h| h.eq_ignore_ascii_case(authority))
    }
}

pub struct Http {
    agent: ureq::Agent,
}

impl Http {
    pub fn new(https_only: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            // Followed by hand in `get`, so a redirect to a host off the list is refused before it is called.
            .max_redirects(0)
            .http_status_as_error(false)
            .https_only(https_only)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }

    /// The body of `url`, at most `limit` bytes, following redirects only to hosts `origins` allows.
    ///
    /// # Errors
    ///
    /// A refused host, a network failure, a status other than 2xx or a redirect, or a body over `limit`,
    /// with the URL shown without its query (storage URLs carry a signed token there).
    pub fn get(&self, origins: &Origins, url: &str, accept: &str, limit: u64) -> Result<Vec<u8>, String> {
        let mut url = url.to_owned();
        for _ in 0..=MAX_HOPS {
            if !origins.allows(&url) {
                return Err(format!("refused {}: not an allowed host", shown(&url)));
            }
            let mut request = self.agent.get(&url).header("Accept", accept);
            // The API's version pin; the storage hosts' signed URLs get no header they do not expect.
            if accept == API_ACCEPT {
                request = request.header("X-GitHub-Api-Version", "2022-11-28");
            }
            let mut response = request.call().map_err(|e| format!("GET {}: {e}", shown(&url)))?;
            let status = response.status().as_u16();
            match status {
                200..=299 => {
                    return response
                        .body_mut()
                        .with_config()
                        .limit(limit)
                        .read_to_vec()
                        .map_err(|e| match e {
                            ureq::Error::BodyExceedsLimit(_) => format!("GET {}: over {limit} bytes", shown(&url)),
                            e => format!("GET {}: {e}", shown(&url)),
                        });
                }
                301 | 302 | 303 | 307 | 308 => {
                    url = response
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| format!("GET {}: HTTP {status} without a Location", shown(&url)))?
                        .to_owned();
                }
                _ => return Err(format!("GET {}: HTTP {status}", shown(&url))),
            }
        }
        Err(format!("GET {}: more than {MAX_HOPS} redirects", shown(&url)))
    }
}

/// The URL for a log line: no query nor fragment, at most 200 characters.
fn shown(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    url[..end].chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list_takes_exact_hosts_only() {
        let downloads = Origins::github_downloads();
        for ok in [
            "https://github.com/o/r/releases/download/v1.0.0/crew-x86_64-unknown-linux-gnu",
            "https://objects.githubusercontent.com/github-production-release-asset/1?X-Amz-Signature=a",
            "https://release-assets.githubusercontent.com/x/y",
            "https://GitHub.com/o/r",
        ] {
            assert!(downloads.allows(ok), "{ok}");
        }
        for bad in [
            "http://github.com/o/r",
            "https://github.com.evil.example/o/r",
            "https://evil.example/github.com/o/r",
            "https://github.com@evil.example/o/r",
            "https://user@github.com/o/r",
            "https://github.com:8443/o/r",
            "https://evilgithub.com/o/r",
            "https://api.github.com/repos/o/r",
            "https://github.com",
            "https://github.com?x=/",
            "https://github.com\\@evil.example/",
            "https://github.com /o",
            "ftp://github.com/o/r",
            "//github.com/o/r",
            "/o/r",
            "",
        ] {
            assert!(!downloads.allows(bad), "{bad}");
        }
        let api = Origins::github_api();
        assert!(api.allows("https://api.github.com/repos/o/r/releases?per_page=30"));
        assert!(!api.allows("https://github.com/o/r"));
        let local = Origins::local("127.0.0.1:4000".to_owned());
        assert!(local.allows("http://127.0.0.1:4000/x"));
        assert!(!local.allows("http://127.0.0.1:4001/x"));
        assert!(!local.allows("https://127.0.0.1:4000/x"));
    }

    #[test]
    fn logs_never_show_the_query() {
        assert_eq!(
            shown("https://objects.githubusercontent.com/a/b?X-Amz-Signature=secret#f"),
            "https://objects.githubusercontent.com/a/b"
        );
    }
}
