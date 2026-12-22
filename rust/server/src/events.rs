//! Live-Anzeige der Oberfläche und Geschwindigkeit laufender Aufträge.

use crate::auth::Right;
use crate::http::{App, Fail, blocking, split};
use crate::jobs;
use crate::state::{Server, lock};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;

impl Server {
    pub fn publish(&self, kind: &str, data: &Value) {
        // Fehler heißt nur, dass gerade niemand zusieht
        let _ = self.events.send(Arc::from(json!({"type": kind, "data": data}).to_string()));
    }

    pub fn publish_job(&self, id: i64) {
        if self.events.receiver_count() == 0 {
            return;
        }
        match jobs::query(self, "WHERE j.id=?", &[&id], 1) {
            Ok(j) if !j.is_empty() => self.publish("job", &json!(j[0])),
            Ok(_) => {}
            Err(e) => eprintln!("Auftrag {id}: {e:#}"),
        }
    }
}

/// Server-Sent Events. Der Strom endet spätestens mit der Sitzung.
pub async fn stream(State(s): State<App>, req: Request) -> Result<Response, Fail> {
    let (req, _) = split(&s, req).await?;
    let req = Arc::new(req);
    let check = {
        let s = s.clone();
        move || {
            let (s, req) = (s.clone(), req.clone());
            blocking(move || s.admin(&req, Right::Viewer).map(|_| ()))
        }
    };
    check().await?;
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(16);
    let mut events = s.events.subscribe();
    tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(20));
        ping.tick().await;
        let mut text = "retry: 3000\n\n".to_owned();
        loop {
            // endet auch, wenn der Browser die Verbindung schließt
            if tx.send(text).await.is_err() {
                return;
            }
            text = tokio::select! {
                e = events.recv() => match e {
                    Ok(e) => format!("data: {e}\n\n"),
                    Err(RecvError::Lagged(_)) => String::new(),
                    Err(RecvError::Closed) => return,
                },
                _ = ping.tick() => match check().await {
                    Ok(()) => ": ping\n\n".to_owned(),
                    Err(_) => return,
                },
                () = tx.closed() => return,
            };
        }
    });
    let head = [(header::CONTENT_TYPE, "text/event-stream"), (header::CACHE_CONTROL, "no-store")];
    Ok((head, [("x-accel-buffering", "no")], Body::new(Lines(rx))).into_response())
}

/// Reicht Textstücke als Antwort weiter.
struct Lines(tokio::sync::mpsc::Receiver<String>);

impl axum::body::HttpBody for Lines {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        self.0.poll_recv(cx).map(|t| t.map(|t| Ok(http_body::Frame::data(t.into()))))
    }
}

// ---------- Geschwindigkeit ----------

#[derive(Default)]
pub struct Speeds(Mutex<HashMap<i64, Speed>>);

struct Speed {
    bytes: i64,
    at: Instant,
    /// Bytes je Sekunde, geglättet.
    rate: f64,
    samples: Vec<Sample>,
}

#[derive(Clone, Serialize)]
pub struct Sample {
    at: i64,
    rate: f64,
}

impl Speeds {
    pub fn track(&self, job: i64, bytes: i64) {
        let mut all = lock(&self.0);
        let s = all.entry(job).or_insert_with(|| Speed { bytes, at: Instant::now(), rate: 0.0, samples: vec![] });
        let dt = s.at.elapsed().as_secs_f64();
        if dt < 0.5 {
            return;
        }
        let cur = ((bytes - s.bytes) as f64 / dt).max(0.0);
        s.rate = if s.rate == 0.0 { cur } else { 0.7 * s.rate + 0.3 * cur };
        (s.bytes, s.at) = (bytes, Instant::now());
        if s.samples.len() == 60 {
            s.samples.remove(0);
        }
        s.samples.push(Sample { at: jiff::Timestamp::now().as_millisecond(), rate: s.rate });
    }

    /// Bytes je Sekunde und verbleibende Sekunden, 0 = unbekannt.
    pub fn get(&self, job: i64, bytes: i64, total: i64) -> (f64, i64) {
        match lock(&self.0).get(&job) {
            Some(s) if s.rate > 0.0 && s.at.elapsed() < Duration::from_secs(120) => {
                (s.rate, ((total - bytes).max(0) as f64 / s.rate) as i64)
            }
            _ => (0.0, 0),
        }
    }

    pub fn samples(&self, job: i64) -> Vec<Sample> {
        lock(&self.0).get(&job).map(|s| s.samples.clone()).unwrap_or_default()
    }

    pub fn forget(&self, job: i64) {
        lock(&self.0).remove(&job);
    }
}
