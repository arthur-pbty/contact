//! Serveur statique Rust, autonome : toutes les pages et les ressources sont dans le binaire.
//! Rust/Axum derrière un reverse proxy HTTPS tel que Caddy.

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::Response,
    routing::{get, post},
    Form, Router,
};
use include_dir::{include_dir, Dir};
use serde::Deserialize;
use std::{
    collections::HashMap,
    env,
    io::Write,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static DIST: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/dist");

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bind = env::var("BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let state = Arc::new(AppState::from_env());
    let app = Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/envoyer", post(envoyer))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(state)
        .fallback(serve_asset);

    println!("Page de contact prête sur http://{addr} (HTTPS à terminer dans Caddy)");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

/// Qualité d'un codage HTTP Accept-Encoding. Ne pas servir Brotli si br;q=0.
fn accepts_encoding(value: &str, encoding: &str) -> bool {
    let mut wildcard: Option<f32> = None;
    for item in value.split(',') {
        let mut pieces = item.trim().split(';');
        let name = pieces.next().unwrap_or("").trim();
        let mut quality: f32 = 1.0;
        for part in pieces {
            if let Some(q) = part.trim().strip_prefix("q=") {
                quality = q.parse::<f32>().unwrap_or(0.0);
            }
        }
        if name.eq_ignore_ascii_case(encoding) {
            return quality > 0.0;
        }
        if name == "*" {
            wildcard = Some(quality);
        }
    }
    wildcard.unwrap_or(0.0) > 0.0
}

fn common_headers(headers: &mut HeaderMap) {
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("strict-origin-when-cross-origin"));
    headers.insert("permissions-policy", HeaderValue::from_static("camera=(), microphone=(), geolocation=()"));
    headers.insert("x-permitted-cross-domain-policies", HeaderValue::from_static("none"));
    headers.insert("content-security-policy", HeaderValue::from_static(CSP));
}

/// Redirection permanente des anciens chemins HTML et des slashs finaux.
fn canonical_redirect(path: &str) -> Option<&'static str> {
    match path {
        "/index.html" => Some("/"),
        "/mentions-legales.html" | "/mentions-legales/" => Some("/mentions-legales"),
        "/confidentialite.html" | "/confidentialite/" => Some("/confidentialite"),
        "/merci.html" | "/merci/" => Some("/merci"),
        "/oups.html" | "/oups/" => Some("/oups"),
        _ => None,
    }
}

fn redirect_to(path: &'static str) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::PERMANENT_REDIRECT;
    response.headers_mut().insert(header::LOCATION, HeaderValue::from_static(path));
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
    common_headers(response.headers_mut());
    response
}

/// Les URLs publiques des pages ne montrent aucune extension .html.
fn public_asset_path(path: &str) -> &str {
    match path {
        "/" => "index.html",
        "/mentions-legales" => "mentions-legales.html",
        "/confidentialite" => "confidentialite.html",
        "/merci" => "merci.html",
        "/oups" => "oups.html",
        _ => path.trim_start_matches('/'),
    }
}

// ---------------------------------------------------------------------------
// Formulaire de contact
// ---------------------------------------------------------------------------

/// Nombre maximal de messages par adresse IP sur la fenêtre glissante.
const MAX_PAR_FENETRE: usize = 5;
const FENETRE: Duration = Duration::from_secs(3600);

struct AppState {
    data_dir: PathBuf,
    allowed_origin: String,
    webhook: Option<String>,
    client: reqwest::Client,
    envois: Mutex<HashMap<String, Vec<Instant>>>,
}

impl AppState {
    fn from_env() -> Self {
        let webhook = env::var("DISCORD_WEBHOOK_URL").ok().filter(|u| u.starts_with("https://"));
        Self {
            data_dir: PathBuf::from(env::var("DATA_DIR").unwrap_or_else(|_| "./data".to_owned())),
            allowed_origin: env::var("ALLOWED_ORIGIN").unwrap_or_else(|_| "https://contact.arthurp.fr".to_owned()),
            webhook,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("client HTTP"),
            envois: Mutex::new(HashMap::new()),
        }
    }

    /// true si cette IP peut encore envoyer un message.
    fn autoriser(&self, ip: &str) -> bool {
        let now = Instant::now();
        let mut envois = self.envois.lock().expect("verrou");
        envois.retain(|_, dates| {
            dates.retain(|d| now.duration_since(*d) < FENETRE);
            !dates.is_empty()
        });
        let dates = envois.entry(ip.to_owned()).or_default();
        if dates.len() >= MAX_PAR_FENETRE {
            return false;
        }
        dates.push(now);
        true
    }
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    nom: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    sujet: String,
    #[serde(default)]
    message: String,
    /// Champ piège invisible : un humain le laisse vide.
    #[serde(default)]
    site: String,
}

impl Message {
    fn nettoyer(mut self) -> Option<Self> {
        self.nom = self.nom.trim().to_owned();
        self.email = self.email.trim().to_owned();
        self.sujet = self.sujet.trim().to_owned();
        self.message = self.message.trim().replace("\r\n", "\n");
        let longueur = |s: &str| s.chars().count();
        let email_ok = longueur(&self.email) <= 200
            && !self.email.chars().any(char::is_whitespace)
            && self.email.split_once('@').is_some_and(|(a, d)| !a.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.'));
        let ok = (1..=100).contains(&longueur(&self.nom))
            && email_ok
            && longueur(&self.sujet) <= 150
            && (10..=5000).contains(&longueur(&self.message))
            && !self.nom.chars().any(char::is_control)
            && !self.sujet.chars().any(char::is_control);
        ok.then_some(self)
    }
}

fn see_other(location: &'static str) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SEE_OTHER;
    let headers = response.headers_mut();
    common_headers(headers);
    headers.insert(header::LOCATION, HeaderValue::from_static(location));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Adresse du visiteur telle que transmise par Caddy (sinon une clé commune).
fn ip_client(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "inconnue".to_owned())
}

async fn envoyer(State(state): State<Arc<AppState>>, headers: HeaderMap, Form(message): Form<Message>) -> Response {
    // Refuser les envois depuis un autre site (le navigateur fournit Origin sur un POST).
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if origin != state.allowed_origin {
            return see_other("/oups");
        }
    }
    // Robot : on fait comme si tout allait bien, sans rien enregistrer.
    if !message.site.is_empty() {
        return see_other("/merci");
    }
    let Some(message) = message.nettoyer() else {
        return see_other("/oups");
    };
    let ip = ip_client(&headers);
    if !state.autoriser(&ip) {
        return see_other("/oups");
    }

    let recu = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let ligne = serde_json::json!({
        "recu": recu,
        "nom": message.nom,
        "email": message.email,
        "sujet": message.sujet,
        "message": message.message,
        "ip": ip,
    });
    let chemin = state.data_dir.join("messages.jsonl");
    let ecrit = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let mut fichier = std::fs::OpenOptions::new().create(true).append(true).open(chemin)?;
        writeln!(fichier, "{ligne}")
    })
    .await;
    if !matches!(ecrit, Ok(Ok(()))) {
        eprintln!("Impossible d'enregistrer un message : {ecrit:?}");
        return see_other("/oups");
    }

    if let Some(url) = state.webhook.clone() {
        let client = state.client.clone();
        let mut texte = format!(
            "**Nouveau message** — <t:{recu}:f>\n**De :** {} <{}>\n**Sujet :** {}\n\n{}",
            message.nom,
            message.email,
            if message.sujet.is_empty() { "(aucun)" } else { &message.sujet },
            message.message
        );
        if texte.chars().count() > 1990 {
            texte = texte.chars().take(1990).collect::<String>() + "…";
        }
        tokio::spawn(async move {
            let corps = serde_json::json!({ "content": texte, "allowed_mentions": { "parse": [] } });
            if let Err(e) = client.post(url).json(&corps).send().await.and_then(|r| r.error_for_status()) {
                eprintln!("Webhook Discord en échec : {e}");
            }
        });
    }
    see_other("/merci")
}

/// Retourne la page magazine correspondant au code, avec son statut HTTP réel.
/// Une réponse d'erreur ne doit pas être mise en cache par le navigateur.
fn error_page(status: StatusCode, head_only: bool) -> Response {
    let filename = format!("errors/{}.html", status.as_u16());
    let (body, content_type) = match DIST.get_file(&filename) {
        Some(file) => (file.contents(), "text/html; charset=utf-8"),
        None => ("Le site est momentanément indisponible.\n".as_bytes(), "text/plain; charset=utf-8"),
    };
    let mut response = Response::new(if head_only { Body::empty() } else { Body::from(body) });
    *response.status_mut() = status;
    let headers = response.headers_mut();
    common_headers(headers);
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_str(&body.len().to_string()).expect("valid length"));
    if status == StatusCode::METHOD_NOT_ALLOWED {
        headers.insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
    }
    if status == StatusCode::SERVICE_UNAVAILABLE {
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("120"));
    }
    response
}

fn mime(path: &str) -> String {
    if path.ends_with(".xml") { return "application/xml; charset=utf-8".to_string(); }
    if path.ends_with(".webmanifest") { return "application/manifest+json; charset=utf-8".to_string(); }
    let raw = mime_guess::from_path(path).first_or_octet_stream();
    match raw.essence_str() {
        "text/html" | "text/css" | "text/javascript" | "application/javascript" | "application/xml" | "text/plain" => {
            format!("{}; charset=utf-8", raw.essence_str())
        }
        _ => raw.essence_str().to_owned(),
    }
}

async fn serve_asset(request: Request<Body>) -> Response {
    let head_only = request.method() == Method::HEAD;
    if request.method() != Method::GET && !head_only {
        return error_page(StatusCode::METHOD_NOT_ALLOWED, false);
    }

    let request_path = request.uri().path();
    // Un mode maintenance optionnel permet de présenter une vraie page 503.
    // Les assets /assets/ et le favicon restent accessibles pour son style.
    if matches!(request_path, "/" | "/mentions-legales" | "/confidentialite" | "/merci" | "/oups")
        && env::var("MAINTENANCE_MODE").as_deref() == Ok("1")
    {
        return error_page(StatusCode::SERVICE_UNAVAILABLE, head_only);
    }
    // Les pages d'erreur internes ne sont jamais des URLs publiques.
    if request_path.starts_with("/errors/") {
        return error_page(StatusCode::FORBIDDEN, head_only);
    }
    if let Some(canonical) = canonical_redirect(request_path) {
        return redirect_to(canonical);
    }

    // Aucune exploration de répertoire, aucune traversée de chemins ou dotfile.
    // Les pages .html sont servies seulement depuis leurs URLs propres.
    let path = public_asset_path(request_path);
    if path.starts_with('.') || path.contains("..") || path.ends_with(".br") || path.ends_with(".gz") {
        return error_page(StatusCode::FORBIDDEN, head_only);
    }
    if path.is_empty()
        || path.contains("..")
        || path.contains('\\')
        || path.contains('%')
        || !path.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'/'))
    {
        return error_page(StatusCode::NOT_FOUND, head_only);
    }

    let Some(file) = DIST.get_file(path) else {
        // Une page principale absente du binaire est une erreur interne,
        // contrairement à une URL inconnue (404).
        let status = if matches!(request_path, "/" | "/mentions-legales" | "/confidentialite" | "/merci" | "/oups") {
            StatusCode::INTERNAL_SERVER_ERROR
        } else {
            StatusCode::NOT_FOUND
        };
        return error_page(status, head_only);
    };
    // Ne jamais exposer directement les fichiers intermédiaires compressés.
    let accepts = request.headers().get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok()).unwrap_or("");
    let br = format!("{path}.br");
    let gz = format!("{path}.gz");
    let (selected, coding) = if accepts_encoding(accepts, "br") && DIST.get_file(&br).is_some() {
        (DIST.get_file(&br).expect("known Brotli file"), Some("br"))
    } else if accepts_encoding(accepts, "gzip") && DIST.get_file(&gz).is_some() {
        (DIST.get_file(&gz).expect("known gzip file"), Some("gzip"))
    } else {
        (file, None)
    };
    let bytes = selected.contents();
    let hash = blake3::hash(bytes).to_hex().to_string();
    let etag = format!("\"{}\"", &hash[..20]);
    let modified = request.headers().get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|value| value.split(',').any(|tag| {
            let tag = tag.trim();
            tag == "*" || tag.trim_start_matches("W/") == etag
        }))
        .unwrap_or(false);

    let mut response = if modified {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::NOT_MODIFIED;
        r
    } else if request.method() == Method::HEAD {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from(bytes))
    };
    let headers = response.headers_mut();
    common_headers(headers);
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    headers.insert(header::ETAG, HeaderValue::from_str(&etag).expect("valid ETag"));
    if path.starts_with("assets/") {
        // Assets avec un hash dans le nom, immuables entre versions.
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    } else if path.ends_with(".html") || path == "robots.txt" || path == "sitemap.xml" {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=0, must-revalidate"));
    } else {
        // Photos / logos / favicon remplacés sous le même nom.
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
    }
    if !modified {
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(&mime(path)).expect("valid MIME"));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from_str(&bytes.len().to_string()).expect("valid length"));
        if let Some(coding) = coding {
            headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(coding));
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::{accepts_encoding, canonical_redirect, public_asset_path, serve_asset, error_page, AppState, Message, MAX_PAR_FENETRE};
    use axum::{body::Body, http::{header, Request, StatusCode}};
    #[test]
    fn respects_encoding_qvalues() {
        assert!(accepts_encoding("gzip, br;q=1", "br"));
        assert!(!accepts_encoding("gzip, br;q=0", "br"));
        assert!(accepts_encoding("gzip;q=0.5", "gzip"));
        assert!(!accepts_encoding("", "gzip"));
    }

    #[test]
    fn public_routes_are_canonical() {
        assert_eq!(public_asset_path("/"), "index.html");
        assert_eq!(public_asset_path("/mentions-legales"), "mentions-legales.html");
        assert_eq!(public_asset_path("/confidentialite"), "confidentialite.html");
        assert_eq!(canonical_redirect("/index.html"), Some("/"));
        assert_eq!(canonical_redirect("/mentions-legales.html"), Some("/mentions-legales"));
        assert_eq!(canonical_redirect("/confidentialite.html"), Some("/confidentialite"));
    }

    #[tokio::test]
    async fn pages_respond_under_clean_urls() {
        for path in ["/", "/mentions-legales", "/confidentialite"] {
            let request = Request::builder().uri(path).body(Body::empty()).unwrap();
            let response = serve_asset(request).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert!(response.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
        }
    }

    #[tokio::test]
    async fn legacy_urls_redirect_permanently() {
        for (old, new) in [
            ("/index.html", "/"),
            ("/mentions-legales.html", "/mentions-legales"),
            ("/confidentialite.html", "/confidentialite"),
            ("/mentions-legales/", "/mentions-legales"),
            ("/confidentialite/", "/confidentialite"),
        ] {
            let request = Request::builder().uri(old).body(Body::empty()).unwrap();
            let response = serve_asset(request).await;
            assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT, "{old}");
            assert_eq!(response.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()), Some(new));
        }
    }

    #[tokio::test]
    async fn error_pages_keep_correct_http_status_and_html() {
        for (path, expected) in [
            ("/route-inexistante", StatusCode::NOT_FOUND),
            ("/.env", StatusCode::FORBIDDEN),
            ("/errors/500.html", StatusCode::FORBIDDEN),
            ("/index.html.br", StatusCode::FORBIDDEN),
        ] {
            let request = Request::builder().uri(path).body(Body::empty()).unwrap();
            let response = serve_asset(request).await;
            assert_eq!(response.status(), expected, "{path}");
            assert!(response.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(response.headers()["x-robots-tag"], "noindex, nofollow");
        }
        let request = Request::builder().method("POST").uri("/").body(Body::empty()).unwrap();
        let response = serve_asset(request).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
    }

    #[tokio::test]
    async fn social_image_and_seo_files_are_served() {
        for (path, prefix) in [
            ("/robots.txt", "text/plain"),
            ("/sitemap.xml", "application/xml"),
            ("/og/card.jpg", "image/jpeg"),
        ] {
            let req = Request::builder().uri(path).body(Body::empty()).unwrap();
            let res = serve_asset(req).await;
            assert_eq!(res.status(), StatusCode::OK, "{path}");
            assert!(res.headers()[header::CONTENT_TYPE].to_str().unwrap().starts_with(prefix), "{path}");
        }
    }

    fn msg(nom: &str, email: &str, message: &str) -> Message {
        Message { nom: nom.into(), email: email.into(), sujet: String::new(), message: message.into(), site: String::new() }
    }

    #[test]
    fn validation_du_formulaire() {
        assert!(msg("Arthur", "a@b.fr", "Bonjour, un message assez long.").nettoyer().is_some());
        assert!(msg("", "a@b.fr", "Bonjour, un message assez long.").nettoyer().is_none());
        assert!(msg("Arthur", "pas-un-email", "Bonjour, un message assez long.").nettoyer().is_none());
        assert!(msg("Arthur", "a@b", "Bonjour, un message assez long.").nettoyer().is_none());
        assert!(msg("Arthur", "a b@c.fr", "Bonjour, un message assez long.").nettoyer().is_none());
        assert!(msg("Arthur", "a@b.fr", "court").nettoyer().is_none());
        assert!(msg("Arthur", "a@b.fr", &"x".repeat(5001)).nettoyer().is_none());
    }

    #[test]
    fn limite_par_adresse_ip() {
        let state = AppState::from_env();
        for _ in 0..MAX_PAR_FENETRE {
            assert!(state.autoriser("1.2.3.4"));
        }
        assert!(!state.autoriser("1.2.3.4"));
        assert!(state.autoriser("5.6.7.8"));
    }

    #[test]
    fn server_error_pages_are_packaged() {
        for status in [StatusCode::INTERNAL_SERVER_ERROR, StatusCode::SERVICE_UNAVAILABLE] {
            let response = error_page(status, false);
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
        }
    }

}

