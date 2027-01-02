//! Führt PowerShell auf einem Windows-Rechner aus (WinRM, [MS-WSMV]).
//!
//! Über HTTPS schützt TLS die Nachrichten, über HTTP die NTLM-Sitzung selbst.

use crate::ntlm::{self, Session};
use crate::rollout::Credential;
use crate::trust::{self, dial};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bastion_core::random;
use std::io::{BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

pub struct WinRm {
    stream: BufReader<Box<dyn Stream>>,
    host: String,
    scheme: &'static str,
    port: u16,
    user: String,
    password: String,
    /// Nur über HTTP: verschlüsselt die Nachrichten.
    session: Option<Session>,
    signed_in: bool,
    deadline: Instant,
}

pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

struct Answer {
    status: u16,
    challenge: Option<Vec<u8>>,
    kind: String,
    body: Vec<u8>,
}

/// Bietet der Rechner WinRM über HTTPS mit einem Zertifikat an, dem dieser
/// Server vertraut? Sonst könnte er die Anmeldung an einen anderen
/// weiterreichen.
pub fn trusted(host: &str) -> bool {
    trust::tls(host, 5986, Duration::from_secs(4), false).is_ok()
}

const SHELL: &str = "http://schemas.microsoft.com/wbem/wsman/1/windows/shell";
const TRANSFER: &str = "http://schemas.xmlsoap.org/ws/2004/09/transfer";
const BOUNDARY: &str = "Encrypted Boundary";

impl WinRm {
    pub fn connect(host: &str, c: &Credential, limit: Duration) -> Result<Self> {
        // Eine Antwort lässt höchstens 20 s auf sich warten, siehe OperationTimeout
        let wait = Duration::from_secs(60);
        let tls = |any| trust::tls(host, 5986, Duration::from_secs(4), any);
        let secure = |s: trust::TlsStream| -> Result<(Box<dyn Stream>, _, _)> {
            s.sock.set_read_timeout(Some(wait))?;
            Ok((Box::new(s), "https", 5986))
        };
        // Ohne vertrauenswürdiges Zertifikat ist 5985 die bessere Wahl: Dort
        // verschlüsselt die Anmeldung selbst, was übertragen wird.
        let (stream, scheme, port): (Box<dyn Stream>, _, _) = match tls(false) {
            Ok(s) => secure(s)?,
            Err(_) => match dial(host, 5985, Duration::from_secs(10)) {
                Ok(s) => {
                    s.set_read_timeout(Some(wait))?;
                    s.set_write_timeout(Some(wait))?;
                    (Box::new(s), "http", 5985)
                }
                Err(e) => tls(true).map_or(Err(e), secure)?,
            },
        };
        Ok(Self {
            stream: BufReader::new(stream),
            host: host.to_owned(),
            scheme,
            port,
            user: c.user.clone(),
            password: c.secret.clone(),
            session: None,
            signed_in: false,
            deadline: Instant::now() + limit,
        })
    }

    fn exchange(&mut self, auth: Option<&[u8]>, kind: &str, body: &[u8]) -> Result<Answer> {
        let auth = auth.map(|a| format!("Authorization: Negotiate {}\r\n", STANDARD.encode(a))).unwrap_or_default();
        let head = format!(
            "POST /wsman HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: Bastion\r\nConnection: Keep-Alive\r\n{auth}Content-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            self.host,
            self.port,
            body.len()
        );
        let out = self.stream.get_mut();
        out.write_all(head.as_bytes())?;
        out.write_all(body)?;
        out.flush()?;
        self.read_answer()
    }

    fn line(&mut self) -> Result<String> {
        let mut line = String::new();
        (&mut self.stream).take(64 << 10).read_line(&mut line)?;
        ensure!(line.ends_with('\n'), "Verbindung vom Rechner beendet");
        Ok(line.trim_end().to_owned())
    }

    fn read_answer(&mut self) -> Result<Answer> {
        let first = self.line()?;
        let status = first.split(' ').nth(1).and_then(|s| s.parse().ok()).with_context(|| format!("keine HTTP-Antwort: {first}"))?;
        let mut a = Answer { status, challenge: None, kind: String::new(), body: vec![] };
        let (mut len, mut chunked) = (0u64, false);
        loop {
            let line = self.line()?;
            let Some((name, value)) = line.split_once(':') else { break };
            let value = value.trim();
            match &*name.to_lowercase() {
                "content-length" => len = value.parse()?,
                "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
                "content-type" => a.kind = value.to_owned(),
                "www-authenticate" => {
                    if let Some(c) = value.strip_prefix("Negotiate ") {
                        a.challenge = Some(STANDARD.decode(c)?);
                    }
                }
                _ => {}
            }
        }
        loop {
            if chunked {
                len = u64::from_str_radix(self.line()?.split(';').next().unwrap_or(""), 16)?;
            }
            ensure!(a.body.len() as u64 + len <= 64 << 20, "Antwort zu groß");
            let got = (&mut self.stream).take(len).read_to_end(&mut a.body)?;
            ensure!(got as u64 == len, "Verbindung vom Rechner beendet");
            if !chunked {
                return Ok(a);
            }
            self.line()?;
            if len == 0 {
                return Ok(a);
            }
        }
    }

    /// Verpackt eine Nachricht für die Sitzung.
    fn pack(session: Option<&mut Session>, xml: &str) -> (String, Vec<u8>) {
        let Some(s) = session else { return ("application/soap+xml;charset=UTF-8".into(), xml.as_bytes().to_vec()) };
        let (mac, data) = s.seal(xml.as_bytes());
        let head = format!(
            "--{BOUNDARY}\r\n\tContent-Type: application/HTTP-SPNEGO-session-encrypted\r\n\tOriginalContent: type=application/soap+xml;charset=UTF-8;Length={}\r\n--{BOUNDARY}\r\n\tContent-Type: application/octet-stream\r\n",
            xml.len()
        );
        let body = [head.as_bytes(), &16u32.to_le_bytes(), &mac, &data, format!("--{BOUNDARY}--\r\n").as_bytes()].concat();
        (format!("multipart/encrypted;protocol=\"application/HTTP-SPNEGO-session-encrypted\";boundary=\"{BOUNDARY}\""), body)
    }

    fn unpack(&mut self, a: Answer) -> Result<String> {
        let body = match &mut self.session {
            Some(s) if a.kind.starts_with("multipart/encrypted") => {
                let mark = b"application/octet-stream\r\n";
                let at = a.body.windows(mark.len()).position(|w| w == mark).context("Antwort ohne Inhalt")? + mark.len();
                let end = a.body.len().checked_sub(BOUNDARY.len() + 6).context("Antwort ohne Inhalt")?;
                let data = a.body.get(at + 4..end).filter(|d| d.len() >= 16).context("Antwort ohne Inhalt")?;
                s.open(&data[..16], &data[16..])?
            }
            // Unverschlüsselt darf hier nur eine Fehlerseite kommen
            Some(_) if a.status == 200 => bail!("Antwort ist nicht verschlüsselt"),
            _ => a.body,
        };
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    fn send(&mut self, xml: &str) -> Result<String> {
        ensure!(Instant::now() < self.deadline, "Zeitüberschreitung bei der Ausführung");
        let mut name = None;
        let mut a = if self.signed_in {
            let (kind, body) = Self::pack(self.session.as_mut(), xml);
            self.exchange(None, &kind, &body)?
        } else {
            let first = ntlm::negotiate();
            let a = self.exchange(Some(&first), "application/soap+xml;charset=UTF-8", b"")?;
            let c = a.challenge.with_context(|| format!("Der Rechner bietet keine Anmeldung mit NTLM an (HTTP {})", a.status))?;
            name = ntlm::computer(&c);
            let (third, mut session) = ntlm::authenticate(&first, &c, &self.user, &self.password)?;
            let secure = self.scheme == "https";
            let (kind, body) = Self::pack(if secure { None } else { Some(&mut session) }, xml);
            let a = self.exchange(Some(&third), &kind, &body)?;
            self.signed_in = true;
            self.session = (!secure).then_some(session);
            a
        };
        if a.status == 401 {
            let name = name.unwrap_or_else(|| self.host.clone());
            bail!("{name} lehnt das Konto „{}“ ab. Name oder Passwort stimmt nicht, oder es darf WinRM nicht benutzen", self.user);
        }
        let status = a.status;
        a.challenge = None;
        let text = self.unpack(a)?;
        if status != 200 {
            // Nach 20 s ohne Ausgabe fragt man einfach noch einmal
            if text.contains("2150858793") {
                return Ok(String::new());
            }
            let why = inner(&text, "f:Message").or_else(|| inner(&text, "s:Text")).unwrap_or_default();
            bail!("HTTP {status} {}", strip(&why));
        }
        Ok(text)
    }

    fn envelope(&self, action: &str, shell: &str, options: &str, body: &str) -> Result<String> {
        let mut id = random::<16>()?.map(|b| format!("{b:02x}")).concat();
        [20, 16, 12, 8].iter().for_each(|i| id.insert(*i, '-'));
        let select = if shell.is_empty() {
            String::new()
        } else {
            format!("<w:SelectorSet><w:Selector Name=\"ShellId\">{shell}</w:Selector></w:SelectorSet>")
        };
        Ok(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:a=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" xmlns:w=\"http://schemas.dmtf.org/wbem/wsman/1/wsman.xsd\" xmlns:p=\"http://schemas.microsoft.com/wbem/wsman/1/wsman.xsd\" xmlns:rsp=\"{SHELL}\"><s:Header><a:To>{}://{}:{}/wsman</a:To><a:ReplyTo><a:Address s:mustUnderstand=\"true\">http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</a:Address></a:ReplyTo><w:MaxEnvelopeSize s:mustUnderstand=\"true\">153600</w:MaxEnvelopeSize><a:MessageID>uuid:{id}</a:MessageID><w:Locale xml:lang=\"en-US\" s:mustUnderstand=\"false\"/><p:DataLocale xml:lang=\"en-US\" s:mustUnderstand=\"false\"/><w:OperationTimeout>PT20S</w:OperationTimeout><w:ResourceURI s:mustUnderstand=\"true\">{SHELL}/cmd</w:ResourceURI><a:Action s:mustUnderstand=\"true\">{action}</a:Action>{select}{options}</s:Header><s:Body>{body}</s:Body></s:Envelope>",
            self.scheme, self.host, self.port
        ))
    }

    fn call(&mut self, action: &str, shell: &str, options: &str, body: &str) -> Result<String> {
        let xml = self.envelope(action, shell, options, body)?;
        self.send(&xml)
    }

    pub fn powershell(&mut self, script: &str) -> Result<Output> {
        // Ohne die Fortschrittsanzeige, sie käme als Fehlertext
        let script = format!("$ProgressPreference='SilentlyContinue'\n{script}");
        let code = STANDARD.encode(script.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
        let options = "<w:OptionSet><w:Option Name=\"WINRS_NOPROFILE\">TRUE</w:Option><w:Option Name=\"WINRS_CODEPAGE\">65001</w:Option></w:OptionSet>";
        let body = "<rsp:Shell><rsp:InputStreams>stdin</rsp:InputStreams><rsp:OutputStreams>stdout stderr</rsp:OutputStreams></rsp:Shell>";
        let r = self.call(&format!("{TRANSFER}/Create"), "", options, body)?;
        let shell = inner(&r, "rsp:ShellId").context("Der Rechner hat keine Shell geöffnet")?;
        let out = self.run(&shell, &code);
        let _ = self.call(&format!("{TRANSFER}/Delete"), &shell, "", "");
        out
    }

    fn run(&mut self, shell: &str, code: &str) -> Result<Output> {
        let body = format!(
            "<rsp:CommandLine><rsp:Command>powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {code}</rsp:Command></rsp:CommandLine>"
        );
        let options = "<w:OptionSet><w:Option Name=\"WINRS_SKIP_CMD_SHELL\">TRUE</w:Option></w:OptionSet>";
        let r = self.call(&format!("{SHELL}/Command"), shell, options, &body)?;
        let id = inner(&r, "rsp:CommandId").context("Der Rechner hat den Befehl nicht gestartet")?;
        let body = format!("<rsp:Receive><rsp:DesiredStream CommandId=\"{id}\">stdout stderr</rsp:DesiredStream></rsp:Receive>");
        let (mut out, mut err) = (vec![], vec![]);
        let code = loop {
            let r = self.call(&format!("{SHELL}/Receive"), shell, "", &body)?;
            for part in r.split("<rsp:Stream ").skip(1) {
                let Some((head, rest)) = part.split_once('>') else { continue };
                if head.ends_with('/') {
                    continue;
                }
                let data = STANDARD.decode(rest.split('<').next().unwrap_or("").trim())?;
                if head.contains("\"stdout\"") { out.extend(data) } else { err.extend(data) }
            }
            if r.contains("CommandState/Done") {
                break inner(&r, "rsp:ExitCode").and_then(|c| c.parse().ok()).unwrap_or(0);
            }
        };
        let end = format!("<rsp:Signal CommandId=\"{id}\"><rsp:Code>{SHELL}/signal/terminate</rsp:Code></rsp:Signal>");
        let _ = self.call(&format!("{SHELL}/Signal"), shell, "", &end);
        let text = |b: Vec<u8>| String::from_utf8_lossy(&b).trim().to_owned();
        Ok(Output { stdout: text(out), stderr: errors(&text(err)), code })
    }
}

/// Inhalt des ersten Elements mit diesem Namen.
fn inner(xml: &str, name: &str) -> Option<String> {
    let at = xml.find(&format!("<{name}")).map(|i| i + name.len() + 1)?;
    let (_, rest) = xml[at..].split_once('>')?;
    Some(rest.split(&format!("</{name}>")).next()?.to_owned())
}

fn strip(xml: &str) -> String {
    let text: String = xml.split('<').map(|p| p.split_once('>').map_or(p, |x| x.1)).collect();
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&").trim().to_owned()
}

/// PowerShell schreibt Fehler als XML, wenn niemand zusieht.
fn errors(text: &str) -> String {
    let Some(xml) = text.strip_prefix("#< CLIXML") else { return text.to_owned() };
    let lines = xml.split("<S S=\"Error\">").skip(1).filter_map(|p| p.split("</S>").next());
    strip(&lines.collect::<String>().replace("_x000D__x000A_", "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_answers() {
        assert_eq!(inner("<a><rsp:ShellId x=\"1\">AB-1</rsp:ShellId></a>", "rsp:ShellId").unwrap(), "AB-1");
        assert_eq!(inner("<a/>", "rsp:ShellId"), None);
        assert_eq!(errors("#< CLIXML\r\n<Objs><S S=\"Error\">a &lt;b_x000D__x000A_</S><S S=\"Error\">c</S></Objs>"), "a <b\nc");
        assert_eq!(errors("normal"), "normal");
    }
}
