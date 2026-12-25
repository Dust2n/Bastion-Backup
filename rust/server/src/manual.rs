//! Das Handbuch, immer passend zur Version und ohne Internet.

use crate::auth::User;
use crate::http::{App, Reply, Req, json};
use anyhow::{Context, Result};
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use serde_json::json;
use std::collections::HashMap;
use std::sync::OnceLock;

const SOURCE: &str = "https://github.com/Dust2n/Bastion-Backup/blob/main/";
const WIKI: &str = include_str!("../../../wiki.md");
const GUIDES: [(&str, &str); 4] = [
    ("WIEDERHERSTELLUNG", include_str!("../../../docs/WIEDERHERSTELLUNG.md")),
    ("HYPERV-CLUSTER", include_str!("../../../docs/HYPERV-CLUSTER.md")),
    ("PROXMOX", include_str!("../../../docs/PROXMOX.md")),
    ("VMWARE", include_str!("../../../docs/VMWARE.md")),
];

pub fn show(_: &App, _: &Req, _: &User) -> Reply {
    static PAGE: OnceLock<String> = OnceLock::new();
    let page = match PAGE.get() {
        Some(p) => p,
        None => {
            let p = page()?;
            PAGE.get_or_init(|| p)
        }
    };
    json(&json!({"html": page}))
}

/// Verbindet Handbuch und Anleitungen zu einer Seite. Titel und Verzeichnis
/// macht die Oberfläche.
fn page() -> Result<String> {
    let wiki = WIKI.replace("\r\n", "\n");
    let (_, body) = wiki.split_once("\n---\n").context("wiki.md: Inhaltsverzeichnis endet nicht mit ---")?;
    let mut out = String::new();
    render(&mut out, body, "");
    for (name, text) in GUIDES {
        let text = text.replace("\r\n", "\n");
        // Die Testberichte am Ende helfen beim Verwalten nicht
        render(&mut out, text.split("\n## Getestet").next().unwrap_or(""), name);
    }
    Ok(out)
}

fn render(out: &mut String, text: &str, guide: &str) {
    let mut events: Vec<Event> = Parser::new_ext(text, Options::ENABLE_TABLES)
        // Rohes HTML hat in den Quellen nichts zu suchen
        .filter(|e| !matches!(e, Event::Html(_) | Event::InlineHtml(_)))
        .collect();
    let (prefix, mut used) = (guide.to_lowercase(), HashMap::new());
    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            Event::Start(Tag::Heading { level, .. }) => {
                let level = *level as usize + usize::from(!guide.is_empty());
                let end = (i..events.len()).find(|j| matches!(events[*j], Event::End(TagEnd::Heading(_)))).unwrap_or(i);
                let title: String =
                    events[i..end].iter().filter_map(|e| if let Event::Text(t) | Event::Code(t) = e { Some(&**t) } else { None }).collect();
                let id = anchor(&title, &prefix, &mut used);
                events[i] = Event::Html(format!("<h{level} id=\"{id}\">").into());
                events[end] = Event::Html(format!("</h{level}>\n").into());
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                let to = link(dest_url, guide);
                let away = if to.starts_with('#') { "" } else { " target=\"_blank\" rel=\"noreferrer\"" };
                let mut safe = String::new();
                for b in to.bytes() {
                    match b {
                        b'&' => safe += "&amp;",
                        b'"' | b'<' | b'>' | 0x80.. => safe += &format!("%{b:02X}"),
                        _ => safe.push(b.into()),
                    }
                }
                events[i] = Event::InlineHtml(format!("<a href=\"{safe}\"{away}>").into());
            }
            Event::End(TagEnd::Link) => events[i] = Event::InlineHtml(CowStr::Borrowed("</a>")),
            _ => {}
        }
        i += 1;
    }
    html::push_html(out, events.into_iter());
}

/// Macht aus einem Verweis zwischen den Dateien einen in der Oberfläche.
fn link(to: &str, mut guide: &str) -> String {
    if to.contains("://") {
        return to.to_owned();
    }
    let (file, anchor) = to.split_once('#').unwrap_or((to, ""));
    if !file.is_empty() {
        let file = match file.strip_prefix("../") {
            Some(f) => f.to_owned(),
            None if guide.is_empty() => file.to_owned(),
            None => format!("docs/{file}"),
        };
        guide = GUIDES.iter().map(|g| g.0).find(|g| file == format!("docs/{g}.md")).unwrap_or("");
        if guide.is_empty() && file != "wiki.md" {
            return format!("{SOURCE}{file}");
        }
    }
    let dash = if guide.is_empty() || anchor.is_empty() { "" } else { "-" };
    format!("#Handbuch/{}{dash}{anchor}", guide.to_lowercase())
}

/// Benennt Überschriften wie GitHub, damit Verweise an beiden Orten gehen. In
/// Anleitungen steht deren Name davor, manche Überschriften gibt es mehrfach.
fn anchor(title: &str, prefix: &str, used: &mut HashMap<String, usize>) -> String {
    let slug: String = title
        .trim()
        .chars()
        .filter(|c| c.is_alphanumeric() || " -_".contains(*c))
        .map(|c| if c == ' ' { '-' } else { c })
        .flat_map(char::to_lowercase)
        .collect();
    let id = match (prefix, used.is_empty()) {
        ("", _) => slug,
        (p, true) => p.to_owned(),
        (p, false) => format!("{p}-{slug}"),
    };
    let n = used.entry(id.clone()).or_default();
    *n += 1;
    if *n > 1 { format!("{id}-{}", *n - 1) } else { id }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Jeder Verweis in der Seite muss auf eine Überschrift zeigen.
    #[test]
    fn links_have_targets() {
        let page = page().unwrap();
        let mut n = 0;
        for part in page.split("href=\"#Handbuch/").skip(1) {
            let to = crate::http::unescape(part.split('"').next().unwrap());
            assert!(page.contains(&format!("id=\"{to}\"")), "{to}");
            n += 1;
        }
        assert!(n > 10 && page.contains("<table>") && !page.contains("Getestet</h"), "{n}");
        assert!(!page.contains("href=\"docs/") && !page.contains(".md#"));
    }

    #[test]
    fn readme_links_have_targets() {
        let page = page().unwrap();
        for (name, text) in [("README.md", include_str!("../../../README.md")), ("README.en.md", include_str!("../../../README.en.md"))] {
            for part in text.split("(wiki.md#").skip(1) {
                let to = part.split(')').next().unwrap();
                assert!(page.contains(&format!("id=\"{to}\"")), "{name}: {to}");
            }
        }
    }

    #[test]
    fn links() {
        assert_eq!(link("docs/PROXMOX.md#ein-ziel", ""), "#Handbuch/proxmox-ein-ziel");
        assert_eq!(link("../wiki.md#x", "PROXMOX"), "#Handbuch/x");
        assert_eq!(link("#x", "PROXMOX"), "#Handbuch/proxmox-x");
        assert_eq!(link("../README.md", "PROXMOX"), format!("{SOURCE}README.md"));
        let mut used = HashMap::new();
        assert_eq!(anchor("Größe & Art", "", &mut used), "größe--art");
        assert_eq!(anchor("Größe & Art", "", &mut used), "größe--art-1");
    }
}
