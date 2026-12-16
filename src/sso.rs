//! Single sign-on with OpenID Connect (authorization code flow with PKCE).
//!
//! The ID token comes straight from the provider's token endpoint over TLS with client authentication,
//! so per OpenID Connect Core 3.1.3.7 the TLS check stands in for the signature check; issuer, audience,
//! expiry and nonce are still verified, and the person's details are read from the userinfo endpoint.

use crate::model::Settings;
use base64::Engine as _;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub userinfo_endpoint: String,
    pub basic_auth: bool,
}

struct Pending {
    verifier: String,
    nonce: String,
    redirect_uri: String,
    created: Instant,
}

/// What the provider tells us about the person.
#[derive(Clone, Debug, Default)]
pub struct Identity {
    pub sub: String,
    /// Account name (login name) for a new account.
    pub name: String,
    pub email: String,
    pub groups: Vec<String>,
    pub given_name: String,
    pub family_name: String,
    /// Full name as the provider shows it ("name" claim, else first + last name).
    pub display_name: String,
    pub picture: String,
    /// Every other detail the provider shares (claim name → readable value).
    pub profile: std::collections::BTreeMap<String, String>,
}

/// Claims that only matter for the sign-in itself, not for describing the person.
const TECHNICAL_CLAIMS: &[&str] = &[
    "iss", "sub", "aud", "exp", "iat", "nbf", "jti", "nonce", "azp", "at_hash", "c_hash", "s_hash", "auth_time", "acr", "amr",
    "sid", "session_state", "sessionid", "typ", "scope", "client_id", "uid", "oid", "tid", "ver", "rh", "xms_tcdt", "groups",
    "name", "given_name", "family_name", "picture", "email", "realm_access", "resource_access", "allowed-origins",
];

/// A claim value as short readable text (nested objects such as `address` are flattened).
fn claim_text(v: &Value) -> Option<String> {
    let t = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Bool(b) => (if *b { "ja" } else { "nein" }).to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => a.iter().filter_map(claim_text).collect::<Vec<_>>().join(", "),
        Value::Object(m) => {
            if let Some(f) = m.get("formatted").and_then(|f| f.as_str()) {
                f.trim().replace("\r\n", ", ").replace('\n', ", ")
            } else {
                m.values().filter_map(claim_text).collect::<Vec<_>>().join(", ")
            }
        }
        Value::Null => String::new(),
    };
    let t: String = t.chars().filter(|c| !c.is_control()).take(500).collect();
    (!t.is_empty()).then_some(t)
}

/// Reads name, picture and all other personal details from the merged claims.
pub fn identity_from_claims(sub: String, info: &Value) -> Identity {
    let pick = |keys: &[&str]| keys.iter().filter_map(|k| info[*k].as_str()).map(str::trim).find(|v| !v.is_empty()).map(String::from);
    let email = pick(&["email"]).unwrap_or_default();
    let given_name = pick(&["given_name"]).unwrap_or_default();
    let family_name = pick(&["family_name"]).unwrap_or_default();
    let display_name = pick(&["name"]).unwrap_or_else(|| format!("{given_name} {family_name}").trim().to_string());
    // login name: a real user name first; one that is just the mail address comes after the person's name
    let username = pick(&["preferred_username", "nickname"]);
    let name = username
        .clone()
        .filter(|u| !u.contains('@'))
        .or_else(|| Some(display_name.clone()).filter(|s| !s.is_empty()))
        .or(username)
        .or_else(|| email.split('@').next().map(String::from).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "Person".into());
    let mut profile = std::collections::BTreeMap::new();
    if let Value::Object(m) = info {
        for (k, v) in m {
            if TECHNICAL_CLAIMS.contains(&k.as_str()) || k.starts_with("urn:") || k.starts_with("http") {
                continue;
            }
            if let Some(t) = claim_text(v) {
                profile.insert(k.clone(), t);
            }
        }
    }
    Identity {
        sub,
        name,
        email,
        groups: strings(&info["groups"]),
        given_name,
        family_name,
        display_name,
        picture: pick(&["picture"]).filter(|p| p.starts_with("https://") || p.starts_with("http://")).unwrap_or_default(),
        profile,
    }
}

static PENDING: Mutex<Option<HashMap<String, Pending>>> = Mutex::new(None);
static DISCOVERY: Mutex<Option<(String, Instant, Discovery)>> = Mutex::new(None);

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(20)).build()
}

pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn discovery_url(issuer: &str) -> String {
    let i = issuer.trim().trim_end_matches('/');
    if i.ends_with("/.well-known/openid-configuration") {
        i.to_string()
    } else {
        format!("{i}/.well-known/openid-configuration")
    }
}

fn http_err(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, r) => {
            let t = r.into_string().unwrap_or_default();
            format!("HTTP {code}: {}", t.chars().take(300).collect::<String>())
        }
        e => format!("keine Verbindung: {e}"),
    }
}

/// Reads the provider's configuration (cached for 10 minutes).
pub fn discover(s: &Settings) -> Result<Discovery, String> {
    if s.sso_issuer.trim().is_empty() {
        return Err("Bitte die Adresse des Anbieters eintragen.".into());
    }
    let url = discovery_url(&s.sso_issuer);
    if let Some((u, t, d)) = DISCOVERY.lock().unwrap().as_ref() {
        if *u == url && t.elapsed() < Duration::from_secs(600) {
            return Ok(d.clone());
        }
    }
    let v: Value = agent()
        .get(&url)
        .call()
        .map_err(|e| format!("Anbieter nicht erreichbar ({url}): {}", http_err(e)))?
        .into_json()
        .map_err(|_| format!("Unter {url} liegt keine OpenID-Konfiguration."))?;
    let get = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let d = Discovery {
        issuer: get("issuer"),
        authorization_endpoint: get("authorization_endpoint"),
        token_endpoint: get("token_endpoint"),
        userinfo_endpoint: get("userinfo_endpoint"),
        basic_auth: v["token_endpoint_auth_methods_supported"]
            .as_array()
            .map(|a| a.iter().any(|m| m == "client_secret_basic"))
            .unwrap_or(true),
    };
    if d.issuer.is_empty() || d.authorization_endpoint.is_empty() || d.token_endpoint.is_empty() {
        return Err("Die OpenID-Konfiguration des Anbieters ist unvollständig.".into());
    }
    *DISCOVERY.lock().unwrap() = Some((url, Instant::now(), d.clone()));
    Ok(d)
}

/// The callback address that must be registered at the provider.
pub fn redirect_uri(s: &Settings, request_base: &str) -> String {
    let base = if s.public_url.trim().is_empty() { request_base } else { s.public_url.trim() };
    format!("{}/api/sso/callback", base.trim_end_matches('/'))
}

/// Builds the address that sends the browser to the provider's login page.
pub fn start(s: &Settings, request_base: &str) -> Result<String, String> {
    if !s.sso_enabled {
        return Err("SSO ist nicht eingeschaltet.".into());
    }
    if s.sso_client_id.trim().is_empty() {
        return Err("SSO ist noch nicht fertig eingerichtet (Client-ID fehlt).".into());
    }
    let d = discover(s)?;
    let state = crate::model::random_token(18);
    let nonce = crate::model::random_token(18);
    let verifier = crate::model::random_token(32);
    let challenge = {
        use sha2::{Digest, Sha256};
        b64url(&Sha256::digest(verifier.as_bytes()))
    };
    let redirect = redirect_uri(s, request_base);
    let scopes = if s.sso_scopes.trim().is_empty() { "openid profile email".to_string() } else { s.sso_scopes.trim().to_string() };
    let mut scopes: Vec<String> = scopes.split_whitespace().map(String::from).collect();
    if !scopes.iter().any(|x| x == "openid") {
        scopes.insert(0, "openid".into());
    }
    let url = format!(
        "{}{}response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&nonce={}&code_challenge={}&code_challenge_method=S256",
        d.authorization_endpoint,
        if d.authorization_endpoint.contains('?') { "&" } else { "?" },
        enc(s.sso_client_id.trim()),
        enc(&redirect),
        enc(&scopes.join(" ")),
        state,
        nonce,
        challenge
    );
    let mut g = PENDING.lock().unwrap();
    let map = g.get_or_insert_with(HashMap::new);
    map.retain(|_, p| p.created.elapsed() < Duration::from_secs(900));
    map.insert(state, Pending { verifier, nonce, redirect_uri: redirect, created: Instant::now() });
    Ok(url)
}

fn jwt_claims(token: &str) -> Result<Value, String> {
    let part = token.split('.').nth(1).ok_or("ID-Token unlesbar")?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(part.trim_end_matches('='))
        .map_err(|_| "ID-Token unlesbar".to_string())?;
    serde_json::from_slice(&bytes).map_err(|_| "ID-Token unlesbar".into())
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        Value::String(s) => vec![s.clone()],
        _ => vec![],
    }
}

/// Exchanges the code from the provider for the person's identity.
pub fn finish(s: &Settings, code: &str, state: &str) -> Result<Identity, String> {
    let pending = PENDING
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .remove(state)
        .filter(|p| p.created.elapsed() < Duration::from_secs(900))
        .ok_or("Die Anmeldung ist abgelaufen oder wurde schon benutzt. Bitte noch einmal versuchen.")?;
    let d = discover(s)?;
    let id = s.sso_client_id.trim();
    let secret = s.sso_client_secret.trim();
    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", &pending.redirect_uri),
        ("code_verifier", &pending.verifier),
    ];
    let mut req = agent().post(&d.token_endpoint).set("Accept", "application/json");
    if !secret.is_empty() && d.basic_auth {
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", enc(id), enc(secret)));
        req = req.set("Authorization", &format!("Basic {basic}"));
    } else {
        form.push(("client_id", id));
        if !secret.is_empty() {
            form.push(("client_secret", secret));
        }
    }
    let tok: Value = req
        .send_form(&form)
        .map_err(|e| format!("Der Anbieter hat die Anmeldung abgelehnt ({}). Client-ID, Geheimnis und Weiterleitungsadresse prüfen.", http_err(e)))?
        .into_json()
        .map_err(|_| "Antwort des Anbieters unlesbar".to_string())?;
    let id_token = tok["id_token"].as_str().ok_or("Der Anbieter hat kein ID-Token geschickt (Scope „openid“ fehlt?).")?;
    let c = jwt_claims(id_token)?;

    if c["iss"].as_str().unwrap_or("").trim_end_matches('/') != d.issuer.trim_end_matches('/') {
        return Err("Das ID-Token stammt von einem anderen Anbieter.".into());
    }
    if !strings(&c["aud"]).iter().any(|a| a == id) {
        return Err("Das ID-Token ist nicht für diese Anwendung ausgestellt.".into());
    }
    let now = chrono::Utc::now().timestamp();
    if c["exp"].as_i64().map(|e| e + 60 < now).unwrap_or(true) {
        return Err("Das ID-Token ist abgelaufen. Uhrzeit des Servers prüfen.".into());
    }
    if c["nonce"].as_str() != Some(pending.nonce.as_str()) {
        return Err("Sicherheitsprüfung fehlgeschlagen (nonce).".into());
    }
    let sub = c["sub"].as_str().unwrap_or("").to_string();
    if sub.is_empty() {
        return Err("Das ID-Token enthält keine Benutzerkennung.".into());
    }

    // more details (name, mail, groups) from the userinfo endpoint
    let mut info = c.clone();
    if let (Some(at), false) = (tok["access_token"].as_str(), d.userinfo_endpoint.is_empty()) {
        if let Ok(r) = agent().get(&d.userinfo_endpoint).set("Authorization", &format!("Bearer {at}")).call() {
            if let Ok(u) = r.into_json::<Value>() {
                if u["sub"].as_str() == Some(sub.as_str()) {
                    if let (Value::Object(m), Value::Object(add)) = (&mut info, u) {
                        m.extend(add);
                    }
                }
            }
        }
    }
    Ok(identity_from_claims(sub, &info))
}

pub fn page(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"de\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{title}</title><style>body{{font:15px/1.5 system-ui,sans-serif;background:#f4f7f6;color:#14201b;display:grid;place-items:center;min-height:100vh;margin:0;padding:20px}}\
.c{{background:#fff;border-radius:18px;box-shadow:0 8px 28px rgba(16,40,30,.08);padding:28px;max-width:440px}}h1{{font-size:20px;margin:0 0 10px}}\
a{{display:inline-block;margin-top:14px;background:#0f9f78;color:#fff;padding:10px 16px;border-radius:11px;text-decoration:none;font-weight:600}}</style></head>\
<body><div class=\"c\">{body}</div></body></html>"
    )
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_over_names_and_all_details() {
        let info = serde_json::json!({
            "iss": "https://idp", "sub": "abc", "aud": "papyrix", "exp": 1, "nonce": "n",
            "email": "max@example.org", "email_verified": true,
            "preferred_username": "max@example.org",
            "name": "Max Mustermann", "given_name": "Max", "family_name": "Mustermann",
            "picture": "https://idp/max.png", "locale": "de", "groups": ["familie", "admins"],
            "address": {"formatted": "Hauptstr. 1\n12345 Stadt"}, "phone_number": "+49 1"
        });
        let id = identity_from_claims("abc".into(), &info);
        assert_eq!(id.given_name, "Max");
        assert_eq!(id.family_name, "Mustermann");
        assert_eq!(id.display_name, "Max Mustermann");
        assert_eq!(id.name, "Max Mustermann", "mail address is not used as the account name");
        assert_eq!(id.picture, "https://idp/max.png");
        assert_eq!(id.groups, vec!["familie", "admins"]);
        assert_eq!(id.profile.get("locale").map(String::as_str), Some("de"));
        assert_eq!(id.profile.get("email_verified").map(String::as_str), Some("ja"));
        assert_eq!(id.profile.get("address").map(String::as_str), Some("Hauptstr. 1, 12345 Stadt"));
        assert!(!id.profile.contains_key("nonce") && !id.profile.contains_key("iss"));
        let mut u = crate::model::User { name: "max".into(), ..Default::default() };
        u.apply_identity(&id);
        assert_eq!(u.shown_name(), "Max Mustermann");
        assert_eq!(u.email, "max@example.org");
    }
}
