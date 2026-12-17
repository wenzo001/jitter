use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use jitter_core::executor::execute_request;
use jitter_core::types::{RedirectMode, RequestOptions, RequestSpec};
use serde_json::Map as JsonMap;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Barrier, Mutex};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const PROXY_ENV_KEYS: [&str; 9] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "REQUEST_METHOD",
];

static PROXY_ENV_LOCK: Mutex<()> = Mutex::const_new(());

struct ProxyEnvGuard {
    original: BTreeMap<String, Option<String>>,
    expected: BTreeMap<String, Option<String>>,
}

impl ProxyEnvGuard {
    fn new(proxy_url: Option<&str>) -> Self {
        let original = PROXY_ENV_KEYS
            .iter()
            .map(|key| ((*key).to_string(), std::env::var(key).ok()))
            .collect();
        for key in PROXY_ENV_KEYS {
            std::env::remove_var(key);
        }
        if let Some(url) = proxy_url {
            for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
                std::env::set_var(key, url);
            }
        }
        let expected = PROXY_ENV_KEYS
            .iter()
            .map(|key| ((*key).to_string(), std::env::var(key).ok()))
            .collect();
        Self { original, expected }
    }

    fn assert_unchanged(&self) {
        for (key, value) in &self.expected {
            assert_eq!(std::env::var(key).ok(), *value, "{key} changed");
        }
    }
}

impl Drop for ProxyEnvGuard {
    fn drop(&mut self) {
        for (key, value) in &self.original {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

struct TestServer {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn spawn_keepalive_server(body: &'static str, accepts: Arc<AtomicUsize>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let body = body;
            tokio::spawn(async move {
                let _ = serve_keepalive(socket, body).await;
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_idle_pool_probe(
    connections: usize,
    accepts: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    responded: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
) -> TestServer {
    let listener = TcpListener::bind("127.0.0.2:0").await.unwrap();
    // A dedicated origin and owned handlers keep cached sockets from crossing fixtures.
    let url = format!("http://127.0.0.2:{}", listener.local_addr().unwrap().port());
    let barrier = Arc::new(Barrier::new(connections));
    let task = tokio::spawn(async move {
        let mut handlers = JoinSet::new();
        for _ in 0..connections {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let requests = requests.clone();
            let responded = responded.clone();
            let closed = closed.clone();
            let barrier = barrier.clone();
            handlers.spawn(async move {
                let _ = serve_idle_pool_probe(socket, barrier, requests, responded, closed).await;
            });
        }
        while handlers.join_next().await.is_some() {}
    });
    TestServer { url, task }
}

async fn spawn_concurrent_barrier_server(
    expected: usize,
    accepts: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let barrier = Arc::new(Barrier::new(expected + 1));
    let task = tokio::spawn(async move {
        let mut handlers = Vec::new();
        for _ in 0..expected {
            let (mut socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let barrier = barrier.clone();
            let requests = requests.clone();
            handlers.push(tokio::spawn(async move {
                if let Some(raw) = read_request(&mut socket).await {
                    requests.lock().await.push(
                        String::from_utf8_lossy(&raw)
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string(),
                    );
                }
                barrier.wait().await;
                let _ = write_response(&mut socket, "200 OK", "", "direct", false).await;
            }));
        }
        barrier.wait().await;
        for handler in handlers {
            let _ = handler.await;
        }
    });
    TestServer { url, task }
}

async fn serve_idle_pool_probe(
    mut socket: TcpStream,
    barrier: Arc<Barrier>,
    requests: Arc<AtomicUsize>,
    responded: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
) -> std::io::Result<()> {
    let mut first_request = true;
    loop {
        if read_headers(&mut socket).await.is_none() {
            closed.fetch_add(1, Ordering::SeqCst);
            return Ok(());
        }
        requests.fetch_add(1, Ordering::SeqCst);
        if first_request {
            barrier.wait().await;
            first_request = false;
        }
        write_response(&mut socket, "200 OK", "", "direct", true).await?;
        responded.fetch_add(1, Ordering::SeqCst);
    }
}

async fn spawn_redirect_server(accepts: Arc<AtomicUsize>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let _ = serve_redirect(socket).await;
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_redirect_semantics_server(requests: Arc<Mutex<Vec<String>>>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let requests = requests.clone();
            tokio::spawn(async move {
                let _ = serve_redirect_semantics(socket, requests).await;
            });
        }
    });
    TestServer { url, task }
}

async fn serve_redirect_semantics(
    mut socket: TcpStream,
    requests: Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    while let Some(raw) = read_request(&mut socket).await {
        let header_end = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map(|position| position + 4)
            .unwrap_or(raw.len());
        let headers = String::from_utf8_lossy(&raw[..header_end]);
        let mut parts = headers
            .lines()
            .next()
            .unwrap_or_default()
            .split_whitespace();
        let method = parts.next().unwrap_or_default();
        let path = parts.next().unwrap_or_default();
        let body = String::from_utf8_lossy(&raw[header_end..]).to_string();
        requests
            .lock()
            .await
            .push(format!("{method} {path} {body}"));
        let (status, location) = match path {
            "/301" => ("301 Moved Permanently", "/final"),
            "/302" => ("302 Found", "/final"),
            "/303" => ("303 See Other", "/final"),
            "/307" => ("307 Temporary Redirect", "/final"),
            "/308" => ("308 Permanent Redirect", "/final"),
            "/loop" => ("302 Found", "/loop"),
            _ => {
                write_response(&mut socket, "200 OK", "", "final", true).await?;
                continue;
            }
        };
        write_response(
            &mut socket,
            status,
            &format!("Location: {location}\r\n"),
            "",
            true,
        )
        .await?;
    }
    Ok(())
}

async fn spawn_proxy_server(
    failing_path: &'static str,
    seen_authorization: Arc<Mutex<Vec<String>>>,
    accepts: Arc<AtomicUsize>,
) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let seen_authorization = seen_authorization.clone();
            tokio::spawn(async move {
                let _ = serve_proxy(socket, failing_path, seen_authorization).await;
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_truncated_proxy(accepts: Arc<AtomicUsize>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                if read_headers(&mut socket).await.is_some() {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\nX-Proxy: truncated\r\n\r\nshort",
                        )
                        .await;
                    let _ = socket.shutdown().await;
                }
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_reset_after_request_proxy(
    accepts: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let requests = requests.clone();
            tokio::spawn(async move {
                if let Some(raw) = read_request(&mut socket).await {
                    requests.lock().await.push(
                        String::from_utf8_lossy(&raw)
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string(),
                    );
                    let _ = socket.shutdown().await;
                }
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_invalid_then_keepalive(accepts: Arc<AtomicUsize>) -> TestServer {
    spawn_recorded_failure_then_keepalive(accepts, Arc::new(Mutex::new(Vec::new())), false).await
}

async fn spawn_recorded_failure_then_keepalive(
    accepts: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    close_first: bool,
) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let attempt = accepts.fetch_add(1, Ordering::SeqCst);
            let requests = requests.clone();
            tokio::spawn(async move {
                if let Some(headers) = read_headers(&mut socket).await {
                    requests.lock().await.push(
                        String::from_utf8_lossy(&headers)
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string(),
                    );
                    if attempt == 0 {
                        if !close_first {
                            let _ = socket.write_all(b"not-an-http-response\r\n\r\n").await;
                        }
                        let _ = socket.shutdown().await;
                    } else {
                        let _ = write_response(&mut socket, "200 OK", "", "direct", false).await;
                    }
                }
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_redirect_proxy(location: String, accepts: Arc<AtomicUsize>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let location = location.clone();
            tokio::spawn(async move {
                if read_headers(&mut socket).await.is_some() {
                    let _ = write_response(
                        &mut socket,
                        "307 Temporary Redirect",
                        &format!("Location: {location}\r\n"),
                        "",
                        false,
                    )
                    .await;
                    let _ = socket.shutdown().await;
                }
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_hanging_target(
    bind_address: &str,
    url_host: &str,
    accepts: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
) -> TestServer {
    let listener = TcpListener::bind(bind_address).await.unwrap();
    let url = format!(
        "http://{url_host}:{}",
        listener.local_addr().unwrap().port()
    );
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let requests = requests.clone();
            tokio::spawn(async move {
                while let Some(raw) = read_request(&mut socket).await {
                    requests.lock().await.push(
                        String::from_utf8_lossy(&raw)
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .to_string(),
                    );
                }
            });
        }
    });
    TestServer { url, task }
}

async fn read_headers<S>(socket: &mut S) -> Option<Vec<u8>>
where
    S: AsyncRead + Unpin,
{
    let mut data = Vec::new();
    let mut buffer = [0_u8; 2048];
    loop {
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
        if data.windows(4).any(|window| window == b"\r\n\r\n") {
            return Some(data);
        }
    }
}

async fn read_request(socket: &mut TcpStream) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut buffer = [0_u8; 2048];
    let header_end = loop {
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
        if let Some(position) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let content_length = String::from_utf8_lossy(&data[..header_end])
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while data.len() < header_end + content_length {
        let read = socket.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    }
    Some(data)
}

async fn write_response<S>(
    socket: &mut S,
    status: &str,
    headers: &str,
    body: &str,
    keep_alive: bool,
) -> std::io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let connection = if keep_alive { "keep-alive" } else { "close" };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: {connection}\r\n{headers}\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await
}

async fn serve_keepalive<S>(mut socket: S, body: &str) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    while read_headers(&mut socket).await.is_some() {
        write_response(&mut socket, "200 OK", "", body, true).await?;
    }
    Ok(())
}

fn pem_der(pem: &str, label: &str) -> Vec<u8> {
    use base64::Engine;

    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let body = pem.split_once(&begin).unwrap().1;
    let encoded: String = body
        .split_once(&end)
        .unwrap()
        .0
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap()
}

async fn spawn_tls_keepalive_server(body: &'static str, accepts: Arc<AtomicUsize>) -> TestServer {
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::TlsAcceptor;

    let certificate = CertificateDer::from(pem_der(
        include_str!("fixtures/localhost-cert.pem"),
        "CERTIFICATE",
    ));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_der(
        include_str!("fixtures/localhost-key.pem"),
        "PRIVATE KEY",
    )));
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let acceptor = acceptor.clone();
            let body = body;
            tokio::spawn(async move {
                if let Ok(socket) = acceptor.accept(socket).await {
                    let _ = serve_keepalive(socket, body).await;
                }
            });
        }
    });
    TestServer { url, task }
}

async fn spawn_tls_abrupt_close_server(accepts: Arc<AtomicUsize>) -> TestServer {
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::TlsAcceptor;

    let certificate = CertificateDer::from(pem_der(
        include_str!("fixtures/localhost-cert.pem"),
        "CERTIFICATE",
    ));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_der(
        include_str!("fixtures/localhost-key.pem"),
        "PRIVATE KEY",
    )));
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut socket) = acceptor.accept(socket).await {
                    let _ = read_headers(&mut socket).await;
                    let response = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                    // Drop without sending TLS close_notify: mimics non-compliant servers.
                }
            });
        }
    });
    TestServer { url, task }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_server_closing_without_close_notify_after_complete_response() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let accepts = Arc::new(AtomicUsize::new(0));
    let server = spawn_tls_abrupt_close_server(accepts.clone()).await;
    let request = get_request(
        &format!("{}/tls-close", server.url),
        RequestOptions {
            insecure: Some(true),
            ..options()
        },
    );
    let result = run(&request).await;
    assert_eq!(result.status, Some(200), "{result:?}");
    assert_eq!(result.body, "ok");
    assert!(result.error.is_none(), "{result:?}");
}

async fn spawn_tls_close_delimited_server(accepts: Arc<AtomicUsize>) -> TestServer {
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::TlsAcceptor;

    let certificate = CertificateDer::from(pem_der(
        include_str!("fixtures/localhost-cert.pem"),
        "CERTIFICATE",
    ));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_der(
        include_str!("fixtures/localhost-key.pem"),
        "PRIVATE KEY",
    )));
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut socket) = acceptor.accept(socket).await {
                    let _ = read_headers(&mut socket).await;
                    // Close-delimited body: no Content-Length and no chunked encoding.
                    // Drop without TLS close_notify; HTTP framing ends at EOF.
                    let response = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nclose-delimited";
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.flush().await;
                }
            });
        }
    });
    TestServer { url, task }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_server_closing_without_close_notify_with_close_delimited_body() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let accepts = Arc::new(AtomicUsize::new(0));
    let server = spawn_tls_close_delimited_server(accepts.clone()).await;
    let request = get_request(
        &format!("{}/tls-close-delimited", server.url),
        RequestOptions {
            insecure: Some(true),
            ..options()
        },
    );
    let result = run(&request).await;
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(result.status, Some(200));
    assert_eq!(result.body, "close-delimited");
}

async fn spawn_tls_drop_first_then_keepalive(
    drops: usize,
    accepts: Arc<AtomicUsize>,
) -> TestServer {
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::TlsAcceptor;

    let certificate = CertificateDer::from(pem_der(
        include_str!("fixtures/localhost-cert.pem"),
        "CERTIFICATE",
    ));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_der(
        include_str!("fixtures/localhost-key.pem"),
        "PRIVATE KEY",
    )));
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut remaining_drops = drops;
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            accepts.fetch_add(1, Ordering::SeqCst);
            let acceptor = acceptor.clone();
            let should_drop = remaining_drops > 0;
            if should_drop {
                remaining_drops -= 1;
            }
            tokio::spawn(async move {
                if let Ok(mut socket) = acceptor.accept(socket).await {
                    let _ = read_headers(&mut socket).await;
                    if should_drop {
                        // Drop without any HTTP response or TLS close_notify.
                        return;
                    }
                    let _ = write_response(&mut socket, "200 OK", "", "after-retry", true).await;
                    let _ = serve_keepalive(socket, "after-retry").await;
                }
            });
        }
    });
    TestServer { url, task }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idempotent_request_retries_tls_close_without_notify() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let accepts = Arc::new(AtomicUsize::new(0));
    let server = spawn_tls_drop_first_then_keepalive(1, accepts.clone()).await;
    let request = get_request(
        &format!("{}/retry-tls", server.url),
        RequestOptions {
            insecure: Some(true),
            ..options()
        },
    );
    let result = run(&request).await;
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(result.status, Some(200));
    assert_eq!(result.body, "after-retry");
    assert_eq!(accepts.load(Ordering::SeqCst), 2, "{result:?}");
}

async fn serve_redirect(mut socket: TcpStream) -> std::io::Result<()> {
    while let Some(headers) = read_headers(&mut socket).await {
        let request_line = String::from_utf8_lossy(&headers)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        if request_line.contains(" /redirect ") {
            write_response(&mut socket, "302 Found", "Location: /final\r\n", "", true).await?;
        } else {
            write_response(&mut socket, "200 OK", "", "final", true).await?;
        }
    }
    Ok(())
}

async fn serve_proxy(
    mut socket: TcpStream,
    failing_path: &str,
    seen_authorization: Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    let Some(headers) = read_headers(&mut socket).await else {
        return Ok(());
    };
    let text = String::from_utf8_lossy(&headers);
    let request_line = text.lines().next().unwrap_or_default();
    if request_line.contains(failing_path) {
        socket.shutdown().await?;
        return Ok(());
    }
    let authorization = text
        .lines()
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("proxy-authorization")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default();
    seen_authorization.lock().await.push(authorization);
    write_response(&mut socket, "200 OK", "", "proxied", false).await
}

fn get_request(url: &str, options: RequestOptions) -> RequestSpec {
    RequestSpec {
        url: url.to_string(),
        method: "GET".to_string(),
        headers: JsonMap::new(),
        body: None,
        options: Some(options),
    }
}

fn options() -> RequestOptions {
    RequestOptions {
        timeout_ms: Some(3_000),
        ..RequestOptions::default()
    }
}

/// 显式选择“读取环境代理”模式；只有配置了 proxy=env 的任务才会读取 HTTP(S)_PROXY。
fn env_options() -> RequestOptions {
    RequestOptions {
        proxy: Some("env".to_string()),
        ..options()
    }
}

async fn run(request: &RequestSpec) -> jitter_core::executor::ExecutedRequest {
    execute_request(request, &CancellationToken::new(), None).await
}

#[tokio::test]
async fn pre_cancelled_request_reports_aborted_without_sending() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let request = get_request("http://127.0.0.1:1/pre-cancelled", options());

    let result = execute_request(&request, &cancel, None).await;

    assert!(result.aborted, "{result:?}");
    assert_eq!(result.error.as_deref(), Some("请求已中断"));
    assert_eq!(result.status, None);
    assert!(result.body.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_env_proxy_requests_do_not_change_process_proxy_state() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", accepts.clone()).await;
    let proxy = spawn_proxy_server(
        "/fallback",
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));

    let proxied_request = get_request(&format!("{}/proxied", target.url), env_options());
    let fallback_request = get_request(&format!("{}/fallback", target.url), env_options());
    let (proxied, fallback) = tokio::join!(run(&proxied_request), run(&fallback_request));

    assert!(
        proxied.error.is_none(),
        "proxied request failed: {:?}",
        proxied.error
    );
    assert_eq!(proxied.body, "proxied");
    assert!(
        fallback.error.is_none(),
        "fallback request failed: {:?}",
        fallback.error
    );
    assert_eq!(fallback.body, "direct");
    _env.assert_unchanged();

    let after_fallback = run(&proxied_request).await;
    assert!(after_fallback.error.is_none());
    assert_eq!(after_fallback.body, "proxied");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_proxy_option_bypasses_environment_proxy() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_proxy_server(
        "/unused",
        Arc::new(Mutex::new(Vec::new())),
        proxy_accepts.clone(),
    )
    .await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    let request = get_request(
        &format!("{}/direct", target.url),
        RequestOptions {
            proxy: Some("direct".to_string()),
            ..options()
        },
    );

    let result = run(&request).await;

    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.body, "direct");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 0);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfigured_proxy_defaults_to_direct_even_with_environment_proxy() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_proxy_server(
        "/unused",
        Arc::new(Mutex::new(Vec::new())),
        proxy_accepts.clone(),
    )
    .await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    let request = get_request(&format!("{}/default-direct", target.url), options());

    let result = run(&request).await;

    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.body, "direct");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 0);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_uppercase_proxy_variable_overrides_lowercase_value() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_proxy_server(
        "/unused",
        Arc::new(Mutex::new(Vec::new())),
        proxy_accepts.clone(),
    )
    .await;
    std::env::set_var("http_proxy", &proxy.url);
    let request = get_request(&format!("{}/empty-override", target.url), env_options());

    let proxied = run(&request).await;
    std::env::set_var("HTTP_PROXY", "");
    let direct = run(&request).await;

    assert!(proxied.error.is_none(), "{:?}", proxied.error);
    assert_eq!(proxied.body, "proxied");
    assert!(direct.error.is_none(), "{:?}", direct.error);
    assert_eq!(direct.body, "direct");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn environment_proxy_without_scheme_is_used() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_proxy_server(
        "/unused",
        Arc::new(Mutex::new(Vec::new())),
        proxy_accepts.clone(),
    )
    .await;
    let proxy_endpoint =
        proxy
            .url
            .strip_prefix("http://")
            .unwrap()
            .replacen("127.0.0.1", "localhost", 1);
    std::env::set_var("HTTP_PROXY", proxy_endpoint);
    let request = get_request(&format!("{}/no-scheme", target.url), env_options());

    let result = run(&request).await;

    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(result.body, "proxied");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn environment_proxy_without_scheme_falls_back_when_unreachable() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_endpoint = format!("localhost:{}", listener.local_addr().unwrap().port());
    drop(listener);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let mut _env = ProxyEnvGuard::new(None);
    std::env::set_var("HTTP_PROXY", &proxy_endpoint);
    std::env::set_var("http_proxy", &proxy_endpoint);
    _env.expected
        .insert("HTTP_PROXY".to_string(), Some(proxy_endpoint.clone()));
    _env.expected
        .insert("http_proxy".to_string(), Some(proxy_endpoint.clone()));
    let request = get_request(&format!("{}/no-scheme-fallback", target.url), env_options());

    let result = run(&request).await;
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(result.body, "direct");
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
    _env.assert_unchanged();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_proxy_is_used_when_scheme_proxy_is_absent() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_proxy_server(
        "/unused",
        Arc::new(Mutex::new(Vec::new())),
        proxy_accepts.clone(),
    )
    .await;
    std::env::set_var("ALL_PROXY", &proxy.url);
    let request = get_request(&format!("{}/all-proxy", target.url), env_options());

    let result = run(&request).await;

    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.body, "proxied");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_method_disables_environment_proxy_even_with_a_cached_client() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_proxy_server(
        "/unused",
        Arc::new(Mutex::new(Vec::new())),
        proxy_accepts.clone(),
    )
    .await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    let request = get_request(&format!("{}/cgi", target.url), env_options());

    let proxied = run(&request).await;
    std::env::set_var("REQUEST_METHOD", "GET");
    let direct = run(&request).await;

    assert!(proxied.error.is_none(), "{:?}", proxied.error);
    assert_eq!(proxied.body, "proxied");
    assert!(direct.error.is_none(), "{:?}", direct.error);
    assert_eq!(direct.body, "direct");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cached_client_bounds_idle_connections_per_host() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    const MAX_IDLE_PER_HOST: usize = 8;
    const CONNECTIONS: usize = MAX_IDLE_PER_HOST + 1;
    let accepts = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(AtomicUsize::new(0));
    let responded = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicUsize::new(0));
    let target = spawn_idle_pool_probe(
        CONNECTIONS,
        accepts.clone(),
        requests.clone(),
        responded.clone(),
        closed.clone(),
    )
    .await;
    // Each test owns a runtime; use a unique client key instead of another test's cached pool.
    let request = get_request(
        &target.url,
        RequestOptions {
            redirect: Some(RedirectMode::Manual),
            ..options()
        },
    );
    let mut requests_to_send = JoinSet::new();

    for _ in 0..CONNECTIONS {
        let request = request.clone();
        requests_to_send.spawn(async move { run(&request).await });
    }
    let mut results = Vec::with_capacity(CONNECTIONS);
    while let Some(result) = requests_to_send.join_next().await {
        results.push(result.unwrap());
    }
    let failures = results
        .iter()
        .filter(|result| result.error.is_some())
        .collect::<Vec<_>>();
    assert!(
        failures.is_empty(),
        "{failures:?}; accepted {}/{CONNECTIONS}, requests {}/{CONNECTIONS}, responded {}/{CONNECTIONS}",
        accepts.load(Ordering::SeqCst),
        requests.load(Ordering::SeqCst),
        responded.load(Ordering::SeqCst),
    );
    assert_eq!(accepts.load(Ordering::SeqCst), CONNECTIONS);
    assert_eq!(requests.load(Ordering::SeqCst), CONNECTIONS);
    assert_eq!(responded.load(Ordering::SeqCst), CONNECTIONS);

    let required_closures = CONNECTIONS - MAX_IDLE_PER_HOST;
    let observed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let count = closed.load(Ordering::SeqCst);
            if count >= required_closures {
                break count;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| closed.load(Ordering::SeqCst));
    assert!(
        observed >= required_closures,
        "only {observed}/{CONNECTIONS} excess idle connections closed"
    );
    assert!(observed <= CONNECTIONS - 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn cached_client_allows_100_simultaneous_requests() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    const REQUESTS: usize = 100;
    let accepts = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let target = spawn_concurrent_barrier_server(REQUESTS, accepts.clone(), recorded.clone()).await;
    let request = get_request(&target.url, options());
    let mut requests = JoinSet::new();

    for _ in 0..REQUESTS {
        let request = request.clone();
        requests.spawn(async move { run(&request).await });
    }
    let mut completed = 0usize;
    while let Some(result) = requests.join_next().await {
        let result = result.unwrap();
        assert!(result.error.is_none(), "{result:?}");
        assert_eq!(result.body, "direct");
        completed += 1;
    }

    assert_eq!(completed, REQUESTS);
    assert_eq!(accepts.load(Ordering::SeqCst), REQUESTS);
    let recorded = recorded.lock().await;
    assert_eq!(recorded.len(), REQUESTS, "{recorded:?}");
    assert!(recorded.iter().all(|request| request == "GET / HTTP/1.1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_proxy_failure_never_falls_back_directly() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy = spawn_proxy_server(
        "/always-fails",
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(AtomicUsize::new(0)),
    )
    .await;
    let request = get_request(
        &format!("{}/always-fails", target.url),
        RequestOptions {
            proxy: Some(proxy.url.clone()),
            ..options()
        },
    );

    let result = run(&request).await;

    assert!(
        result.error.is_some(),
        "explicit proxy failure must remain an error"
    );
    assert_eq!(target_accepts.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicit_unsupported_proxy_scheme_never_connects_directly() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let mut request = get_request(
        &format!("{}/unsupported-proxy", target.url),
        RequestOptions {
            proxy: Some("ftp://127.0.0.1:9".to_string()),
            ..options()
        },
    );
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(result.error.is_some(), "{result:?}");
    assert_eq!(target_accepts.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_body_failure_never_resends_post_directly() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_truncated_proxy(proxy_accepts.clone()).await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    let mut request = get_request(&format!("{}/truncated", target.url), env_options());
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(result.error.is_some(), "{:?}", result);
    assert_eq!(result.status, Some(200));
    assert!(result
        .headers_json
        .as_deref()
        .is_some_and(|headers| headers.contains("x-proxy")));
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_reset_before_response_headers_never_resends_post() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy_requests = Arc::new(Mutex::new(Vec::new()));
    let proxy =
        spawn_reset_after_request_proxy(proxy_accepts.clone(), proxy_requests.clone()).await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    let mut request = get_request(&format!("{}/reset", target.url), env_options());
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(result.error.is_some(), "{result:?}");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 0);
    let requests = proxy_requests.lock().await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0], format!("POST {}/reset HTTP/1.1", target.url));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_reset_before_response_headers_never_resends_post() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target_requests = Arc::new(Mutex::new(Vec::new()));
    let target = spawn_recorded_failure_then_keepalive(
        target_accepts.clone(),
        target_requests.clone(),
        true,
    )
    .await;
    let mut request = get_request(&format!("{}/reset", target.url), options());
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(result.error.is_some(), "{result:?}");
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
    let requests = target_requests.lock().await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0], "POST /reset HTTP/1.1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_falls_back_directly_when_proxy_connection_was_never_established() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let _env = ProxyEnvGuard::new(Some(&proxy_url));
    let mut request = get_request(&format!("{}/connect-refused", target.url), env_options());
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(result.body, "direct");
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idempotent_request_still_retries_a_connection_reset() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_recorded_failure_then_keepalive(
        target_accepts.clone(),
        Arc::new(Mutex::new(Vec::new())),
        true,
    )
    .await;

    let result = run(&get_request(&format!("{}/reset", target.url), options())).await;

    assert_eq!(target_accepts.load(Ordering::SeqCst), 2, "{result:?}");
    assert!(result.error.is_none(), "{result:?}");
    assert_eq!(result.body, "direct");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_proxy_direct_failure_is_not_retried_as_proxy_fallback() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_invalid_then_keepalive(target_accepts.clone()).await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy = spawn_proxy_server(
        "/unused",
        Arc::new(Mutex::new(Vec::new())),
        proxy_accepts.clone(),
    )
    .await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    std::env::set_var("NO_PROXY", "127.0.0.1");
    let request = get_request(&format!("{}/direct", target.url), env_options());

    let result = run(&request).await;

    assert!(result.error.is_some(), "{:?}", result);
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 0);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_redirect_failure_never_resends_original_post_directly() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target_requests = Arc::new(Mutex::new(Vec::new()));
    let target = spawn_recorded_failure_then_keepalive(
        target_accepts.clone(),
        target_requests.clone(),
        false,
    )
    .await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy =
        spawn_redirect_proxy(format!("{}/redirected", target.url), proxy_accepts.clone()).await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    std::env::set_var("NO_PROXY", "127.0.0.1");
    let localhost_target = target.url.replacen("127.0.0.1", "localhost", 1);
    let mut request = get_request(&format!("{localhost_target}/start"), env_options());
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(result.error.is_some(), "{result:?}");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
    let requests = target_requests.lock().await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0], "POST /redirected HTTP/1.1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_redirect_connection_close_never_resends_post() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_recorded_failure_then_keepalive(
        target_accepts.clone(),
        Arc::new(Mutex::new(Vec::new())),
        true,
    )
    .await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy =
        spawn_redirect_proxy(format!("{}/redirected", target.url), proxy_accepts.clone()).await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    std::env::set_var("NO_PROXY", "127.0.0.1");
    let localhost_target = target.url.replacen("127.0.0.1", "localhost", 1);
    let mut request = get_request(&format!("{localhost_target}/start"), env_options());
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(result.error.is_some(), "{result:?}");
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_redirect_timeout_never_resends_original_post_directly() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let original_accepts = Arc::new(AtomicUsize::new(0));
    let original_requests = Arc::new(Mutex::new(Vec::new()));
    let original = spawn_hanging_target(
        "localhost:0",
        "localhost",
        original_accepts.clone(),
        original_requests.clone(),
    )
    .await;
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target_requests = Arc::new(Mutex::new(Vec::new()));
    let target = spawn_hanging_target(
        "127.0.0.1:0",
        "127.0.0.1",
        target_accepts.clone(),
        target_requests.clone(),
    )
    .await;
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy =
        spawn_redirect_proxy(format!("{}/redirected", target.url), proxy_accepts.clone()).await;
    let _env = ProxyEnvGuard::new(Some(&proxy.url));
    std::env::set_var("NO_PROXY", "127.0.0.1");
    let mut request = get_request(
        &format!("{}/start", original.url),
        RequestOptions {
            timeout_ms: Some(200),
            ..env_options()
        },
    );
    request.method = "POST".to_string();
    request.body = Some("payload".to_string());

    let result = run(&request).await;

    assert!(
        result
            .error
            .as_deref()
            .is_some_and(|error| error.contains("超时")),
        "{result:?}"
    );
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 1);
    assert_eq!(
        original_accepts.load(Ordering::SeqCst),
        0,
        "{original_requests:?}"
    );
    let requests = target_requests.lock().await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0], "POST /redirected HTTP/1.1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn identical_request_options_reuse_the_http_client() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", accepts.clone()).await;
    let request = get_request(&target.url, options());

    let first = run(&request).await;
    let second = run(&request).await;

    assert!(first.error.is_none());
    assert!(second.error.is_none());
    assert_eq!(accepts.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_verification_options_do_not_share_cached_clients() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_tls_keepalive_server("tls-ok", accepts.clone()).await;

    for _ in 0..2 {
        let verified = run(&get_request(
            &target.url,
            RequestOptions {
                insecure: Some(false),
                ..options()
            },
        ))
        .await;
        assert!(verified.error.is_some(), "{:?}", verified);
        assert_eq!(verified.status, None);
    }

    let insecure = run(&get_request(
        &target.url,
        RequestOptions {
            insecure: Some(true),
            ..options()
        },
    ))
    .await;
    assert!(insecure.error.is_none(), "{:?}", insecure.error);
    assert_eq!(insecure.status, Some(200));
    assert_eq!(insecure.body, "tls-ok");

    let verified_after_insecure = run(&get_request(
        &target.url,
        RequestOptions {
            insecure: Some(false),
            ..options()
        },
    ))
    .await;
    assert!(verified_after_insecure.error.is_some());
    assert_eq!(accepts.load(Ordering::SeqCst), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redirect_options_do_not_share_cached_clients() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_redirect_server(accepts.clone()).await;

    let tls_verified = run(&get_request(
        &format!("{}/final", target.url),
        RequestOptions {
            insecure: Some(false),
            ..options()
        },
    ))
    .await;
    let tls_insecure = run(&get_request(
        &format!("{}/final", target.url),
        RequestOptions {
            insecure: Some(true),
            ..options()
        },
    ))
    .await;
    assert!(tls_verified.error.is_none());
    assert!(tls_insecure.error.is_none());
    assert_eq!(accepts.load(Ordering::SeqCst), 2);

    let redirect_request = get_request(
        &format!("{}/redirect", target.url),
        RequestOptions {
            insecure: Some(false),
            ..options()
        },
    );
    let followed = run(&redirect_request).await;
    let manual = run(&get_request(
        &format!("{}/redirect", target.url),
        RequestOptions {
            insecure: Some(false),
            redirect: Some(RedirectMode::Manual),
            ..options()
        },
    ))
    .await;
    assert_eq!(followed.status, Some(200));
    assert_eq!(followed.body, "final");
    assert_eq!(manual.status, Some(302));
    assert_eq!(accepts.load(Ordering::SeqCst), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redirect_policy_preserves_method_body_and_hop_limit() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let target = spawn_redirect_semantics_server(requests.clone()).await;

    for status in ["301", "302", "303", "307", "308"] {
        let mut request = get_request(&format!("{}/{status}", target.url), options());
        request.method = "POST".to_string();
        request.body = Some("payload".to_string());
        let result = run(&request).await;
        assert!(result.error.is_none(), "{status}: {:?}", result.error);
        assert_eq!(result.status, Some(200));
        assert_eq!(result.body, "final");
    }

    let before_limit = requests.lock().await.len();
    let mut looping = get_request(&format!("{}/loop", target.url), options());
    looping.method = "POST".to_string();
    looping.body = Some("payload".to_string());
    let limited = run(&looping).await;
    assert!(limited.error.is_some(), "{limited:?}");
    assert!(
        limited
            .error
            .as_deref()
            .is_some_and(|error| error.contains("too many redirects")),
        "{limited:?}"
    );

    let requests = requests.lock().await;
    let mut final_requests: Vec<_> = requests
        .iter()
        .filter(|request| request.contains(" /final "))
        .cloned()
        .collect();
    final_requests.sort();
    let mut expected = vec![
        "GET /final ".to_string(),
        "GET /final ".to_string(),
        "GET /final ".to_string(),
        "POST /final payload".to_string(),
        "POST /final payload".to_string(),
    ];
    expected.sort();
    assert_eq!(final_requests, expected);
    assert_eq!(
        requests[before_limit..]
            .iter()
            .filter(|request| request.contains(" /loop "))
            .count(),
        11
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_authorization_is_part_of_the_client_cache_key() {
    let _lock = PROXY_ENV_LOCK.lock().await;
    let _env = ProxyEnvGuard::new(None);
    let target_accepts = Arc::new(AtomicUsize::new(0));
    let target = spawn_keepalive_server("direct", target_accepts.clone()).await;
    let seen_authorization = Arc::new(Mutex::new(Vec::new()));
    let proxy_accepts = Arc::new(AtomicUsize::new(0));
    let proxy =
        spawn_proxy_server("/unused", seen_authorization.clone(), proxy_accepts.clone()).await;

    for authorization in ["Bearer one", "Bearer two"] {
        let result = run(&get_request(
            &format!("{}/task", target.url),
            RequestOptions {
                proxy: Some(proxy.url.clone()),
                proxy_authorization: Some(authorization.to_string()),
                ..options()
            },
        ))
        .await;
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(result.body, "proxied");
    }

    assert_eq!(
        *seen_authorization.lock().await,
        vec!["Bearer one", "Bearer two"]
    );
    assert_eq!(proxy_accepts.load(Ordering::SeqCst), 2);
    assert_eq!(target_accepts.load(Ordering::SeqCst), 0);
}
