use crate::{CancelToken, UpdateError};
use std::{
    io::{Read, Write},
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct TransportRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub max_bytes: u64,
}

#[derive(Clone, Debug)]
pub struct TransportResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

pub trait ReleaseTransport: Send + Sync {
    fn get(&self, request: TransportRequest) -> Result<TransportResponse, UpdateError>;
    fn download(
        &self,
        request: TransportRequest,
        sink: &mut dyn Write,
        progress: &mut dyn FnMut(u64, u64),
        cancel: &CancelToken,
    ) -> Result<u64, UpdateError>;
}

pub struct ReqwestTransport {
    client: reqwest::blocking::Client,
    loopback: bool,
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn validate_headers(headers: &[(String, String)]) -> Result<(), UpdateError> {
    for (name, value) in headers {
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || value.chars().any(|ch| ch == '\r' || ch == '\n' || ch == '\0')
        {
            return Err(UpdateError::Invalid("Unsafe HTTP request headers.".into()));
        }
    }
    Ok(())
}

fn allowed_url(url: &reqwest::Url, loopback: bool) -> Result<(), UpdateError> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UpdateError::InsecureOrigin(
            "URLs with credentials are not allowed.".into(),
        ));
    }
    let host = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if loopback && url.scheme() == "http" && matches!(host.as_str(), "127.0.0.1" | "localhost") {
        return Ok(());
    }
    if url.scheme() != "https" {
        return Err(UpdateError::InsecureOrigin(
            "Update requests must use HTTPS.".into(),
        ));
    }
    let port = url.port_or_known_default();
    if port != Some(443) {
        return Err(UpdateError::InsecureOrigin(
            "Update requests must use the standard HTTPS port.".into(),
        ));
    }
    match host.as_str() {
        "api.github.com" => {
            if url.path().starts_with("/repos/Utterlane/Utterlane-Desktop/") {
                Ok(())
            } else {
                Err(UpdateError::InsecureOrigin(
                    "API request is outside the Utterlane repository.".into(),
                ))
            }
        }
        "github.com" => {
            if url.path().starts_with("/Utterlane/Utterlane-Desktop/") {
                Ok(())
            } else {
                Err(UpdateError::InsecureOrigin(
                    "GitHub request is outside the Utterlane repository.".into(),
                ))
            }
        }
        "objects.githubusercontent.com" | "release-assets.githubusercontent.com" => Ok(()),
        _ => Err(UpdateError::InsecureOrigin(
            "Update request host is not an allowed GitHub origin.".into(),
        )),
    }
}

fn network_error(_error: reqwest::Error) -> UpdateError {
    UpdateError::Network("GitHub release request failed.".into())
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, UpdateError> {
        let client = reqwest::blocking::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(network_error)?;
        Ok(Self {
            client,
            loopback: false,
        })
    }

    #[doc(hidden)]
    pub fn for_loopback() -> Result<Self, UpdateError> {
        let client = reqwest::blocking::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .no_proxy()
            .build()
            .map_err(network_error)?;
        Ok(Self {
            client,
            loopback: true,
        })
    }

    fn send(
        &self,
        request: &TransportRequest,
        timeout: Duration,
    ) -> Result<reqwest::blocking::Response, UpdateError> {
        validate_headers(&request.headers)?;
        let mut url = reqwest::Url::parse(&request.url)
            .map_err(|_| UpdateError::Invalid("Invalid update URL.".into()))?;
        allowed_url(&url, self.loopback)?;
        for redirect in 0..=5 {
            let mut builder = self.client.get(url.clone()).timeout(timeout);
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response = builder.send().map_err(network_error)?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirect == 5 {
                    return Err(UpdateError::Invalid("Too many update redirects.".into()));
                }
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(|| UpdateError::InsecureOrigin("Redirect has no location.".into()))?;
                url = url
                    .join(location)
                    .map_err(|_| UpdateError::InsecureOrigin("Invalid redirect URL.".into()))?;
                allowed_url(&url, self.loopback)?;
                continue;
            }
            return Ok(response);
        }
        Err(UpdateError::Invalid("Too many update redirects.".into()))
    }

    fn response_headers(response: &reqwest::blocking::Response) -> Vec<(String, String)> {
        response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|value| (name.as_str().to_ascii_lowercase(), value.to_owned()))
            })
            .collect()
    }
}

impl ReleaseTransport for ReqwestTransport {
    fn get(&self, request: TransportRequest) -> Result<TransportResponse, UpdateError> {
        let mut response = self.send(&request, Duration::from_secs(30))?;
        let status = response.status().as_u16();
        let headers = Self::response_headers(&response);
        let declared_length = response.content_length();
        let success = (200..300).contains(&status);
        if success && declared_length.is_some_and(|length| length > request.max_bytes) {
            return Err(UpdateError::TooLarge);
        }
        let cap = if success {
            request.max_bytes
        } else {
            request.max_bytes.min(64 * 1024)
        };
        let mut body = Vec::new();
        let mut limited = response.by_ref().take(cap.saturating_add(1));
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let read = limited
                .read(&mut buffer)
                .map_err(|_| UpdateError::Network("GitHub release response was interrupted.".into()))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read]);
            if body.len() as u64 > cap {
                if success {
                    return Err(UpdateError::TooLarge);
                }
                body.truncate(cap as usize);
                break;
            }
        }
        if success && declared_length.is_some_and(|length| length != body.len() as u64) {
            return Err(UpdateError::Network("GitHub release response was truncated.".into()));
        }
        if success && body.len() as u64 > request.max_bytes {
            return Err(UpdateError::TooLarge);
        }
        Ok(TransportResponse {
            status,
            headers,
            body,
        })
    }

    fn download(
        &self,
        request: TransportRequest,
        sink: &mut dyn Write,
        progress: &mut dyn FnMut(u64, u64),
        cancel: &CancelToken,
    ) -> Result<u64, UpdateError> {
        cancel.check()?;
        let mut response = self.send(&request, Duration::from_secs(30 * 60))?;
        let status = response.status().as_u16();
        if status != 200 {
            if status == 429
                || (status == 403
                    && (header_value(&Self::response_headers(&response), "x-ratelimit-remaining")
                        == Some("0"))
                )
            {
                return Err(UpdateError::RateLimited);
            }
            return Err(UpdateError::HttpStatus(status));
        }
        let declared_length = response.content_length();
        if declared_length.is_some_and(|length| length > request.max_bytes) {
            return Err(UpdateError::TooLarge);
        }
        progress(0, request.max_bytes);
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            cancel.check()?;
            let read = response
                .read(&mut buffer)
                .map_err(|_| UpdateError::Network("Update download was interrupted.".into()))?;
            if read == 0 {
                break;
            }
            total = total
                .checked_add(read as u64)
                .filter(|value| *value <= request.max_bytes)
                .ok_or(UpdateError::TooLarge)?;
            sink.write_all(&buffer[..read])
                .map_err(UpdateError::Io)?;
            progress(total, request.max_bytes);
            cancel.check()?;
        }
        if declared_length.is_some_and(|length| length != total) {
            return Err(UpdateError::Network("Update download was truncated.".into()));
        }
        Ok(total)
    }
}
