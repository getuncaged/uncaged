//! A local HTTP server for provider tests: it answers each request with the
//! next canned response and keeps the request bodies.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::Value;

#[derive(Default)]
struct Shared {
    responses: Mutex<VecDeque<(u16, String)>>,
    requests: Mutex<Vec<Value>>,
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

    /// The JSON bodies of the requests so far, in order.
    pub fn requests(&self) -> Vec<Value> {
        self.shared.requests.lock().unwrap().clone()
    }
}

async fn answer(State(shared): State<Arc<Shared>>, body: String) -> (StatusCode, String) {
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
    (StatusCode::from_u16(status).unwrap(), body)
}
