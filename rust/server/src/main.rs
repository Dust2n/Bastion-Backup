//! Verwaltungsserver von Bastion.

#[macro_use]
mod logfile;

mod admin;
mod agents;
mod anonym;
mod auth;
mod boottest;
mod certificate;
mod checks;
mod clock;
mod clones;
mod cron;
mod db;
mod deletion;
mod diagnose;
mod directory;
mod disks;
mod events;
mod explore;
mod exports;
mod files;
mod http;
mod imports;
mod iscsi;
mod jobs;
mod lists;
mod lockclock;
mod machines;
mod mail;
mod manual;
mod metrics;
mod monitor;
mod moves;
mod ntlm;
mod plans;
mod pxe;
mod rescue;
mod rescuebackup;
mod restores;
mod rollout;
mod schedule;
mod serverbackup;
mod serverupdate;
mod service;
mod share;
mod snapshots;
mod ssh;
mod state;
mod tasks;
mod trust;
mod vmrestore;
mod vmware;
mod winrm;

use anyhow::{Context, Result, bail};
use auth::Right::{Admin, Files, Operator, Restore, Super, Viewer};
use axum::Router;
use axum::extract::{Extension, Request};
use axum::middleware::{Next, from_fn};
use axum::response::Response;
use axum::routing::{MethodFilter as M, get, post};
use axum_server::Handle;
use axum_server::accept::NoDelayAcceptor;
use axum_server::tls_rustls::RustlsConfig;
use http::{App, Tls, admin as a, agent, agent_chunk, agent_or_restore as either, public, upload};
use state::Server;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Übliches Datenverzeichnis.
pub const DATA: &str = "/var/lib/bastion-server";
/// `tools/release-rust.sh` gibt die Version vor.
pub const VERSION: &str = match option_env!("BASTION_VERSION") {
    Some(v) => v,
    None => "0.0.0-rust",
};

fn routes(s: App) -> Router {
    Router::new()
        // Agents
        .route("/api/agent/enroll", public(M::POST, agents::enroll))
        .route("/api/agent/poll", post(agents::poll))
        .route("/api/agent/goodbye", agent(M::POST, agents::goodbye))
        .route("/api/agent/list/{token}", agent(M::POST, explore::reply))
        .route("/api/agent/jobs/{id}/progress", either(M::POST, agents::progress))
        .route("/api/agent/jobs/{id}/result", either(M::POST, agents::result))
        .route("/api/agent/jobs/{id}/stale", agent(M::POST, agents::stale))
        .route("/api/agent/jobs/{id}/space", agent(M::POST, agents::space_check))
        .route("/api/agent/jobs/{id}/guest", agent(M::GET, vmrestore::guest).merge(agent(M::POST, vmrestore::guest)))
        .route("/api/agent/jobs/{id}/identity", either(M::POST, clones::identity))
        .route("/api/agent/chunks/missing", agent(M::POST, agents::missing))
        .route("/api/agent/chunks/bundle", agent_chunk(M::POST, agents::put_bundle))
        .route("/api/agent/chunks/{id}", agent_chunk(M::PUT, agents::put_chunk).merge(either(M::GET, agents::get_chunk)))
        .route("/api/agent/snapshots", agent(M::POST, agents::post_snapshot))
        .route("/api/agent/snapshots/{id}", either(M::GET, agents::get_snapshot))
        .route("/api/agent/download/{*path}", either(M::GET, agents::download))
        .route("/dl/agents/{*path}", public(M::GET, agents::public_download))
        .route("/api/rescue/info", either(M::GET, vmrestore::info))
        .route("/api/rescue/code", public(M::POST, vmrestore::by_code))
        .route("/api/rescue/login", public(M::POST, vmrestore::login))
        .route("/api/rescue/backup", a(M::POST, Operator, rescuebackup::begin))
        .route("/api/rescue/time", public(M::GET, agents::time))
        // Anmeldung und Übersicht
        .route("/api/login", public(M::POST, auth::login))
        .route("/api/logout", public(M::POST, auth::logout))
        .route("/api/me", a(M::GET, Viewer, auth::me))
        .route("/api/password", a(M::POST, Viewer, auth::password))
        .route("/api/events", get(events::stream))
        .route("/api/dashboard", a(M::GET, Viewer, admin::dashboard))
        .route("/api/stats", a(M::GET, Viewer, admin::stats))
        .route("/api/server/metrics", a(M::GET, Viewer, metrics::show))
        .route("/api/manual", a(M::GET, Viewer, manual::show))
        .route("/api/monitor", public(M::GET, monitor::show))
        // Rechner
        .route("/api/agents", a(M::GET, Viewer, machines::all))
        .route(
            "/api/agents/{id}",
            a(M::GET, Viewer, machines::one).merge(a(M::PATCH, Operator, machines::patch)).merge(a(M::DELETE, Admin, machines::delete)),
        )
        .route("/api/agents/{id}/vms/{vm}", a(M::GET, Viewer, machines::vm))
        .route("/api/agents/{id}/browse", get(explore::browse).post(explore::browse))
        .route("/api/agents/{id}/backup", a(M::POST, Operator, machines::backup))
        .route("/api/agents/{id}/update", a(M::POST, Admin, machines::update))
        .route("/api/agents/{id}/merge", a(M::POST, Admin, machines::merge))
        .route("/api/identity-notices", a(M::GET, Admin, machines::notices))
        .route("/api/agents/{id}/uninstall", a(M::POST, Admin, machines::uninstall))
        .route("/api/vmware", a(M::GET, Viewer, vmware::all).merge(a(M::POST, Admin, vmware::create)))
        .route("/api/vmware/{id}", a(M::PUT, Admin, vmware::update))
        .route("/api/vmware/{id}/confirm", a(M::POST, Admin, vmware::confirm))
        // Pläne und Aufträge
        .route("/api/plan-machines", a(M::GET, Viewer, plans::machines))
        .route("/api/plans", a(M::GET, Viewer, plans::all).merge(a(M::POST, Admin, plans::save)))
        .route("/api/plans/{id}", a(M::PUT, Admin, plans::save).merge(a(M::DELETE, Admin, plans::delete)))
        .route("/api/plans/{id}/move", a(M::POST, Admin, moves::plan))
        .route("/api/plans/{id}/run", a(M::POST, Operator, plans::run))
        .route("/api/jobs", a(M::GET, Viewer, jobs::all))
        .route("/api/jobs/{id}", a(M::GET, Viewer, jobs::one))
        .route("/api/jobs/{id}/retry", a(M::POST, Operator, jobs::retry))
        .route("/api/jobs/{id}/control", a(M::POST, Operator, jobs::control))
        .route("/api/jobs/{id}/cancel", a(M::POST, Files, jobs::cancel))
        .route("/api/restores", a(M::GET, Viewer, restores::all))
        .route("/api/restores.csv", a(M::GET, Viewer, restores::csv))
        // Sicherungen
        .route("/api/snapshots/{id}/ls", a(M::GET, Files, files::list))
        .route("/api/snapshots/{id}/search", a(M::GET, Files, files::search))
        .route("/api/snapshots/{id}/download", a(M::GET, Files, files::fetch))
        .route("/api/snapshots/{id}/export", a(M::POST, Restore, exports::create))
        .route("/api/exports/{token}", a(M::GET, Restore, exports::fetch))
        .route("/api/import-file", upload(M::POST, Admin, exports::import))
        .route("/api/snapshots", a(M::GET, Viewer, snapshots::all))
        .route("/api/snapshots/{id}", a(M::GET, Viewer, snapshots::one).merge(a(M::DELETE, Admin, deletion::delete_snapshot)))
        .route("/api/snapshots/{id}/note", a(M::PUT, Operator, snapshots::note))
        .route("/api/snapshots/{id}/keep", a(M::POST, Operator, snapshots::keep))
        .route("/api/snapshots/{id}/restore", a(M::POST, Files, snapshots::restore_files))
        .route("/api/snapshots/{id}/verify", a(M::POST, Files, snapshots::verify))
        .route("/api/snapshots/{id}/restore-image", a(M::POST, Restore, vmrestore::restore_image))
        .route("/api/snapshots/{id}/restore-vm", a(M::POST, Restore, vmrestore::restore_vm))
        .route("/api/vm-targets", a(M::GET, Viewer, vmrestore::targets))
        .route("/api/boot-tests", a(M::GET, Admin, boottest::show).merge(a(M::POST.or(M::PUT).or(M::DELETE), Admin, boottest::change)))
        .route("/api/boot-tests/list", a(M::GET, Admin, boottest::list))
        .route("/api/import", a(M::POST, Admin, imports::import))
        .route("/api/acronis", a(M::GET, Admin, imports::sources).merge(a(M::POST, Admin, imports::source_create)))
        .route("/api/acronis/{id}", a(M::PUT, Admin, imports::source_update).merge(a(M::DELETE, Admin, imports::source_delete)))
        .route("/api/acronis/{id}/scan", a(M::POST, Admin, imports::source_scan))
        .route("/api/deletion-requests", a(M::GET, Admin, deletion::all).merge(a(M::POST, Admin, deletion::create)))
        .route("/api/deletion-requests/{id}/approve", a(M::POST, Admin, deletion::approve))
        .route("/api/deletion-requests/{id}/reject", a(M::POST, Admin, deletion::reject))
        // Verwaltung
        .route("/api/storages", a(M::GET, Viewer, admin::storages).merge(a(M::POST, Admin, admin::storage_create)))
        .route("/api/iscsi/find", a(M::POST, Admin, iscsi::find))
        .route("/api/iscsi/connect", a(M::POST, Admin, iscsi::connect))
        .route("/api/iscsi/disconnect", a(M::POST, Admin, iscsi::disconnect))
        .route("/api/disks", a(M::GET, Admin, disks::list).merge(a(M::POST, Admin, disks::create)))
        .route("/api/storages/{id}/disk", a(M::POST, Admin, disks::replace))
        .route("/api/storages/browse", a(M::GET, Admin, admin::storage_browse))
        .route("/api/storages/{id}", a(M::PUT, Admin, admin::storage_update).merge(a(M::DELETE, Admin, admin::storage_delete)))
        .route("/api/tokens", a(M::GET, Admin, admin::tokens).merge(a(M::POST, Admin, admin::token_create)))
        .route("/api/tokens/{hash}", a(M::DELETE, Admin, admin::token_delete))
        .route("/api/install-info", a(M::GET, Viewer, admin::install_info))
        .route("/api/agent-binaries/rescan", a(M::POST, Admin, admin::rescan))
        .route("/api/settings", a(M::GET, Admin, admin::settings).merge(a(M::PUT, Admin, admin::settings_save)))
        .route(
            "/api/settings/web-certificate",
            a(M::GET, Admin, certificate::show).merge(a(M::POST, Admin, certificate::save)).merge(a(M::DELETE, Admin, certificate::delete)),
        )
        .route("/api/settings/test-mail", a(M::POST, Admin, mail::test))
        .route("/api/settings/test-directory", a(M::POST, Super, directory::test))
        .route("/api/credentials", a(M::GET, Admin, rollout::credentials).merge(a(M::POST, Admin, rollout::credential_create)))
        .route("/api/credentials/{id}", a(M::DELETE, Admin, rollout::credential_delete))
        .route("/api/discover/ldap", a(M::POST, Admin, directory::discover))
        .route("/api/discover/scan", a(M::POST, Admin, rollout::scan))
        .route("/api/rollouts", a(M::GET, Viewer, rollout::list).merge(a(M::POST, Admin, rollout::create)))
        .route("/api/rollouts/check", a(M::POST, Admin, rollout::check))
        .route("/api/rollouts/connect", a(M::POST, Admin, rollout::connect))
        .route("/api/rollouts/{id}", a(M::DELETE, Admin, rollout::delete))
        .route("/api/rollouts/{id}/retry", a(M::POST, Admin, rollout::retry))
        .route("/api/server-backup", a(M::GET, Admin, serverbackup::show).merge(a(M::PUT, Admin, serverbackup::save)))
        .route("/api/server-backup/run", a(M::POST, Admin, serverbackup::run))
        .route("/api/server-backup/download", a(M::GET, Admin, serverbackup::fetch))
        .route(
            "/api/server-update",
            a(M::GET, Admin, serverupdate::show).merge(upload(M::POST, Super, serverupdate::upload)).merge(a(
                M::DELETE,
                Super,
                serverupdate::discard,
            )),
        )
        .route("/api/server-update/install", a(M::POST, Super, serverupdate::install))
        .route("/api/rescue-status", a(M::GET, Viewer, rescue::status))
        .route("/api/rescue/build", a(M::POST, Admin, rescue::build))
        .route("/api/rescue/kit/{kind}", a(M::GET, Admin, rescue::kit))
        .route("/api/rescue/upload", upload(M::POST, Admin, rescue::upload))
        .route("/api/rescue/file/{name}", a(M::GET, Operator, rescue::fetch))
        .route("/api/users", a(M::GET, Admin, admin::users).merge(a(M::POST, Admin, admin::user_create)))
        .route("/api/users/{id}", a(M::DELETE, Admin, admin::user_delete).merge(a(M::PUT, Super, admin::user_role)))
        .route("/api/audit", a(M::GET, Admin, admin::audit))
        .route("/api/clock", a(M::GET, Admin, clock::show).merge(a(M::PUT, Super, clock::save)))
        .route("/api/diagnose", a(M::GET, Admin, diagnose::fetch))
        .route("/api/maintenance/gc", a(M::POST, Admin, admin::run_clean))
        .route("/api/maintenance/scrub", a(M::POST, Admin, admin::run_scrub))
        .fallback(http::web)
        // Bekannte Adresse, aber hier noch nicht vorhandene Methode
        .method_not_allowed_fallback(http::web)
        .with_state(s)
        .layer(from_fn(log))
}

async fn log(r: Request, next: Next) -> Response {
    let (method, path) = (r.method().clone(), r.uri().path().to_owned());
    let a = next.run(r).await;
    if a.status().is_server_error() {
        log!("{method} {path}: {}", a.status());
    }
    a
}

struct Options {
    data: PathBuf,
    listen: SocketAddr,
    http: Option<SocketAddr>,
    pxe: bool,
}

fn address(s: &str) -> Result<SocketAddr> {
    let s = if s.starts_with(':') { format!("[::]{s}") } else { s.to_owned() };
    s.parse().with_context(|| format!("Adresse \"{s}\" ungültig, Beispiel: 0.0.0.0:8443"))
}

fn options() -> Result<Options> {
    let mut o = Options { data: DATA.into(), listen: address(":8443")?, http: None, pxe: false };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("Wert für {a} fehlt"));
        match a.trim_start_matches('-') {
            "data" => o.data = value()?.into(),
            "listen" => o.listen = address(&value()?)?,
            "http" => o.http = Some(address(&value()?)?),
            "pxe" => o.pxe = true,
            "version" => {
                println!("{VERSION}");
                std::process::exit(0);
            }
            _ => bail!(
                "Verwendung: bastion-server [-data ORDNER] [-listen :8443] [-http 127.0.0.1:8080] [-pxe] [-version]\n        bastion-server restore -from DATEI|SPEICHERORT [-data ORDNER] [-force]\n        bastion-server update -from ORDNER [-data ORDNER] [-exe PROGRAMM] [-no-restart] [-force]\n        bastion-server -install-service [-data ORDNER] [-listen :8443] [-http 127.0.0.1:8080]"
            ),
        }
    }
    Ok(o)
}

/// Wartet auf Strg+C oder das Ende durch den Dienst.
async fn stopped() -> Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        r = tokio::signal::ctrl_c() => r?,
        _ = term.recv() => {}
    }
    Ok(())
}

async fn serve(o: Options) -> Result<()> {
    if let Err(e) = logfile::open(&o.data) {
        eprintln!("server.log: {e}");
    }
    let mut s = Server::open(&o.data, o.listen.port())?;
    (s.pxe, s.ip) = (o.pxe, o.listen.ip());
    rescue::tidy(&s);
    let s = Arc::new(s);
    let app = routes(s.clone());
    let handle = Handle::new();
    let tls = RustlsConfig::from_config(Arc::new(s.tls_config()?));
    let service = |tls| app.clone().layer(Extension(Tls(tls))).into_make_service_with_connect_info::<SocketAddr>();
    let mut servers = tokio::task::JoinSet::new();
    // Ohne NoDelay wartet eine kleine Antwort oft 40 ms auf die Bestätigung der
    // vorigen. Bei der Wiederherstellung ist das jede kleine Datei
    servers.spawn(axum_server::bind_rustls(o.listen, tls).map(|a| a.acceptor(NoDelayAcceptor)).handle(handle.clone()).serve(service(true)));
    if let Some(a) = o.http {
        log!("Zusätzlich unverschlüsseltes HTTP auf {a} (nur hinter einem Reverse-Proxy verwenden)");
        servers.spawn(axum_server::bind(a).acceptor(NoDelayAcceptor).handle(handle.clone()).serve(service(false)));
    }
    pxe::apply(&s);
    log!("Bastion-Server {VERSION} läuft auf {}", s.public_url());
    log!("Zertifikats-Fingerabdruck: {}", s.fingerprint());
    let s1 = s.clone();
    let listening = handle.clone();
    tokio::spawn(async move {
        if listening.listening().await.is_some() {
            serverupdate::started(&s1);
        }
    });

    let s1 = s.clone();
    std::thread::spawn(move || disks::watch(&s1));
    let s1 = s.clone();
    let scheduler = std::thread::spawn(move || schedule::run(&s1));
    tasks::background(&s, "Neue Version", |s| service::after_update(s));
    tasks::background(&s, "VMware-Hosts", vmware::start);
    tasks::background(&s, "Messwerte", |s| metrics::run(s));
    tasks::background(&s, "Übernahme nach Wiederherstellung", |s| {
        let taken = serverbackup::import_newer(s);
        schedule::update_stats(s)?;
        s.index_missing()?;
        taken
    });
    let s1 = s.clone();
    std::thread::spawn(move || {
        for i in 0u64.. {
            if i % 3600 == 0
                && let Err(e) = admin::record_volumes(&s1)
            {
                log!("Speicherverlauf: {e:#}");
            }
            if s1.stopping() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });

    let early = tokio::select! {
        r = stopped() => r,
        r = servers.join_next() => r.context("kein Server")?.map_err(Into::into).and_then(|r| r.map_err(Into::into)),
    };
    // Solange der Server noch antwortet: Auf den Hosts bliebe sonst etwas liegen
    let _ = tokio::task::spawn_blocking(bastion_agent::direct::stop).await;
    s.stop();
    let s1 = s.clone();
    let _ = tokio::task::spawn_blocking(move || pxe::stop(&s1)).await;
    handle.graceful_shutdown(Some(Duration::from_secs(10)));
    while let Some(r) = servers.join_next().await {
        r??;
    }
    // Erst wenn niemand mehr schreibt. Ein stummes NAS hält das Ende nicht auf
    let close = tokio::task::spawn_blocking(move || {
        let _ = scheduler.join();
        s.close_stores();
        disks::park(&s);
    });
    match tokio::time::timeout(Duration::from_secs(30), close).await {
        Ok(r) => r?,
        Err(_) => log!("Ein Speicherort antwortet nicht, der Server beendet sich trotzdem"),
    }
    early
}

fn main() {
    let run = || -> Result<()> {
        let rest = std::env::args().skip(2);
        match std::env::args().nth(1).as_deref() {
            Some("restore") => return serverbackup::restore(rest),
            Some("update") => return service::update(rest),
            Some("install-update") => return serverupdate::perform(rest),
            Some("-install-service" | "--install-service") => return service::install(&rest.collect::<Vec<_>>()),
            _ => {}
        }
        let o = options()?;
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let r = rt.block_on(serve(o));
        rt.shutdown_background();
        r
    };
    if let Err(e) = run() {
        log!("Fehler: {e:#}");
        std::process::exit(1);
    }
}
