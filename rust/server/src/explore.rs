//! Zeigt beim Anlegen eines Plans und beim Import aus Acronis die Ordner eines
//! Rechners und holt für die Diagnosedaten sein Protokoll. Die Frage geht
//! mit der Antwort auf die nächste Meldung an den Agent, auch während einer
//! Sicherung. Gespeichert wird davon nichts.

use crate::auth::{Principal, Right, token};
use crate::db::now;
use crate::http::{App, Fail, Reply, Req, blocking, fail, json, ok, read_body, split};
use crate::state::{Server, lock};
use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use serde::{Deserialize, Serialize};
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

/// Was der Agent zeigen soll. Zugangsdaten einer Freigabe kommen nur mit POST,
/// eine Adresse stünde im Protokoll eines Proxys.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Folder {
    path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    share_user: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    share_password: String,
    /// Statt eines Ordners das Ende von `agent.log`.
    #[serde(skip_deserializing, skip_serializing_if = "std::ops::Not::not")]
    log: bool,
}

struct Question {
    agent: String,
    folder: Folder,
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
        let mut ask = json!(q.folder);
        ask["token"] = json!(token);
        Some(ask)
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
    let folder = if r.method == Method::POST { r.fields()? } else { Folder { path: r.query("path").to_owned(), ..Folder::default() } };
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
        l.open.insert(tok.clone(), Question { agent: id.to_owned(), folder, sent: false, reply: Some(tx) });
    }
    s.wake(id);
    Ok((name, tok, rx))
}

pub async fn browse(State(s): State<App>, req: Request) -> Result<Response, Fail> {
    let (mut req, body) = split(&s, req).await?;
    read_body(&mut req, body, 64 << 10).await?;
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

/// Die Protokolle dieser Agents, in derselben Reihenfolge, oder der Grund,
/// warum eines fehlt. Wartet höchstens 20 Sekunden auf alle zusammen.
pub fn logs(s: &App, agents: &[&str]) -> Vec<Result<String, &'static str>> {
    const OLD: &str = "Der Agent ist zu alt dafür. Bitte aktualisieren.";
    let ask = |id: &&str| {
        let (tok, (tx, rx)) = (token().map_err(|_| "Anfrage nicht möglich")?, oneshot::channel());
        let mut l = lock(&s.lists);
        if l.able.get(*id) != Some(&true) {
            return Err(OLD);
        }
        let folder = Folder { log: true, ..Folder::default() };
        l.open.insert(tok.clone(), Question { agent: (*id).to_owned(), folder, sent: false, reply: Some(tx) });
        drop(l);
        s.wake(id);
        Ok((Forget(s.clone(), tok), rx))
    };
    let asked: Vec<_> = agents.iter().map(ask).collect();
    let end = tokio::time::Instant::now() + Duration::from_secs(20);
    let wait = async {
        let mut out = vec![];
        for a in asked {
            out.push(match a {
                Err(e) => Err(e),
                Ok((_forget, rx)) => match tokio::time::timeout_at(end, rx).await {
                    // Ein älterer Agent antwortet mit dem Inhalt eines Ordners
                    Ok(Ok(v)) => v["log"].as_str().map(str::to_owned).ok_or(OLD),
                    _ => Err("Der Agent hat nicht geantwortet"),
                },
            });
        }
        out
    };
    tokio::runtime::Handle::current().block_on(wait)
}

pub fn reply(s: &App, r: &Req, p: &Principal) -> Reply {
    let tx = lock(&s.lists).open.get_mut(r.param("token")).filter(|q| q.agent == p.agent).map(|q| q.reply.take());
    let Some(tx) = tx else { return fail(404, "Anfrage abgelaufen") };
    if let Some(tx) = tx {
        let _ = tx.send(r.json()?);
    }
    ok()
}
