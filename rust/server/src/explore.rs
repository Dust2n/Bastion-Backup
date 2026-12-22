//! Zeigt beim Anlegen eines Plans die Ordner eines Rechners. Die Frage geht
//! mit der Antwort auf die nächste Meldung an den Agent, auch während einer
//! Sicherung. Gespeichert wird davon nichts.

use crate::auth::{Principal, Right, token};
use crate::db::now;
use crate::http::{App, Fail, Reply, Req, blocking, fail, json, ok, split};
use crate::state::{Server, lock};
use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Default)]
pub struct Lists {
    open: HashMap<String, Question>,
    /// Beantwortet der Agent solche Fragen? Ältere tun es nicht.
    able: HashMap<String, bool>,
}

struct Question {
    agent: String,
    path: String,
    sent: bool,
    reply: Option<oneshot::Sender<Value>>,
}

impl Lists {
    pub fn set_able(&mut self, agent: &str, able: bool) {
        self.able.insert(agent.to_owned(), able);
    }

    /// Eine Frage an diesen Agent, jede nur einmal.
    pub fn next(&mut self, agent: &str) -> Option<Value> {
        if self.able.get(agent) != Some(&true) {
            return None;
        }
        let (token, q) = self.open.iter_mut().find(|(_, q)| q.agent == agent && !q.sent)?;
        q.sent = true;
        Some(json!({"token": token, "path": q.path}))
    }
}

/// Vergisst die Frage, auch wenn der Browser vorher aufgibt.
struct Forget(App, String);

impl Drop for Forget {
    fn drop(&mut self) {
        lock(&self.0.lists).open.remove(&self.1);
    }
}

fn ask(s: &Server, r: &Req) -> Result<(String, String, oneshot::Receiver<Value>), Fail> {
    s.admin(r, Right::Admin)?;
    let id = r.param("id");
    let sql = "SELECT hostname,last_seen FROM agents WHERE id=? AND removed=0 AND COALESCE(imported,0)=0 AND COALESCE(proxy,'')=''";
    let Some((name, seen)) = s.db.row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? else {
        return fail(404, "System nicht gefunden");
    };
    if now() - seen >= 120 {
        return fail(409, format!("{name} ist offline"));
    }
    let (tok, (tx, rx)) = (token()?, oneshot::channel());
    {
        let mut l = lock(&s.lists);
        // Noch unbekannt heißt: Server oder Agent ist gerade erst gestartet
        if l.able.get(id) == Some(&false) {
            return fail(409, format!("Der Agent auf {name} ist zu alt dafür. Bitte zuerst aktualisieren."));
        }
        l.open.insert(tok.clone(), Question { agent: id.to_owned(), path: r.query("path").to_owned(), sent: false, reply: Some(tx) });
    }
    s.wake(id);
    Ok((name, tok, rx))
}

pub async fn browse(State(s): State<App>, req: Request) -> Result<Response, Fail> {
    let (req, _) = split(&s, req).await?;
    let s1 = s.clone();
    let (name, tok, rx) = blocking(move || ask(&s1, &req)).await?;
    let _forget = Forget(s, tok);
    match tokio::time::timeout(Duration::from_secs(20), rx).await {
        Ok(Ok(a)) => match a["error"].as_str() {
            Some(e) if !e.is_empty() => fail(400, e),
            _ => json(&a),
        },
        _ => fail(504, format!("{name} antwortet nicht. Bitte später noch einmal versuchen.")),
    }
}

pub fn reply(s: &App, r: &Req, p: &Principal) -> Reply {
    let tx = lock(&s.lists).open.get_mut(r.param("token")).filter(|q| q.agent == p.agent).map(|q| q.reply.take());
    let Some(tx) = tx else { return fail(404, "Anfrage abgelaufen") };
    if let Some(tx) = tx {
        let _ = tx.send(r.json()?);
    }
    ok()
}
