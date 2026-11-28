use crate::fs_utils::read_limited_utf8;
use crate::limits::MAX_CA_BUNDLE_BYTES;
use crate::net::ssrf::is_blocked_resolved_ip;
use futures_util::StreamExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use reqwest::{Certificate, Client, ClientBuilder};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Streams a response body into memory, enforcing `max_bytes` on both the declared
/// `Content-Length` header and the actual bytes received.
pub(crate) async fn read_limited_response_bytes(
    response: reqwest::Response,
    max_bytes: usize,
    on_chunk_error: impl FnOnce(reqwest::Error) -> String,
    on_too_large: impl FnOnce() -> String,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(on_too_large());
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    let mut on_chunk_error = Some(on_chunk_error);
    let mut on_too_large = Some(on_too_large);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| (on_chunk_error.take().unwrap())(error))?;
        if body.len() + chunk.len() > max_bytes {
            return Err((on_too_large.take().unwrap())());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(crate) const CODEX_CA_CERTIFICATE_ENV: &str = "CODEX_CA_CERTIFICATE";
pub(crate) const SSL_CERT_FILE_ENV: &str = "SSL_CERT_FILE";

pub(crate) fn build_http_client() -> Result<Client, String> {
    build_http_client_with_redirects(true)
}

pub(crate) fn build_plugin_http_client() -> Result<Client, String> {
    build_http_client_with_redirects(false)
}

pub(crate) fn build_http_client_with_redirects(follow_redirects: bool) -> Result<Client, String> {
    // A model generating a long tool call sends nothing for minutes, and proxy nodes or
    // CDNs drop silent tunnels. HTTP/2 pings travel end to end inside TLS, so they keep
    // every hop busy; TCP keepalive only reaches the first one. A short pool idle time
    // avoids reusing connections the far end has likely closed.
    let mut builder = Client::builder()
        .http2_keep_alive_interval(Duration::from_secs(15))
        .http2_keep_alive_timeout(Duration::from_secs(20))
        .tcp_keepalive(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(30));

    if follow_redirects {
        let cookie_store = Arc::new(reqwest::cookie::Jar::default());
        builder = builder.cookie_provider(cookie_store);
    } else {
        builder = builder
            .redirect(Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(PublicDnsResolver));
    }

    with_configured_ca(builder)?
        .build()
        .map_err(|error| format!("Failed to build HTTP client: {error}"))
}

/// Client for the image API: the bearer token must never follow a redirect. `proxy` overrides
/// Daily's normal proxy handling for these requests.
pub(crate) fn build_image_http_client(proxy: Option<&str>) -> Result<Client, String> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        // Image uploads and long generations can hit HTTP/2 stream errors along the
        // proxy/CDN path. Choose HTTP/1 before sending a paid request: falling back
        // after a stream failure could submit the same generation twice.
        .http1_only()
        .retry(reqwest::retry::never())
        .tcp_keepalive(Duration::from_secs(30));
    if let Some(proxy) = proxy {
        let proxy = reqwest::Proxy::all(proxy)
            .map_err(|error| format!("Invalid image proxy address: {error}"))?;
        builder = builder.proxy(proxy);
    }
    with_configured_ca(builder)?
        .build()
        .map_err(|error| format!("Failed to build HTTP client: {error}"))
}

fn with_configured_ca(mut builder: ClientBuilder) -> Result<ClientBuilder, String> {
    if let Some((source_env, path)) = configured_ca_bundle_path() {
        let label = format!("CA bundle from {source_env}");
        let pem = read_limited_utf8(&path, MAX_CA_BUNDLE_BYTES, &label)?.into_bytes();
        let certificates = Certificate::from_pem_bundle(&pem).map_err(|error| {
            format!(
                "Failed to parse CA bundle from {source_env}={}: {error}",
                path.display()
            )
        })?;
        if certificates.is_empty() {
            return Err(format!(
                "CA bundle from {source_env}={} did not contain any certificates.",
                path.display()
            ));
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    Ok(builder)
}

#[derive(Debug)]
pub(crate) struct PublicDnsResolver;

impl Resolve for PublicDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?
                .collect::<Vec<_>>();
            if addresses.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DNS did not return an address for {host}."),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            if addresses
                .iter()
                .any(|address| is_blocked_resolved_ip(address.ip()))
            {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("DNS for {host} resolved to a private or non-public address."),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub(crate) fn configured_ca_bundle_path() -> Option<(&'static str, PathBuf)> {
    for source_env in [CODEX_CA_CERTIFICATE_ENV, SSL_CERT_FILE_ENV] {
        if let Ok(value) = std::env::var(source_env) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some((source_env, PathBuf::from(trimmed)));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn image_client_offers_only_http1_through_an_https_tunnel() {
        // Inspect the real TLS ClientHello after CONNECT. An HTTP-only test server
        // would also pass with the old client, which negotiated h2 over HTTPS.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut connect = Vec::new();
            while !connect.ends_with(b"\r\n\r\n") {
                connect.push(socket.read_u8().await.unwrap());
                assert!(connect.len() < 8192);
            }
            assert!(connect.starts_with(b"CONNECT image.invalid:443 HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut header = [0; 5];
            socket.read_exact(&mut header).await.unwrap();
            assert_eq!(header[0], 22, "expected a TLS handshake");
            let mut hello = vec![0; u16::from_be_bytes([header[3], header[4]]) as usize];
            socket.read_exact(&mut hello).await.unwrap();
            hello
        });
        let client = build_image_http_client(Some(&proxy)).unwrap();
        // The stand-in closes after the handshake; it never contacts the origin.
        assert!(client
            .post("https://image.invalid/v1/images/edits")
            .timeout(Duration::from_secs(5))
            .body("fixture")
            .send()
            .await
            .is_err());
        let hello = server.await.unwrap();
        // ALPN extension 16, length 11, protocol list length 9, HTTP/1.1 only.
        let alpn = b"\x00\x10\x00\x0b\x00\x09\x08http/1.1";
        assert!(
            hello.windows(alpn.len()).any(|bytes| bytes == alpn),
            "image TLS must offer HTTP/1.1 without h2"
        );
    }
}
