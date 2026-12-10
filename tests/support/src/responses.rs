use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub enum MockResponse {
    Json(Value),
    Events(Vec<Value>),
}

pub struct MockResponses {
    address: SocketAddr,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<Vec<Value>>>>,
}

impl MockResponses {
    pub fn start(responses: Vec<MockResponse>) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (stream, _) = listener.accept()?;
                if stop.load(Ordering::Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "缺少预期的请求",
                    ));
                }
                requests.push(exchange(stream, response)?);
            }
            Ok(requests)
        });
        Ok(Self {
            address,
            stopping,
            worker: Some(worker),
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    pub fn finish(mut self) -> io::Result<Vec<Value>> {
        self.stop()
    }

    fn stop(&mut self) -> io::Result<Vec<Value>> {
        self.stopping.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        self.worker
            .take()
            .expect("mock Responses 只结束一次")
            .join()
            .map_err(|_| io::Error::other("mock Responses 线程失败"))?
    }
}

impl Drop for MockResponses {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.stop();
        }
    }
}

fn exchange(mut stream: TcpStream, response: MockResponse) -> io::Result<Value> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut request = BufReader::new(&stream);
    let mut headers = String::new();
    let mut length = None;
    request.by_ref().take(8192).read_line(&mut headers)?;
    if headers.split_whitespace().take(2).collect::<Vec<_>>() != ["POST", "/v1/responses"] {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "意外的请求路由"));
    }

    for _ in 0..64 {
        headers.clear();
        request.by_ref().take(8192).read_line(&mut headers)?;
        if headers == "\r\n" {
            break;
        }
        if let Some((name, value)) = headers.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length
        .filter(|length| *length <= 1024 * 1024 && headers == "\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "请求长度无效"))?;
    let mut body = vec![0; length];
    request.read_exact(&mut body)?;
    let value = serde_json::from_slice(&body)?;

    let (content_type, body) = match response {
        MockResponse::Json(value) => ("application/json", value.to_string()),
        MockResponse::Events(events) => {
            let mut body = String::new();
            for event in events {
                body.push_str(&format!("data: {event}\n\n"));
            }
            ("text/event-stream", body)
        }
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    )?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn records_the_request_and_returns_the_response() {
        let server = MockResponses::start(vec![MockResponse::Events(vec![
            json!({"type":"response.completed"}),
        ])])
        .unwrap();
        let mut client = TcpStream::connect(server.address).unwrap();
        client
            .write_all(b"POST /v1/responses HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}")
            .unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        assert!(reply.contains("Content-Type: text/event-stream"));
        assert!(reply.contains("data: {\"type\":\"response.completed\"}\n\n"));
        assert_eq!(server.finish().unwrap(), vec![json!({})]);
    }
}
