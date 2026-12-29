//! A local HTTP server for provider tests: it answers each request with the
//! next canned response and keeps the request bodies.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use serde_json::Value;

#[derive(Default)]
struct Shared {
    responses: Mutex<VecDeque<(u16, String)>>,
    requests: Mutex<Vec<Value>>,
    headers: Mutex<Vec<HeaderMap>>,
}

pub struct FakeServer {
    pub base_url: String,
    shared: Arc<Shared>,
}

impl FakeServer {
    /// Starts a server that answers with `responses` in order (status, body),
    /// then with 500s.
    pub async fn start(responses: Vec<(u16, &str)>) -> Self {
        // As the app does at startup: `reqwest::Client::new` panics without
        // one. An `Err` means another test installed it already.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let shared = Arc::new(Shared {
            responses: Mutex::new(
                responses
                    .into_iter()
                    .map(|(status, body)| (status, body.to_string()))
                    .collect(),
            ),
            requests: Mutex::default(),
            headers: Mutex::default(),
        });
        let app = Router::new().fallback(answer).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            base_url: format!("http://{address}"),
            shared,
        }
    }

    pub fn headers(&self) -> Vec<HeaderMap> {
        self.shared.headers.lock().unwrap().clone()
    }

    /// The JSON bodies of the requests so far, in order.
    pub fn requests(&self) -> Vec<Value> {
        self.shared.requests.lock().unwrap().clone()
    }
}

async fn answer(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    shared.headers.lock().unwrap().push(headers);
    shared
        .requests
        .lock()
        .unwrap()
        .push(serde_json::from_str(&body).unwrap_or(Value::Null));
    let (status, body) = shared
        .responses
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or((500, "no more responses".to_string()));
    let status = StatusCode::from_u16(status).unwrap();
    let mut response_headers = HeaderMap::new();
    if status.is_redirection() {
        response_headers.insert(header::LOCATION, body.parse().unwrap());
    }
    (status, response_headers, body)
}
