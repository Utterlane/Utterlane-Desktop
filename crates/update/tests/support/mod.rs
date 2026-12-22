use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct FixtureRequest {
    pub method: String,
    pub target: String,
    pub headers: BTreeMap<String, String>,
}

impl FixtureRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

#[derive(Clone, Debug)]
pub struct FixtureResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub chunked: bool,
    pub truncate_body: Option<usize>,
    pub declared_length: Option<usize>,
}

impl FixtureResponse {
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
            chunked: false,
            truncate_body: None,
            declared_length: None,
        }
    }

    pub fn json(status: u16, body: &str) -> Self {
        Self::new(
            status,
            vec![("Content-Type".into(), "application/json".into())],
            body.as_bytes().to_vec(),
        )
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn chunked(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body,
            chunked: true,
            truncate_body: None,
            declared_length: None,
        }
    }

    pub fn truncated(mut self, bytes: usize) -> Self {
        self.truncate_body = Some(bytes);
        self
    }

    pub fn declared_length(mut self, length: usize) -> Self {
        self.declared_length = Some(length);
        self
    }
}

pub struct FixtureServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<FixtureRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FixtureServer {
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(&FixtureRequest) -> FixtureResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = requests.clone();
        let thread_stop = stop.clone();
        let handler = Arc::new(handler);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = serve(stream, &handler, &thread_requests);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn requests(&self) -> Vec<FixtureRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve<F>(
    mut stream: TcpStream,
    handler: &Arc<F>,
    requests: &Arc<Mutex<Vec<FixtureRequest>>>,
) -> std::io::Result<()>
where
    F: Fn(&FixtureRequest) -> FixtureResponse,
{
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        data.extend_from_slice(&buffer[..read]);
        if data.windows(4).any(|window| window == b"\r\n\r\n") || data.len() > 64 * 1024 {
            break;
        }
    }
    let header_end = data
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(data.len());
    let text = String::from_utf8_lossy(&data[..header_end]);
    let mut lines = text.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split_whitespace();
    let method = request_line.next().unwrap_or_default().to_owned();
    let target = request_line.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let request = FixtureRequest {
        method,
        target,
        headers,
    };
    requests.lock().unwrap().push(request.clone());
    let response = handler(&request);
    let reason = match response.status {
        200 => "OK",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Status",
    };
    let mut header_text = format!("HTTP/1.1 {} {}\r\nConnection: close\r\n", response.status, reason);
    for (name, value) in &response.headers {
        header_text.push_str(&format!("{name}: {value}\r\n"));
    }
    if response.chunked {
        header_text.push_str("Transfer-Encoding: chunked\r\n\r\n");
        stream.write_all(header_text.as_bytes())?;
        let body = &response.body;
        let limit = response.truncate_body.unwrap_or(body.len()).min(body.len());
        let mut offset = 0usize;
        while offset < limit {
            let end = (offset + 8192).min(limit);
            let chunk = &body[offset..end];
            stream.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())?;
            stream.write_all(chunk)?;
            stream.write_all(b"\r\n")?;
            offset = end;
        }
        if response.truncate_body.is_none() {
            stream.write_all(b"0\r\n\r\n")?;
        }
    } else {
        let declared = response
            .declared_length
            .unwrap_or(response.body.len());
        header_text.push_str(&format!("Content-Length: {declared}\r\n\r\n"));
        stream.write_all(header_text.as_bytes())?;
        let limit = response
            .truncate_body
            .unwrap_or(response.body.len())
            .min(response.body.len());
        stream.write_all(&response.body[..limit])?;
    }
    stream.flush()?;
    Ok(())
}

pub fn test_client(server: &FixtureServer, app_version: &str) -> update::ReleaseClient {
    update::ReleaseClient::new(
        Box::new(update::ReqwestTransport::for_loopback().unwrap()),
        app_version,
        &server.base_url(),
    )
    .unwrap()
}

pub struct LocalRoutedTransport {
    base: String,
    inner: update::ReqwestTransport,
}

impl LocalRoutedTransport {
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            inner: update::ReqwestTransport::for_loopback().unwrap(),
        }
    }

    fn local(&self, request: update::TransportRequest) -> update::TransportRequest {
        let parsed = reqwest::Url::parse(&request.url).unwrap();
        let mut target = format!("{}{}", self.base, parsed.path());
        if let Some(query) = parsed.query() {
            target.push('?');
            target.push_str(query);
        }
        update::TransportRequest {
            url: target,
            headers: request.headers,
            max_bytes: request.max_bytes,
        }
    }
}

impl update::ReleaseTransport for LocalRoutedTransport {
    fn get(
        &self,
        request: update::TransportRequest,
    ) -> Result<update::TransportResponse, update::UpdateError> {
        let local = self.local(request);
        self.inner.get(local)
    }

    fn download(
        &self,
        request: update::TransportRequest,
        sink: &mut dyn Write,
        progress: &mut dyn FnMut(u64, u64),
        cancel: &update::CancelToken,
    ) -> Result<u64, update::UpdateError> {
        let local = self.local(request);
        self.inner.download(local, sink, progress, cancel)
    }
}

pub fn routed_client(server: &FixtureServer, app_version: &str) -> update::ReleaseClient {
    update::ReleaseClient::new(
        Box::new(LocalRoutedTransport::new(&server.base_url())),
        app_version,
        &server.base_url(),
    )
    .unwrap()
}
