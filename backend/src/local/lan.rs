//! "Other devices on my network": https straight from this computer with a certificate of the install's own
//! certificate authority (CA), which each device trusts once (docs/OPERATIONS.md "Other devices on the network").
//! The CA is made per install, its key never leaves the data folder (0600), and it is name-constrained: it can
//! only vouch for this computer's names and private network addresses, never for another website.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use axum::extract::connect_info::Connected;
use axum::http::header;
use axum::response::{Html, IntoResponse, Redirect};
use axum::routing::get;
use axum::serve::IncomingStream;
use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints, SerialNumber,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::net::TcpStream;
use tokio_rustls::rustls::{self, ServerConfig};
use tokio_rustls::server::TlsStream;

use super::{create_private_dir, write_private};
use crate::crypto;

/// Private IPv4 ranges (RFC 1918, link-local, carrier-grade NAT as Tailscale uses): the only addresses the CA
/// may sign.
const PRIVATE_V4: [([u8; 4], [u8; 4]); 5] = [
    ([10, 0, 0, 0], [255, 0, 0, 0]),
    ([172, 16, 0, 0], [255, 240, 0, 0]),
    ([192, 168, 0, 0], [255, 255, 0, 0]),
    ([169, 254, 0, 0], [255, 255, 0, 0]),
    ([100, 64, 0, 0], [255, 192, 0, 0]),
];

fn private_v4(ip: Ipv4Addr) -> bool {
    PRIVATE_V4.iter().any(|(net, mask)| ip.octets().iter().zip(mask).zip(net).all(|((b, m), n)| b & m == *n))
}

/// This computer's name as other devices look it up (`<name>.local`): the first label of the host name in
/// lowercase letters, digits and hyphens.
pub fn host_label(hostname: &str) -> Option<String> {
    let label = hostname.split('.').next()?.to_ascii_lowercase();
    let valid = (1..=63).contains(&label.len())
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label != "localhost";
    valid.then_some(label)
}

/// How other devices reach this computer: its name and its address on the local network.
#[derive(Clone, Debug, PartialEq)]
pub struct Lan {
    pub host: String,
    pub ip: Option<Ipv4Addr>,
}

impl Lan {
    /// `None` when the host name cannot be a DNS label.
    pub fn detect() -> Option<Self> {
        let host = host_label(&hostname::get().ok()?.to_string_lossy())?;
        Some(Self { host, ip: lan_ip() })
    }

    /// The address with the name: the one passkeys belong to.
    pub fn url(&self, port: u16) -> String {
        format!("https://{}.local:{port}", self.host)
    }

    /// The address by number, for devices that cannot look up `.local` names (no passkeys there).
    pub fn ip_url(&self, port: u16) -> Option<String> {
        self.ip.map(|ip| format!("https://{ip}:{port}"))
    }

    /// The plain http page where devices get the CA (one port above the app).
    pub fn page_url(&self, port: u16) -> String {
        let host = self.ip.map(|ip| ip.to_string()).unwrap_or_else(|| format!("{}.local", self.host));
        format!("http://{host}:{}/", port.saturating_add(1))
    }

    /// The names in the server certificate. Never the bare host label: a name constraint `dev` would let the
    /// CA vouch for every `*.dev` website.
    pub fn names(&self) -> Vec<String> {
        let mut names = vec![format!("{}.local", self.host)];
        names.extend(self.ip.map(|ip| ip.to_string()));
        names
    }
}

/// The address the OS would use towards the internet (a UDP "connection" sends nothing), if it is private.
fn lan_ip() -> Option<Ipv4Addr> {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?; // TEST-NET-1: only picks the route
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if private_v4(ip) => Some(ip),
        _ => None,
    }
}

/// `AB:CD:…`, as certificate dialogs show it.
pub fn fingerprint(der: &[u8]) -> String {
    crypto::sha256(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// What the certificates in `lan/` were made for.
#[derive(Default, Serialize, Deserialize)]
struct State {
    ca_host: String,
    names: Vec<String>,
    not_after: i64,
}

impl State {
    fn load(dir: &Path) -> Self {
        std::fs::read(dir.join("state.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self, dir: &Path) -> io::Result<()> {
        write_private(&dir.join("state.json"), &serde_json::to_vec(self).map_err(io::Error::other)?)
    }
}

fn serial() -> SerialNumber {
    let mut bytes = crypto::random_bytes::<16>();
    bytes[0] &= 0x7f; // a positive number
    SerialNumber::from_slice(&bytes)
}

fn other(e: rcgen::Error) -> io::Error {
    io::Error::other(e.to_string())
}

/// The CA's name and limits. Rebuilt from its key when signing, so the name is derived from the key.
fn ca_params(host: &str, key: &KeyPair) -> CertificateParams {
    let mut p = CertificateParams::default();
    let id = &crypto::hex(&crypto::sha256(key.public_key_raw()))[..8];
    p.distinguished_name = DistinguishedName::new();
    p.distinguished_name.push(DnType::CommonName, format!("Fiscenvo on {host} ({id})"));
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let names = [GeneralSubtree::DnsName(format!("{host}.local"))];
    let nets = PRIVATE_V4.map(|(net, mask)| GeneralSubtree::IpAddress(CidrSubnet::V4(net, mask)));
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: names.into_iter().chain(nets).collect(),
        excluded_subtrees: vec![],
    });
    p
}

/// The install's CA certificate (DER) and key, made on first use, and again when the computer's name changed
/// (its certificates may only name this computer; devices then trust the new one).
fn ca(dir: &Path, host: &str) -> io::Result<(Vec<u8>, KeyPair)> {
    let lan = dir.join("lan");
    create_private_dir(&lan)?;
    if State::load(&lan).ca_host == host
        && let (Ok(der), Ok(pem)) = (std::fs::read(lan.join("ca.crt")), std::fs::read_to_string(lan.join("ca.key")))
        && let Ok(key) = KeyPair::from_pem(&pem)
    {
        return Ok((der, key));
    }
    let key = KeyPair::generate().map_err(other)?;
    let mut params = ca_params(host, &key);
    let now = OffsetDateTime::now_utc();
    (params.not_before, params.not_after) = (now - time::Duration::days(1), now + time::Duration::days(3650));
    params.serial_number = Some(serial());
    let cert = params.self_signed(&key).map_err(other)?;
    write_private(&lan.join("ca.key"), key.serialize_pem().as_bytes())?;
    write_private(&lan.join("ca.crt"), cert.der())?;
    // A new CA: the server certificate is made again too.
    State { ca_host: host.into(), ..State::default() }.save(&lan)?;
    tracing::info!("local mode: new certificate authority for {host}, fingerprint {}", fingerprint(cert.der()));
    Ok((cert.der().to_vec(), key))
}

/// One request at a time makes or reads `lan/`: two making the CA at once could leave one's key with the
/// other's certificate.
static FILES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The CA certificate (DER) for this computer's name, made if needed.
pub fn ca_cert(dir: &Path, host: &str) -> io::Result<Vec<u8>> {
    let _files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    Ok(ca(dir, host)?.0)
}

/// The TLS setup for other devices: a server certificate for `lan.names()` signed by the install's CA, made
/// again when the names change (another network address) or within 30 days of its end. Returns it with the
/// CA certificate.
pub fn tls(dir: &Path, lan: &Lan) -> io::Result<(Arc<ServerConfig>, Vec<u8>)> {
    let _files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let (ca_der, ca_key) = ca(dir, &lan.host)?;
    let path = dir.join("lan");
    let names = lan.names();
    let mut state = State::load(&path);
    let now = OffsetDateTime::now_utc();
    let current = (state.names == names && state.not_after > (now + time::Duration::days(30)).unix_timestamp())
        .then(|| {
            Some((std::fs::read(path.join("server.crt")).ok()?, std::fs::read_to_string(path.join("server.key")).ok()?))
        })
        .flatten()
        .and_then(|(der, pem)| Some((der, KeyPair::from_pem(&pem).ok()?)));
    let (der, key) = match current {
        Some(both) => both,
        None => {
            let mut p = CertificateParams::new(names.clone()).map_err(other)?;
            p.distinguished_name = DistinguishedName::new();
            p.distinguished_name.push(DnType::CommonName, format!("{}.local", lan.host));
            p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            p.use_authority_key_identifier_extension = true;
            // 397 days: within what Apple and the CA/Browser Forum allow for a server certificate.
            (p.not_before, p.not_after) = (now - time::Duration::days(1), now + time::Duration::days(397));
            p.serial_number = Some(serial());
            let key = KeyPair::generate().map_err(other)?;
            let issuer = Issuer::new(ca_params(&lan.host, &ca_key), &ca_key);
            let cert = p.signed_by(&key, &issuer).map_err(other)?;
            write_private(&path.join("server.key"), key.serialize_pem().as_bytes())?;
            write_private(&path.join("server.crt"), cert.der())?;
            (state.names, state.not_after) = (names, p.not_after.unix_timestamp());
            state.save(&path)?;
            (cert.der().to_vec(), key)
        }
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(vec![der.into()], rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()))
        .map_err(io::Error::other)?;
    // The server speaks HTTP/1.1 (axum without its http2 feature).
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((Arc::new(config), ca_der))
}

/// Handshakes in progress at once. Further connections wait in the system's queue, so a flood of idle
/// sockets cannot use up the process's file handles (256 by default on macOS), which the database needs too.
const HANDSHAKES: usize = 64;

/// Accepts TLS connections from the network. Handshakes run side by side (up to `HANDSHAKES`), each within
/// 10 seconds, so a client that never finishes one holds up nobody else for long.
pub struct TlsListener {
    incoming: tokio::sync::mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    addr: SocketAddr,
    accepting: tokio::task::JoinHandle<()>,
}

impl TlsListener {
    pub fn new(tcp: tokio::net::TcpListener, config: Arc<ServerConfig>) -> io::Result<Self> {
        let addr = tcp.local_addr()?;
        let (tx, incoming) = tokio::sync::mpsc::channel(64);
        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        let slots = Arc::new(tokio::sync::Semaphore::new(HANDSHAKES));
        let accepting = tokio::spawn(async move {
            loop {
                let Ok(slot) = slots.clone().acquire_owned().await else { return };
                let Ok((stream, peer)) = tcp.accept().await else {
                    tokio::time::sleep(Duration::from_millis(50)).await; // e.g. out of file handles
                    continue;
                };
                let (acceptor, tx) = (acceptor.clone(), tx.clone());
                tokio::spawn(async move {
                    let handshake = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await;
                    drop(slot);
                    if let Ok(Ok(tls)) = handshake {
                        let _ = tx.send((tls, peer)).await;
                    }
                });
            }
        });
        Ok(Self { incoming, addr, accepting })
    }
}

impl Drop for TlsListener {
    /// Frees the port when the server stops (it may listen again at once with a new setting).
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

/// The client address of a TLS connection.
#[derive(Clone, Copy, Debug)]
pub struct Peer(pub SocketAddr);

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = Peer;

    async fn accept(&mut self) -> (Self::Io, Peer) {
        match self.incoming.recv().await {
            Some((io, addr)) => (io, Peer(addr)),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Peer> {
        Ok(Peer(self.addr))
    }
}

impl Connected<IncomingStream<'_, TlsListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, TlsListener>) -> Self {
        *stream.remote_addr()
    }
}

/// The app behind `TlsListener`: handlers read the client address as `ConnectInfo<SocketAddr>`, as behind a
/// plain listener.
pub fn tls_app(app: Router) -> Router {
    app.layer(axum::middleware::map_request(
        |ConnectInfo(Peer(addr)): ConnectInfo<Peer>, mut req: axum::extract::Request| async move {
            req.extensions_mut().insert(ConnectInfo(addr));
            req
        },
    ))
}

/// The page other devices open first, over plain http because they do not trust the CA yet: the CA
/// certificate, its fingerprint to compare with the one in Settings, and how to install it. Nothing secret.
pub fn ca_page(ca_der: Vec<u8>, app_url: &str) -> Router {
    let page = PAGE.replace("{url}", app_url).replace("{fp}", &fingerprint(&ca_der));
    let page = move || {
        let page = page.clone();
        async move {
            let headers = [
                (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (header::X_FRAME_OPTIONS, "DENY"),
                (header::REFERRER_POLICY, "no-referrer"),
            ];
            (headers, Html(page))
        }
    };
    let cert = move || {
        let der = ca_der.clone();
        async move {
            let headers = [
                (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"fiscenvo-ca.crt\""),
            ];
            (headers, der).into_response()
        }
    };
    Router::new().route("/", get(page)).route("/fiscenvo-ca.crt", get(cert)).fallback(|| async { Redirect::to("/") })
}

const PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Fiscenvo: trust this computer</title>
<style>
body{font:16px/1.5 system-ui,sans-serif;max-width:42rem;margin:2rem auto;padding:0 1rem;color:#111;background:#fff}
.fp{font-family:ui-monospace,monospace;word-break:break-all;background:#f1f3f5;padding:.75rem;border-radius:.5rem}
.btn{display:inline-block;background:#0b5cad;color:#fff;padding:.6rem 1rem;border-radius:.5rem;text-decoration:none}
li{margin:.4rem 0}code{font-size:.9em}hr{margin:2rem 0}
</style></head><body>
<h1>Open Fiscenvo on this device</h1>
<p>Fiscenvo runs on a computer on your network. Its connection is protected by a certificate that computer made.
Install that certificate on this device once, then open <a href="{url}">{url}</a>.</p>
<p><a class="btn" href="/fiscenvo-ca.crt" download>Download the certificate</a></p>
<p>Before you trust it, check that its SHA-256 fingerprint is exactly the one shown in Fiscenvo on that computer
(Settings, Preferences, Who can open Fiscenvo):</p>
<p class="fp">{fp}</p>
<ul>
<li><b>iPhone, iPad</b> (in Safari): download, then Settings, General, VPN &amp; Device Management: install the profile.
Then Settings, General, About, Certificate Trust Settings: turn on full trust for it.</li>
<li><b>Android</b>: Settings, Security, More security settings, Install from device storage, CA certificate: choose the file.</li>
<li><b>Mac</b>: open the file, add it to the login keychain, then in Keychain Access open it, Trust: Always Trust.</li>
<li><b>Windows</b>: open the file, Install Certificate, Current User, Place all certificates in the following store:
Trusted Root Certification Authorities.</li>
<li><b>Firefox</b> keeps its own list: Settings, Privacy &amp; Security, Certificates, View Certificates, Authorities,
Import, and tick Trust this CA to identify websites.</li>
<li><b>Linux</b> (Chrome): <code>certutil -d sql:$HOME/.pki/nssdb -A -t C,, -n Fiscenvo -i fiscenvo-ca.crt</code>
(package libnss3-tools).</li>
</ul>
<p>This certificate can only vouch for that computer's own name and for addresses on private networks, never
for other websites. Remove it when you stop using Fiscenvo from this device.</p>
<hr>
<div dir="rtl" lang="ar">
<h1>افتح Fiscenvo على هذا الجهاز</h1>
<p>يعمل Fiscenvo على جهاز كمبيوتر في شبكتك، واتصاله محمي بشهادة أنشأها ذلك الجهاز. ثبّت هذه الشهادة على هذا الجهاز مرة
واحدة، ثم افتح <a href="{url}" dir="ltr">{url}</a>.</p>
<p><a class="btn" href="/fiscenvo-ca.crt" download>تنزيل الشهادة</a></p>
<p>قبل أن تثق بها، تأكد أن بصمة SHA-256 الخاصة بها مطابقة تمامًا للبصمة المعروضة في Fiscenvo على ذلك الجهاز
(الإعدادات، التفضيلات، من يمكنه فتح Fiscenvo):</p>
<p class="fp" dir="ltr">{fp}</p>
<ul>
<li><b>iPhone وiPad</b> (في Safari): نزّل الملف، ثم الإعدادات، عام، إدارة الشبكة الافتراضية والجهاز: ثبّت الملف التعريفي. ثم
الإعدادات، عام، حول، إعدادات الثقة بالشهادات: فعّل الثقة الكاملة بها.</li>
<li><b>Android</b>: الإعدادات، الأمان، إعدادات أمان إضافية، التثبيت من مساحة تخزين الجهاز، شهادة CA: اختر الملف.</li>
<li><b>Mac</b>: افتح الملف وأضفه إلى سلسلة مفاتيح تسجيل الدخول، ثم افتحه في تطبيق Keychain Access واختر الثقة: الوثوق دائمًا.</li>
<li><b>Windows</b>: افتح الملف، تثبيت الشهادة، المستخدم الحالي، ضع كل الشهادات في المخزن التالي: جهات الإصدار الجذرية
الموثوق بها.</li>
<li><b>Firefox</b> له قائمته الخاصة: الإعدادات، الخصوصية والأمان، الشهادات، عرض الشهادات، الهيئات، استيراد، ثم اختر
الوثوق بهذه الهيئة لتعريف المواقع.</li>
</ul>
<p>لا تستطيع هذه الشهادة أن تضمن إلا اسم ذلك الجهاز نفسه وعناوين الشبكات الخاصة، ولا تضمن أي موقع آخر. احذفها عندما
تتوقف عن استخدام Fiscenvo من هذا الجهاز.</p>
</div>
</body></html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_and_private_addresses() {
        assert_eq!(host_label("Aishas-MacBook-Pro.local").as_deref(), Some("aishas-macbook-pro"));
        assert_eq!(host_label("DESKTOP-7Q2B").as_deref(), Some("desktop-7q2b"));
        assert_eq!(host_label("office.example.ae").as_deref(), Some("office"));
        for bad in ["", "localhost", "-x", "x-", "aisha's mac", &"a".repeat(64)] {
            assert_eq!(host_label(bad), None, "{bad}");
        }
        for ip in ["10.1.2.3", "172.16.0.1", "172.31.255.254", "192.168.1.20", "169.254.3.4", "100.101.102.103"] {
            assert!(private_v4(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "192.169.0.1", "100.128.0.1", "127.0.0.1"] {
            assert!(!private_v4(ip.parse().unwrap()), "{ip}");
        }
        let lan = Lan { host: "office".into(), ip: Some(Ipv4Addr::new(192, 168, 1, 20)) };
        assert_eq!(lan.names(), ["office.local", "192.168.1.20"]);
        assert_eq!(lan.url(23_456), "https://office.local:23456");
        assert_eq!(lan.ip_url(23_456).as_deref(), Some("https://192.168.1.20:23456"));
        assert_eq!(lan.page_url(23_456), "http://192.168.1.20:23457/");
        assert_eq!(Lan { ip: None, ..lan }.page_url(23_456), "http://office.local:23457/");
    }

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls::RootCertStore;
    use tokio_rustls::rustls::client::WebPkiServerVerifier;
    use tokio_rustls::rustls::client::danger::ServerCertVerifier;
    use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};

    fn office(ip: [u8; 4]) -> Lan {
        Lan { host: "office".into(), ip: Some(Ipv4Addr::from(ip)) }
    }

    fn verifier(ca: &[u8]) -> Arc<WebPkiServerVerifier> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.to_vec())).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider).build().unwrap()
    }

    fn check(ca: &[u8], leaf: &[u8], name: &str) -> Result<(), rustls::Error> {
        let name = ServerName::try_from(name.to_string()).unwrap();
        verifier(ca)
            .verify_server_cert(&CertificateDer::from(leaf.to_vec()), &[], &name, &[], UnixTime::now())
            .map(|_| ())
    }

    #[test]
    fn the_install_ca_signs_only_this_computer() {
        let dir = std::env::temp_dir().join(format!("einv-lan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (_, ca) = tls(&dir, &office([192, 168, 1, 20])).unwrap();
        let leaf = std::fs::read(dir.join("lan/server.crt")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for f in ["ca.key", "server.key", "ca.crt", "state.json"] {
                let mode = std::fs::metadata(dir.join("lan").join(f)).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "{f}");
            }
        }
        // Devices that trust the CA accept the server at its name and its address.
        for name in ["office.local", "192.168.1.20"] {
            check(&ca, &leaf, name).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        assert!(check(&ca, &leaf, "books.example.ae").is_err());
        assert!(check(&ca, &leaf, "office").is_err(), "the bare label is not a name of this computer");

        // The same names: the same certificates. Another address: a new server certificate, the same CA.
        let (_, again) = tls(&dir, &office([192, 168, 1, 20])).unwrap();
        assert_eq!(
            (again.as_slice(), std::fs::read(dir.join("lan/server.crt")).unwrap()),
            (ca.as_slice(), leaf.clone())
        );
        let (_, moved) = tls(&dir, &office([10, 0, 0, 7])).unwrap();
        let new_leaf = std::fs::read(dir.join("lan/server.crt")).unwrap();
        assert_eq!(moved, ca);
        assert_ne!(new_leaf, leaf);
        check(&ca, &new_leaf, "10.0.0.7").unwrap();
        assert!(check(&ca, &new_leaf, "192.168.1.20").is_err(), "the old address is gone");

        // A stolen CA key still cannot vouch for another website or a public address: name constraints.
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join("lan/ca.key")).unwrap()).unwrap();
        let issuer = Issuer::new(ca_params("office", &key), &key);
        for name in ["books.example.ae", "8.8.8.8", "evil.local"] {
            let mut p = CertificateParams::new(vec![name.to_string()]).unwrap();
            p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            let forged = p.signed_by(&KeyPair::generate().unwrap(), &issuer).unwrap();
            let err = check(&ca, forged.der(), name).expect_err(name);
            assert!(
                format!("{err:?}").contains("NameConstraint") || format!("{err:?}").contains("Name"),
                "{name}: {err:?}"
            );
        }

        // Another computer name: a new CA (its constraints name the computer).
        let (_, renamed) = tls(&dir, &Lan { host: "laptop".into(), ip: None }).unwrap();
        assert_ne!(renamed, ca);

        // A computer named like a top-level domain: its CA still vouches for nothing under that domain.
        let (_, dev) = tls(&dir, &Lan { host: "dev".into(), ip: None }).unwrap();
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join("lan/ca.key")).unwrap()).unwrap();
        let issuer = Issuer::new(ca_params("dev", &key), &key);
        for name in ["web.dev", "dev"] {
            let mut p = CertificateParams::new(vec![name.to_string()]).unwrap();
            p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
            let forged = p.signed_by(&KeyPair::generate().unwrap(), &issuer).unwrap();
            assert!(check(&dev, forged.der(), name).is_err(), "{name}");
        }
        check(&dev, &std::fs::read(dir.join("lan/server.crt")).unwrap(), "dev.local").unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_ca_is_made_once_when_asked_at_once() {
        let dir = std::env::temp_dir().join(format!("einv-lan-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let made: Vec<Vec<u8>> = std::thread::scope(|s| {
            let asks: Vec<_> = (0..8).map(|_| s.spawn(|| ca_cert(&dir, "office").unwrap())).collect();
            asks.into_iter().map(|a| a.join().unwrap()).collect()
        });
        assert!(made.iter().all(|der| *der == made[0]), "one CA");
        // Its key on disk is the one in its certificate.
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join("lan/ca.key")).unwrap()).unwrap();
        let cert = std::fs::read(dir.join("lan/ca.crt")).unwrap();
        assert_eq!(cert, made[0]);
        assert!(cert.windows(key.public_key_raw().len()).any(|w| w == key.public_key_raw()));
        let names: Vec<_> = std::fs::read_dir(dir.join("lan")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(names.iter().all(|n| !n.to_string_lossy().ends_with(".tmp")), "{names:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn https_for_the_network() {
        let dir = std::env::temp_dir().join(format!("einv-lan-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (config, ca) = tls(&dir, &office([192, 168, 1, 20])).unwrap();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        // Handlers see the client address as behind a plain listener.
        let app = Router::new()
            .route("/", get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }));
        let listener = TlsListener::new(tcp, config).unwrap();
        tokio::spawn(axum::serve(listener, tls_app(app).into_make_service_with_connect_info::<Peer>()).into_future());

        // A connection that never says hello holds up nobody.
        let _idle = TcpStream::connect(addr).await.unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca.clone())).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let stream = TcpStream::connect(addr).await.unwrap();
        let name = ServerName::try_from("office.local").unwrap();
        let mut tls =
            tokio::time::timeout(Duration::from_secs(5), connector.connect(name, stream)).await.unwrap().unwrap();
        tls.write_all(b"GET / HTTP/1.1\r\nHost: office.local\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut answer = String::new();
        tls.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200") && answer.ends_with("127.0.0.1"), "{answer}");

        // The plain page: the certificate and its fingerprint, nothing else.
        use tower::ServiceExt;
        let page = ca_page(ca.clone(), "https://office.local:23456");
        let get = |path: &str| axum::http::Request::get(path).body(axum::body::Body::empty()).unwrap();
        let res = page.clone().oneshot(get("/")).await.unwrap();
        assert!(res.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().starts_with("default-src 'none'"));
        let html = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let html = String::from_utf8(html.to_vec()).unwrap();
        assert!(html.contains(&fingerprint(&ca)) && html.contains("https://office.local:23456"));
        let res = page.clone().oneshot(get("/fiscenvo-ca.crt")).await.unwrap();
        assert_eq!(res.headers()[header::CONTENT_TYPE], "application/x-x509-ca-cert");
        assert_eq!(axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap(), ca);
        assert_eq!(page.oneshot(get("/api/me")).await.unwrap().headers()[header::LOCATION], "/");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn handshakes_in_progress_are_bounded() {
        let dir = std::env::temp_dir().join(format!("einv-lan-flood-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (config, ca) = tls(&dir, &office([192, 168, 1, 20])).unwrap();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let app = Router::new().route("/", get(|| async { "ok" }));
        let listener = TlsListener::new(tcp, config).unwrap();
        tokio::spawn(axum::serve(listener, tls_app(app).into_make_service_with_connect_info::<Peer>()).into_future());

        // Idle sockets fill every handshake slot: the next client waits in the system's queue...
        let mut idle = Vec::new();
        for _ in 0..HANDSHAKES {
            idle.push(TcpStream::connect(addr).await.unwrap());
        }
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(ca)).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut waiting = Box::pin(connector.connect(ServerName::try_from("office.local").unwrap(), stream));
        assert!(tokio::time::timeout(Duration::from_millis(500), &mut waiting).await.is_err(), "no free slot");
        // ...and gets one as soon as an idle socket goes away.
        drop(idle.pop());
        tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
