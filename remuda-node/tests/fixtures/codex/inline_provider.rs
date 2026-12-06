use serde_json::{json, Value};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub struct Provider {
    pub root: PathBuf,
    address: SocketAddr,
    inputs: Arc<Mutex<Vec<Value>>>,
    worker: Option<JoinHandle<()>>,
}

impl Provider {
    pub fn start(root: PathBuf) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        fs::create_dir(&root).unwrap();
        let inputs = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&inputs);
        let worker = thread::spawn(move || {
            for connection in listener.incoming() {
                let mut stream = connection.unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                if let Ok(false) = exchange(&mut stream, &received) {
                    break;
                }
            }
        });
        Self {
            root,
            address,
            inputs,
            worker: Some(worker),
        }
    }

    pub fn configure(&self, project: &Path) {
        let port = self.address.port();
        let project = serde_json::to_string(project.to_str().unwrap()).unwrap();
        fs::write(
            self.root.join("config.toml"),
            format!(
                r#"model = "inline-fixture"
model_provider = "fixture"
approval_policy = "never"
sandbox_mode = "read-only"
[projects.{project}]
trust_level = "trusted"
[model_providers.fixture]
name = "Local Fixture"
base_url = "http://127.0.0.1:{port}/v1"
env_key = "REMUDA_INLINE_FIXTURE_KEY"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
"#,
            ),
        )
        .unwrap();
    }

    pub fn count_user_input(&self, body: &str, suffix: &str) -> usize {
        self.inputs
            .lock()
            .unwrap()
            .iter()
            .filter(|request| {
                request["input"]
                    .as_array()
                    .and_then(|inputs| inputs.iter().rfind(|item| item["role"] == "user"))
                    .and_then(|item| item["content"].as_array())
                    .is_some_and(|parts| {
                        parts.iter().any(|part| {
                            part["text"].as_str().is_some_and(|text| {
                                if suffix.is_empty() {
                                    text.contains(body)
                                } else {
                                    text.split_once("\n\nmessage from user at ").is_some_and(
                                        |(actual, footer)| {
                                            actual == body && footer.ends_with(suffix)
                                        },
                                    )
                                }
                            })
                        })
                    })
            })
            .count()
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        if let Ok(mut stream) = TcpStream::connect(self.address) {
            let _ = stream.write_all(b"STOP\r\n");
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn exchange(stream: &mut TcpStream, inputs: &Mutex<Vec<Value>>) -> io::Result<bool> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.trim_end() == "STOP" {
        return Ok(false);
    }
    let post = line.starts_with("POST ");
    let mut length = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((_, value)) = line
            .split_once(':')
            .filter(|(name, _)| name.eq_ignore_ascii_case("Content-Length"))
        {
            length = value.trim().parse().map_err(io::Error::other)?;
        }
    }
    let (kind, body) = if post {
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let request = serde_json::from_slice(&body).map_err(io::Error::other)?;
        inputs.lock().unwrap().push(request);
        ("text/event-stream", events())
    } else {
        ("application/json", r#"{"object":"list","data":[]}"#.into())
    };
    write!(
        reader.into_inner(),
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    )?;
    Ok(true)
}

fn events() -> String {
    let item = json!({
        "id": "msg_fixture", "type": "message", "role": "assistant", "status": "completed",
        "content": [{"type": "output_text", "text": "Isolated fixture response.", "annotations": []}]
    });
    let response = json!({
        "id": "resp_fixture", "object": "response", "created_at": 0,
        "model": "inline-fixture", "status": "completed", "output": [item]
    });
    let mut started = response.clone();
    started["status"] = json!("in_progress");
    started["output"] = json!([]);
    let mut streaming = item.clone();
    streaming["status"] = json!("in_progress");
    streaming["content"] = json!([]);
    [
        json!({"type": "response.created", "response": started}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": streaming}),
        json!({"type": "response.output_text.delta", "item_id": "msg_fixture",
               "output_index": 0, "content_index": 0, "delta": "Isolated fixture response."}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": response}),
    ]
    .iter()
    .map(|event| {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
    })
    .collect()
}
