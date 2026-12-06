use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub delay: Duration,
}
impl Response {
    pub fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            headers: vec![],
            body: value.to_string(),
            delay: Duration::ZERO,
        }
    }
    pub fn empty() -> Self {
        Self {
            status: 204,
            headers: vec![],
            body: String::new(),
            delay: Duration::ZERO,
        }
    }
}
pub struct Request {
    pub method: String,
    pub path: String,
    /// The raw request line and header lines.
    pub headers: String,
    pub body: Value,
    pub at: Instant,
}

pub async fn server(responses: Vec<Response>) -> (String, tokio::task::JoinHandle<Vec<Request>>) {
    let mut responses = responses.into_iter().peekable();
    server_with(move |_| {
        let response = responses
            .next()
            .expect("Unexpected additional mock request");
        (response, responses.peek().is_none())
    })
    .await
}

pub async fn server_with<F>(mut respond: F) -> (String, tokio::task::JoinHandle<Vec<Request>>)
where
    F: FnMut(&Request) -> (Response, bool) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let at = Instant::now();
            let mut bytes = Vec::new();
            let (header_end, length) = loop {
                let mut buffer = [0; 4096];
                let length = stream.read(&mut buffer).await.unwrap();
                assert!(length > 0);
                bytes.extend_from_slice(&buffer[..length]);
                assert!(bytes.len() <= 256000);
                if let Some(index) = bytes.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..index]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    break (index + 4, length);
                }
            };
            while bytes.len() < header_end + length {
                let mut buffer = [0; 4096];
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buffer[..count]);
            }
            let headers = String::from_utf8_lossy(&bytes[..header_end]);
            let mut first = headers.lines().next().unwrap().split_whitespace();
            let request = Request {
                method: first.next().unwrap().into(),
                path: first.next().unwrap().into(),
                headers: headers.to_string(),
                body: if length == 0 {
                    Value::Null
                } else {
                    serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap()
                },
                at,
            };
            let (response, finished) = respond(&request);
            requests.push(request);
            tokio::time::sleep(response.delay).await;
            let headers = response
                .headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}\r\n"))
                .collect::<String>();
            let output = format!(
                "HTTP/1.1 {} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{}",
                response.status,
                response.body.len(),
                response.body
            );
            let _ = stream.write_all(output.as_bytes()).await;
            if finished {
                break;
            }
        }
        requests
    });
    (endpoint, task)
}
