//! OpenID Connect sign-in for an install that delegates login to an external provider (AuthKit,
//! Okta, Entra ID, Google, Keycloak, ...). This module is the protocol half: configuration, discovery,
//! the authorization-code + PKCE exchange and ID-token validation. `routers/oidc.rs` owns the HTTP
//! routes and the account mapping.
//!
//! Provider calls: discovery (`/.well-known/openid-configuration`) and the JWKS are cached; every
//! outbound request has a timeout, never follows redirects and has its body capped. The endpoints a
//! discovery document names must be https (http only for a loopback host, for local development).
//!
//! ID tokens are checked in full: the signature against the provider's JWKS (an unknown `kid`
//! refetches the set, rate limited, so key rotation works), only asymmetric algorithms are accepted
//! (`none` and `HS*` never are), then `iss`, `aud` (and `azp`), `exp`/`nbf` and the `nonce` the flow
//! stored. SAML would be a second provider kind that ends in the same verified-claims shape
//! ([`Identity`]), so the account mapping would not change.

use std::sync::RwLock;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// `AUTH_MODE`: which sign-in methods exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// Email and password only (the default, and what every install did before OIDC).
    #[default]
    Password,
    /// Email and password, plus "Continue with {provider}".
    Both,
    /// Provider only: password login and signup answer 403 `auth.password_disabled`.
    Oidc,
}

impl AuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMode::Password => "password",
            AuthMode::Both => "both",
            AuthMode::Oidc => "oidc",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    /// `None` for a public client (PKCE only).
    pub client_secret: Option<String>,
    pub scopes: String,
    /// Shown on the button: "Continue with {provider_name}".
    pub provider_name: String,
    /// `OIDC_REQUIRE_MFA=true`: refuse a sign-in whose ID token does not say a second factor was used
    /// (an `amr` claim naming one, RFC 8176, or an `acr` listed in `OIDC_MFA_ACR`). Off by default: most
    /// providers enforce MFA themselves and not all of them send `amr`.
    pub require_mfa_claim: bool,
    /// `OIDC_MFA_ACR`: comma-separated `acr` values that count as multi-factor (provider specific).
    pub mfa_acr: Vec<String>,
    /// `OIDC_INVITE_ACCEPT_UNVERIFIED_EMAIL`: when the provider sends no `email_verified` claim at all, a
    /// sign-in may still accept the organisation invitation whose token came with it (the token is the second
    /// proof). Nothing else: linking, starting fresh, operator addresses and the allowlist always need the
    /// claim. A claim sent as false is never overridden. Off by default.
    pub invite_accept_unverified_email: bool,
    /// `OIDC_GROUPS_CLAIM`: the name of the ID token (or userinfo) claim that lists the person's groups.
    /// Default `groups`. A top-level claim name; nested claims are not read.
    pub groups_claim: String,
    /// `OIDC_ADMIN_GROUPS`: comma-separated provider groups whose members are instance admins. Empty (the
    /// default) means groups never decide who is an admin. Matching is exact and case-sensitive.
    pub admin_groups: Vec<String>,
    /// `OIDC_SPACE_GROUPS`: comma-separated provider groups whose members join every shared space of their
    /// organisation as a `member` (syntax `group` or `group=member`; see [`parse_space_groups`]). Empty (the
    /// default) means groups never add anyone to a space. Matching is exact and case-sensitive.
    pub space_groups: Vec<String>,
}

impl OidcConfig {
    /// Whether any setting needs the person's groups at sign-in. Off, no group claim is read or asked for.
    pub fn groups_wanted(&self) -> bool {
        !self.admin_groups.is_empty() || !self.space_groups.is_empty()
    }
}

impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "<redacted>"))
            .field("scopes", &self.scopes)
            .field("invite_accept_unverified_email", &self.invite_accept_unverified_email)
            .field("groups_claim", &self.groups_claim)
            .field("admin_groups", &self.admin_groups)
            .field("space_groups", &self.space_groups)
            .field("provider_name", &self.provider_name)
            .field("require_mfa_claim", &self.require_mfa_claim)
            .field("mfa_acr", &self.mfa_acr)
            .finish()
    }
}

#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    pub mode: AuthMode,
    /// Set when the mode is `both` or `oidc`.
    pub oidc: Option<OidcConfig>,
}

impl AuthConfig {
    pub fn password_enabled(&self) -> bool {
        self.mode != AuthMode::Oidc
    }

    /// Reads `AUTH_MODE` and `OIDC_*` through `get`. An invalid combination is an error, never a fallback:
    /// a lock-down setting that is mistyped must not quietly leave passwords on.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let var = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let mode = match var("AUTH_MODE").map(|m| m.to_ascii_lowercase()).as_deref() {
            None | Some("password") => AuthMode::Password,
            Some("both") => AuthMode::Both,
            Some("oidc") => AuthMode::Oidc,
            Some(other) => return Err(format!("AUTH_MODE={other:?} is not one of password, both, oidc")),
        };
        if mode == AuthMode::Password {
            if var("OIDC_ISSUER").is_some() {
                tracing::warn!("OIDC_ISSUER is set but AUTH_MODE=password: OIDC sign-in is off. Set AUTH_MODE=both or oidc to use it.");
            }
            if var("OIDC_ADMIN_GROUPS").is_some() || var("OIDC_SPACE_GROUPS").is_some() {
                tracing::warn!("OIDC_ADMIN_GROUPS or OIDC_SPACE_GROUPS is set but AUTH_MODE=password: no provider sign-in happens, so groups decide nothing.");
            }
            return Ok(AuthConfig { mode, oidc: None });
        }
        let need = |k: &str| var(k).ok_or_else(|| format!("AUTH_MODE={} needs {k}", mode.as_str()));
        let issuer = need("OIDC_ISSUER")?;
        let client_id = need("OIDC_CLIENT_ID")?;
        if !endpoint_ok(&issuer) {
            return Err("OIDC_ISSUER must be an https URL (http only for localhost)".into());
        }
        let groups_claim = var("OIDC_GROUPS_CLAIM").unwrap_or_else(|| "groups".into());
        let admin_groups = match var("OIDC_ADMIN_GROUPS") {
            None => Vec::new(),
            Some(list) => parse_group_list("OIDC_ADMIN_GROUPS", &list)?,
        };
        let space_groups = match var("OIDC_SPACE_GROUPS") {
            None => Vec::new(),
            Some(list) => parse_space_groups(&list)?,
        };
        let groups_needed = !admin_groups.is_empty() || !space_groups.is_empty();
        // `groups` joins the default scopes only when a setting needs the groups. An explicit OIDC_SCOPES is the
        // operator's word and is used as written (some providers refuse a scope they do not know).
        let scopes = match var("OIDC_SCOPES") {
            Some(s) => {
                if groups_needed && !s.split_whitespace().any(|x| x == "groups") {
                    tracing::warn!("OIDC_ADMIN_GROUPS or OIDC_SPACE_GROUPS is set and OIDC_SCOPES is explicit without `groups`: the provider only sends the groups claim if it does so for these scopes.");
                }
                s
            }
            None if groups_needed => "openid email profile groups".into(),
            None => "openid email profile".into(),
        };
        let provider_name = var("OIDC_PROVIDER_NAME").unwrap_or_else(|| "single sign-on".into());
        Ok(AuthConfig {
            mode,
            oidc: Some(OidcConfig {
                issuer,
                client_id,
                client_secret: var("OIDC_CLIENT_SECRET"),
                scopes,
                provider_name,
                require_mfa_claim: match var("OIDC_REQUIRE_MFA").map(|v| v.to_ascii_lowercase()).as_deref() {
                    None | Some("false" | "0" | "no") => false,
                    Some("true" | "1" | "yes") => true,
                    Some(other) => return Err(format!("OIDC_REQUIRE_MFA={other:?} is not true or false")),
                },
                mfa_acr: var("OIDC_MFA_ACR").map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
                invite_accept_unverified_email: var("OIDC_INVITE_ACCEPT_UNVERIFIED_EMAIL").is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes")),
                groups_claim,
                admin_groups,
                space_groups,
            }),
        })
    }
}

/// A comma-separated list of provider group names: each trimmed, empty entries dropped. A setting that names
/// no group at all, or a group longer than any provider sends, is an error: a mistyped lock-down must not
/// quietly mean "nobody".
fn parse_group_list(key: &str, list: &str) -> Result<Vec<String>, String> {
    let groups: Vec<String> = list.split(',').map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect();
    if groups.is_empty() {
        return Err(format!("{key} names no group"));
    }
    if let Some(long) = groups.iter().find(|g| g.chars().count() > MAX_GROUP_LEN) {
        return Err(format!("{key} has a group name longer than {MAX_GROUP_LEN} characters: {:?}", long.chars().take(24).collect::<String>()));
    }
    Ok(groups)
}

/// `OIDC_SPACE_GROUPS`: a comma-separated list of `group` or `group=role`. The only role a group may give is
/// `member`, so `systems` and `systems=member` mean the same. `owner` is refused on purpose: an owner can
/// invite, remove, rename and delete, and a group is managed outside this server, so it must never be how
/// someone becomes one. Any other role is an error too: a mistyped setting must not quietly grant less (or
/// more) than the operator meant. The group name is everything before the last `=`, so a name with `=` in it
/// (an LDAP distinguished name) cannot be written here, and neither can one with a comma.
fn parse_space_groups(list: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let (name, role) = match entry.rsplit_once('=') {
            Some((n, r)) => (n.trim(), r.trim()),
            None => (entry, "member"),
        };
        match role {
            "member" => {}
            "owner" => return Err(format!("OIDC_SPACE_GROUPS gives {name:?} the role owner: a group can only add members (an owner is made by hand)")),
            other => return Err(format!("OIDC_SPACE_GROUPS gives {name:?} the role {other:?}: the only role a group can give is member")),
        }
        if name.is_empty() {
            return Err("OIDC_SPACE_GROUPS has an entry with no group name".into());
        }
        names.push(name.to_string());
    }
    // the same checks as OIDC_ADMIN_GROUPS: not empty, no name longer than any provider sends
    let names = parse_group_list("OIDC_SPACE_GROUPS", &names.join(","))?;
    let mut unique: Vec<String> = Vec::new();
    for n in names {
        if !unique.contains(&n) {
            unique.push(n);
        }
    }
    Ok(unique)
}

/// The longest group name read from a token or accepted in a setting.
pub const MAX_GROUP_LEN: usize = 255;
/// The most groups read from one sign-in.
const MAX_GROUPS: usize = 1000;

/// What a sign-in's claims said about the person's groups.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GroupsClaim {
    /// No usable claim: not in the ID token, and userinfo (when asked) had none either. Read as "in no groups".
    #[default]
    Missing,
    /// The provider says the groups are too many to send inline (Entra's `_claim_names` pointer): the person's
    /// groups are not known, so a sign-in changes nothing that depends on them.
    Unknown,
    /// The groups the claim carried: a string or an array of strings; anything else in it is ignored.
    Found(Vec<String>),
}

impl GroupsClaim {
    /// The groups this sign-in is known to be in, or `None` when they are not known (so nothing is granted or removed).
    pub fn known(&self) -> Option<&[String]> {
        match self {
            GroupsClaim::Missing => Some(&[]),
            GroupsClaim::Unknown => None,
            GroupsClaim::Found(g) => Some(g),
        }
    }

    /// Reads `claim` from verified claims (an ID token's, or a userinfo answer).
    pub fn read(claims: &serde_json::Map<String, serde_json::Value>, claim: &str) -> GroupsClaim {
        let clean = |s: &str| (!s.is_empty() && s.chars().count() <= MAX_GROUP_LEN).then(|| s.to_string());
        match claims.get(claim) {
            Some(serde_json::Value::String(s)) => GroupsClaim::Found(clean(s).into_iter().collect()),
            Some(serde_json::Value::Array(a)) => GroupsClaim::Found(a.iter().filter_map(|v| v.as_str()).filter_map(clean).take(MAX_GROUPS).collect()),
            // a claim of any other shape names no usable group
            Some(serde_json::Value::Null) | None => {
                // Entra's overage: the claim is replaced by a pointer to a lookup this server does not do
                let overage = claims.get("_claim_names").and_then(|v| v.as_object()).is_some_and(|o| o.contains_key(claim));
                if overage { GroupsClaim::Unknown } else { GroupsClaim::Missing }
            }
            Some(_) => GroupsClaim::Found(Vec::new()),
        }
    }
}

/// https, or http for a loopback host (local development and tests).
pub fn endpoint_ok(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else { return false };
    if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
        return false;
    }
    match (u.scheme(), u.host()) {
        ("https", Some(_)) => true,
        ("http", Some(url::Host::Domain(d))) => d.eq_ignore_ascii_case("localhost") || d.to_ascii_lowercase().ends_with(".localhost"),
        ("http", Some(url::Host::Ipv4(ip))) => ip.is_loopback(),
        ("http", Some(url::Host::Ipv6(ip))) => ip.is_loopback(),
        _ => false,
    }
}

// -- discovery, JWKS, token endpoint ------------------------------------------------------------

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// No provider document, key set or token response is anywhere near this.
const MAX_BODY: usize = 1 << 20;
const DISCOVERY_TTL: Duration = Duration::from_secs(3600);
const JWKS_TTL: Duration = Duration::from_secs(3600);
/// An ID token naming a `kid` we do not hold refetches the JWKS, but never more often than this.
const DEFAULT_REFETCH_COOLDOWN: Duration = Duration::from_secs(30);
const CLOCK_LEEWAY_SECS: u64 = 30;

/// Why a sign-in attempt failed.
#[derive(Debug)]
pub enum OidcError {
    /// The provider could not be reached or answered with something unusable.
    Provider(String),
    /// The ID token did not validate.
    Token(String),
}

impl std::fmt::Display for OidcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OidcError::Provider(m) | OidcError::Token(m) => f.write_str(m),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

struct Cached<T> {
    value: T,
    fetched: Instant,
}

/// The verified claims of an ID token (or the userinfo fallback): what the account mapping needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    /// The provider said the email is verified.
    pub email_verified: bool,
    /// The provider sent no `email_verified` claim at all (see `OidcConfig::invite_accept_unverified_email`).
    pub email_verified_absent: bool,
    /// The `amr` claim (authentication methods, RFC 8176), empty when absent.
    pub amr: Vec<String>,
    /// The `acr` claim, when present.
    pub acr: Option<String>,
    /// The groups claim (`OIDC_GROUPS_CLAIM`), read only when a setting needs it; `Missing` otherwise.
    pub groups: GroupsClaim,
}

impl Identity {
    /// Whether the email may be used to accept the invitation whose token came with this sign-in: the
    /// provider verified it, or sent no claim at all and the operator allowed that for invitations only
    /// (`OIDC_INVITE_ACCEPT_UNVERIFIED_EMAIL`). An explicit false stays false. Everything else (linking,
    /// starting fresh, operator addresses, the allowlist) uses `email_verified` alone.
    pub fn verified_for_invitation(&self, cfg: &OidcConfig) -> bool {
        self.email_verified || (self.email_verified_absent && cfg.invite_accept_unverified_email)
    }
}

/// `amr` values (RFC 8176) that mean more than a password was used.
const MFA_AMR: &[&str] = &["mfa", "otp", "hwk", "swk", "sc", "pop", "fpt", "face", "iris", "retina", "vbm"];

impl Identity {
    /// The ID token says a second factor was used: an `amr` that names one (or two methods at once), or an
    /// `acr` the operator listed as multi-factor.
    pub fn asserts_mfa(&self, accepted_acr: &[String]) -> bool {
        self.amr.iter().any(|m| MFA_AMR.contains(&m.as_str()))
            || self.amr.iter().collect::<std::collections::HashSet<_>>().len() >= 2
            || self.acr.as_ref().is_some_and(|a| accepted_acr.iter().any(|x| x == a))
    }
}

pub struct Client {
    http: reqwest::Client,
    discovery: RwLock<Option<Cached<Discovery>>>,
    jwks: RwLock<Option<Cached<JwkSet>>>,
    refetch_cooldown_ms: std::sync::atomic::AtomicU64,
}

impl Default for Client {
    fn default() -> Self {
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("eunomia/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default();
        Client {
            http,
            discovery: RwLock::new(None),
            jwks: RwLock::new(None),
            refetch_cooldown_ms: std::sync::atomic::AtomicU64::new(DEFAULT_REFETCH_COOLDOWN.as_millis() as u64),
        }
    }
}

fn provider_err(what: &str, e: impl std::fmt::Display) -> OidcError {
    OidcError::Provider(format!("{what}: {e}"))
}

/// The response body, refusing more than [`MAX_BODY`].
async fn read_capped(mut resp: reqwest::Response) -> Result<Vec<u8>, OidcError> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| provider_err("reading the response", e))? {
        if out.len() + chunk.len() > MAX_BODY {
            return Err(OidcError::Provider("the response is too large".into()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

impl Client {
    /// Tests only: how soon an unknown `kid` may refetch the key set again.
    #[cfg(feature = "test-support")]
    pub fn set_refetch_cooldown(&self, d: Duration) {
        self.refetch_cooldown_ms.store(d.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    fn cooldown(&self) -> Duration {
        Duration::from_millis(self.refetch_cooldown_ms.load(std::sync::atomic::Ordering::Relaxed))
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str, what: &str) -> Result<T, OidcError> {
        if !endpoint_ok(url) {
            return Err(OidcError::Provider(format!("{what} is not an https URL")));
        }
        let resp = self.http.get(url).header("accept", "application/json").send().await.map_err(|e| provider_err(what, e))?;
        if !resp.status().is_success() {
            return Err(OidcError::Provider(format!("{what} answered {}", resp.status())));
        }
        let bytes = read_capped(resp).await?;
        serde_json::from_slice(&bytes).map_err(|e| provider_err(what, e))
    }

    /// The provider's discovery document, cached for an hour. A failed refresh keeps serving the old one.
    pub async fn discovery(&self, cfg: &OidcConfig) -> Result<Discovery, OidcError> {
        let fresh = |c: &Cached<Discovery>| c.fetched.elapsed() < DISCOVERY_TTL;
        if let Some(c) = self.discovery.read().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|c| fresh(c)) {
            return Ok(c.value.clone());
        }
        let url = format!("{}/.well-known/openid-configuration", cfg.issuer.trim_end_matches('/'));
        let fetched: Result<Discovery, OidcError> = async {
            let d: Discovery = self.get_json(&url, "discovery").await?;
            // the document must describe the issuer we were configured with (OIDC Discovery 4.3)
            if d.issuer != cfg.issuer {
                return Err(OidcError::Provider("the discovery document names a different issuer".into()));
            }
            for (name, u) in [("authorization_endpoint", &d.authorization_endpoint), ("token_endpoint", &d.token_endpoint), ("jwks_uri", &d.jwks_uri)] {
                if !endpoint_ok(u) {
                    return Err(OidcError::Provider(format!("{name} is not an https URL")));
                }
            }
            if d.userinfo_endpoint.as_deref().is_some_and(|u| !endpoint_ok(u)) {
                return Err(OidcError::Provider("userinfo_endpoint is not an https URL".into()));
            }
            Ok(d)
        }
        .await;
        match fetched {
            Ok(d) => {
                *self.discovery.write().unwrap_or_else(|e| e.into_inner()) = Some(Cached { value: d.clone(), fetched: Instant::now() });
                Ok(d)
            }
            Err(e) => match self.discovery.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(stale) => {
                    tracing::warn!(error = %e, "OIDC discovery refresh failed, using the cached document");
                    Ok(stale.value.clone())
                }
                None => Err(e),
            },
        }
    }

    async fn fetch_jwks(&self, uri: &str) -> Result<JwkSet, OidcError> {
        let set: JwkSet = self.get_json(uri, "jwks").await?;
        *self.jwks.write().unwrap_or_else(|e| e.into_inner()) = Some(Cached { value: set.clone(), fetched: Instant::now() });
        Ok(set)
    }

    /// The key set: cached, refetched when stale, and refetched (at most once per cooldown) when the
    /// token names a `kid` it does not contain, which is how a provider rotates keys.
    async fn key_set(&self, uri: &str, wanted_kid: Option<&str>) -> Result<JwkSet, OidcError> {
        let cached = self.jwks.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(|c| (c.value.clone(), c.fetched));
        match cached {
            None => self.fetch_jwks(uri).await,
            Some((set, fetched)) if fetched.elapsed() >= JWKS_TTL => self.fetch_jwks(uri).await.or(Ok(set)),
            Some((set, fetched)) => {
                let missing = wanted_kid.is_some_and(|k| !set.keys.iter().any(|j| j.common.key_id.as_deref() == Some(k)));
                if missing && fetched.elapsed() >= self.cooldown() { self.fetch_jwks(uri).await.or(Ok(set)) } else { Ok(set) }
            }
        }
    }

    /// Exchanges the authorization code. Returns the ID token and the access token.
    pub async fn exchange_code(&self, cfg: &OidcConfig, disc: &Discovery, code: &str, redirect_uri: &str, verifier: &str) -> Result<(String, Option<String>), OidcError> {
        let mut form: Vec<(&str, &str)> = vec![("grant_type", "authorization_code"), ("code", code), ("redirect_uri", redirect_uri), ("code_verifier", verifier)];
        let mut req = self.http.post(&disc.token_endpoint).header("accept", "application/json");
        match &cfg.client_secret {
            // client_secret_basic is the default; use _post only when the provider lists it and not basic
            Some(secret) => {
                let methods = disc.token_endpoint_auth_methods_supported.as_deref().unwrap_or(&[]);
                if !methods.is_empty() && !methods.iter().any(|m| m == "client_secret_basic") && methods.iter().any(|m| m == "client_secret_post") {
                    form.push(("client_id", &cfg.client_id));
                    form.push(("client_secret", secret));
                } else {
                    // RFC 6749 2.3.1: id and secret are form-urlencoded before they are base64'd
                    let enc = |s: &str| serde_urlencoded::to_string([("", s)]).unwrap_or_default().trim_start_matches('=').to_string();
                    req = req.basic_auth(enc(&cfg.client_id), Some(enc(secret)));
                }
            }
            None => form.push(("client_id", &cfg.client_id)),
        }
        let resp = req.form(&form).send().await.map_err(|e| provider_err("token request", e))?;
        let status = resp.status();
        let bytes = read_capped(resp).await?;
        #[derive(Deserialize)]
        struct Tok {
            id_token: Option<String>,
            access_token: Option<String>,
            error: Option<String>,
        }
        let tok: Tok = serde_json::from_slice(&bytes).map_err(|_| OidcError::Provider(format!("token endpoint answered {status} with a body that is not JSON")))?;
        if !status.is_success() {
            return Err(OidcError::Provider(format!("token endpoint answered {status} ({})", tok.error.unwrap_or_default())));
        }
        let id_token = tok.id_token.ok_or_else(|| OidcError::Provider("the token response has no id_token".into()))?;
        Ok((id_token, tok.access_token))
    }

    /// Validates an ID token and returns its claims as an [`Identity`]. `nonce` is the value the flow stored.
    pub async fn verify_id_token(&self, cfg: &OidcConfig, disc: &Discovery, token: &str, nonce: &str) -> Result<Identity, OidcError> {
        let bad = |m: &str| OidcError::Token(m.to_string());
        let header = decode_header(token).map_err(|_| bad("not a signed JWT"))?;
        // an allow-list, not a deny-list: `none` does not parse into an Algorithm at all, and HS* would let a
        // public key act as an HMAC secret
        let alg = header.alg;
        if !matches!(
            alg,
            Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512 | Algorithm::PS256 | Algorithm::PS384 | Algorithm::PS512 | Algorithm::ES256 | Algorithm::ES384 | Algorithm::EdDSA
        ) {
            return Err(bad("unsupported signing algorithm"));
        }
        let set = self.key_set(&disc.jwks_uri, header.kid.as_deref()).await?;
        let keys: Vec<_> = set
            .keys
            .iter()
            .filter(|j| header.kid.is_none() || j.common.key_id == header.kid)
            .filter(|j| j.common.public_key_use.as_ref().is_none_or(|u| matches!(u, jsonwebtoken::jwk::PublicKeyUse::Signature)))
            .filter(|j| j.common.key_algorithm.is_none_or(|a| format!("{a:?}") == format!("{alg:?}")))
            .collect();
        if keys.is_empty() {
            return Err(bad("no matching signing key"));
        }
        let mut validation = Validation::new(alg);
        validation.set_issuer(&[cfg.issuer.as_str()]);
        validation.set_audience(&[cfg.client_id.as_str()]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.validate_nbf = true;
        validation.leeway = CLOCK_LEEWAY_SECS;
        #[derive(Deserialize)]
        struct Claims {
            sub: String,
            aud: serde_json::Value,
            #[serde(default)]
            azp: Option<String>,
            #[serde(default)]
            nonce: Option<String>,
            #[serde(default)]
            email: Option<String>,
            #[serde(default)]
            email_verified: Option<serde_json::Value>,
            #[serde(default)]
            amr: Option<serde_json::Value>,
            #[serde(default)]
            acr: Option<serde_json::Value>,
            /// every other claim, for the groups claim (whose name is a setting)
            #[serde(flatten)]
            rest: serde_json::Map<String, serde_json::Value>,
        }
        let mut last = None;
        let mut claims = None;
        for jwk in keys.iter().take(8) {
            let Ok(key) = DecodingKey::from_jwk(jwk) else { continue };
            match decode::<Claims>(token, &key, &validation) {
                Ok(d) => {
                    claims = Some(d.claims);
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        let Some(c) = claims else {
            use jsonwebtoken::errors::ErrorKind::*;
            return Err(bad(match last.map(|e| e.into_kind()) {
                Some(ExpiredSignature) => "the ID token has expired",
                Some(InvalidIssuer) => "the ID token has the wrong issuer",
                Some(InvalidAudience) => "the ID token was issued for a different client",
                Some(InvalidSignature) => "the ID token signature is invalid",
                _ => "the ID token is invalid",
            }));
        };
        // several audiences: the authorized party must be us (OIDC Core 3.1.3.7); a lone azp must be us too
        let multiple = c.aud.as_array().is_some_and(|a| a.len() > 1);
        if (multiple && c.azp.is_none()) || c.azp.as_deref().is_some_and(|a| a != cfg.client_id) {
            return Err(bad("the ID token's authorized party is not this client"));
        }
        if nonce.is_empty() || !constant_time_eq(c.nonce.as_deref().unwrap_or(""), nonce) {
            return Err(bad("the ID token nonce does not match"));
        }
        if c.sub.is_empty() || c.sub.len() > 255 {
            return Err(bad("the ID token has no usable subject"));
        }
        let amr = c
            .amr
            .as_ref()
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|m| m.as_str()).take(16).map(|m| m.chars().take(32).collect()).collect())
            .unwrap_or_default();
        let acr = c.acr.as_ref().and_then(|v| v.as_str()).map(|a| a.chars().take(255).collect());
        Ok(Identity {
            issuer: cfg.issuer.clone(),
            subject: c.sub,
            email: c.email,
            email_verified: c.email_verified.as_ref().is_some_and(truthy),
            email_verified_absent: c.email_verified.is_none(),
            amr,
            acr,
            groups: if cfg.groups_wanted() { GroupsClaim::read(&c.rest, &cfg.groups_claim) } else { GroupsClaim::Missing },
        })
    }

    /// The userinfo claims, for a provider whose ID token carries no email or no groups. The subject must match the
    /// verified one; `None` when the endpoint is missing, unreachable or answers for another subject.
    pub async fn userinfo(&self, disc: &Discovery, access_token: &str, subject: &str, groups_claim: &str) -> Option<UserInfo> {
        let url = disc.userinfo_endpoint.as_deref()?;
        let resp = self.http.get(url).bearer_auth(access_token).header("accept", "application/json").send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v: serde_json::Value = serde_json::from_slice(&read_capped(resp).await.ok()?).ok()?;
        (v.get("sub").and_then(|s| s.as_str()) == Some(subject)).then(|| UserInfo {
            email: v.get("email").and_then(|e| e.as_str()).map(String::from),
            // `None` when the provider sent none
            email_verified: v.get("email_verified").filter(|c| !c.is_null()).map(truthy),
            groups: v.as_object().map_or(GroupsClaim::Missing, |o| GroupsClaim::read(o, groups_claim)),
        })
    }
}

/// What the userinfo endpoint said about the person who just signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub email: Option<String>,
    /// `None` when the provider sent no `email_verified` claim.
    pub email_verified: Option<bool>,
    pub groups: GroupsClaim,
}

/// `email_verified` is a boolean, but some providers send the string "true".
fn truthy(v: &serde_json::Value) -> bool {
    v.as_bool().unwrap_or_else(|| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true")))
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// URL-safe random string of `bytes` random bytes.
pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

/// PKCE S256 challenge for a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn mfa_is_asserted_by_amr_or_a_listed_acr() {
        let id = |amr: &[&str], acr: Option<&str>| Identity {
            issuer: "i".into(),
            subject: "s".into(),
            email: None,
            email_verified: false,
            email_verified_absent: true,
            amr: amr.iter().map(|s| s.to_string()).collect(),
            acr: acr.map(String::from),
            groups: GroupsClaim::Missing,
        };
        let gold = vec!["gold".to_string()];
        assert!(!id(&[], None).asserts_mfa(&gold));
        assert!(!id(&["pwd"], None).asserts_mfa(&gold), "a password alone is one factor");
        assert!(!id(&["pwd", "pwd"], None).asserts_mfa(&gold), "the same method twice is still one");
        assert!(id(&["mfa"], None).asserts_mfa(&[]));
        assert!(id(&["pwd", "otp"], None).asserts_mfa(&[]));
        assert!(id(&["pwd", "kba"], None).asserts_mfa(&[]), "two different methods");
        assert!(id(&["hwk"], None).asserts_mfa(&[]));
        assert!(!id(&["pwd"], Some("silver")).asserts_mfa(&gold));
        assert!(id(&["pwd"], Some("gold")).asserts_mfa(&gold));
        assert!(!id(&[], Some("gold")).asserts_mfa(&[]), "no acr counts unless the operator lists it");
    }

    fn claims(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn the_groups_claim_is_read_strictly() {
        use serde_json::json;
        let found = |v: serde_json::Value| GroupsClaim::read(&claims(json!({ "groups": v })), "groups");
        assert_eq!(found(json!(["a", "b"])), GroupsClaim::Found(vec!["a".into(), "b".into()]));
        assert_eq!(found(json!("a")), GroupsClaim::Found(vec!["a".into()]), "one string is one group");
        assert_eq!(found(json!(["a", 1, null, ["b"], {"c": 1}, true])), GroupsClaim::Found(vec!["a".into()]), "only strings count");
        assert_eq!(found(json!("a,b")), GroupsClaim::Found(vec!["a,b".into()]), "no splitting");
        assert_eq!(found(json!(5)), GroupsClaim::Found(vec![]));
        assert_eq!(found(json!({"a": 1})), GroupsClaim::Found(vec![]));
        assert_eq!(found(json!([""])), GroupsClaim::Found(vec![]), "an empty name is no group");
        assert_eq!(found(json!(["x".repeat(MAX_GROUP_LEN + 1), "ok"])), GroupsClaim::Found(vec!["ok".into()]));
        assert_eq!(GroupsClaim::read(&claims(json!({})), "groups"), GroupsClaim::Missing);
        assert_eq!(GroupsClaim::read(&claims(json!({ "groups": null })), "groups"), GroupsClaim::Missing);
        assert_eq!(GroupsClaim::read(&claims(json!({ "Groups": ["a"] })), "groups"), GroupsClaim::Missing, "the claim name is exact too");
        // Entra's pointer for a list that is too long is not "in no groups"
        let overage = claims(json!({ "_claim_names": { "groups": "src1" }, "_claim_sources": {} }));
        assert_eq!(GroupsClaim::read(&overage, "groups"), GroupsClaim::Unknown);
        assert_eq!(GroupsClaim::read(&overage, "roles"), GroupsClaim::Missing);
        assert!(GroupsClaim::Unknown.known().is_none() && GroupsClaim::Missing.known() == Some(&[][..]));
        let many: Vec<String> = (0..MAX_GROUPS + 50).map(|i| format!("g{i}")).collect();
        assert!(matches!(found(json!(many)), GroupsClaim::Found(g) if g.len() == MAX_GROUPS));
    }

    #[test]
    fn default_is_password_only() {
        let c = AuthConfig::from_vars(vars(&[])).unwrap();
        assert_eq!(c.mode, AuthMode::Password);
        assert!(c.oidc.is_none() && c.password_enabled());
    }

    #[test]
    fn modes_need_their_settings_and_typos_are_errors() {
        assert!(AuthConfig::from_vars(vars(&[("AUTH_MODE", "oicd")])).is_err());
        assert!(AuthConfig::from_vars(vars(&[("AUTH_MODE", "oidc")])).is_err());
        assert!(AuthConfig::from_vars(vars(&[("AUTH_MODE", "oidc"), ("OIDC_ISSUER", "https://idp.example")])).is_err());
        assert!(
            AuthConfig::from_vars(vars(&[("AUTH_MODE", "oidc"), ("OIDC_ISSUER", "https://idp.example"), ("OIDC_CLIENT_ID", "x"), ("OIDC_REQUIRE_MFA", "yes please")])).is_err(),
            "a mistyped MFA requirement is an error, never quietly off"
        );
        let strict = AuthConfig::from_vars(vars(&[("AUTH_MODE", "oidc"), ("OIDC_ISSUER", "https://idp.example"), ("OIDC_CLIENT_ID", "x"), ("OIDC_REQUIRE_MFA", "true"), ("OIDC_MFA_ACR", "gold, ")])).unwrap();
        let o = strict.oidc.unwrap();
        assert!(o.require_mfa_claim);
        assert_eq!(o.mfa_acr, vec!["gold".to_string()]);
        assert!(AuthConfig::from_vars(vars(&[("AUTH_MODE", "oidc"), ("OIDC_ISSUER", "http://idp.example"), ("OIDC_CLIENT_ID", "x")])).is_err(), "plain http to a remote host");
        let c = AuthConfig::from_vars(vars(&[("AUTH_MODE", " OIDC "), ("OIDC_ISSUER", "https://idp.example"), ("OIDC_CLIENT_ID", "x"), ("OIDC_PROVIDER_NAME", "Okta")])).unwrap();
        assert_eq!(c.mode, AuthMode::Oidc);
        assert!(!c.password_enabled());
        let o = c.oidc.unwrap();
        assert_eq!((o.scopes.as_str(), o.provider_name.as_str(), o.client_secret), ("openid email profile", "Okta", None));
        assert!(!o.invite_accept_unverified_email, "a missing email_verified claim is not trusted unless the operator says so");
        let c = AuthConfig::from_vars(vars(&[("AUTH_MODE", "both"), ("OIDC_ISSUER", "http://127.0.0.1:9"), ("OIDC_CLIENT_ID", "x"), ("OIDC_CLIENT_SECRET", "hunter2-secret")])).unwrap();
        assert!(c.password_enabled());
        assert!(!format!("{c:?}").contains("hunter2-secret"), "the secret is redacted in Debug");
    }

    #[test]
    fn pkce_matches_the_rfc_example() {
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn only_loopback_may_be_plain_http() {
        for ok in ["https://idp.example", "http://localhost:8040", "http://127.0.0.1:1", "http://[::1]:1"] {
            assert!(endpoint_ok(ok), "{ok}");
        }
        for bad in ["http://idp.example", "ftp://x", "https://u:p@idp.example", "javascript:alert(1)", "https://x#frag"] {
            assert!(!endpoint_ok(bad), "{bad}");
        }
    }
    #[test]
    fn space_groups_read_as_group_or_group_equals_member_and_nothing_else() {
        assert_eq!(parse_space_groups("systems").unwrap(), ["systems"]);
        assert_eq!(parse_space_groups(" systems=member , ops ,systems").unwrap(), ["systems", "ops"], "trimmed, de-duplicated, in order");
        // a group can never make an owner, and a mistyped role is an error rather than a guess
        for bad in ["systems=owner", "ops,systems=owner", "systems=admin", "systems=", "systems=Member", "=member", "", " , ", "a=b=c"] {
            assert!(parse_space_groups(bad).is_err(), "{bad:?} should be refused");
        }
        assert!(parse_space_groups(&"g".repeat(MAX_GROUP_LEN + 1)).is_err());
        // the setting asks the provider for a groups claim, and unset leaves everything as it was
        let base = [("AUTH_MODE", "oidc"), ("OIDC_ISSUER", "https://idp.example"), ("OIDC_CLIENT_ID", "x")];
        let with = |extra: &[(&'static str, &'static str)]| {
            let all: Vec<(&str, &str)> = base.iter().chain(extra.iter()).copied().collect();
            AuthConfig::from_vars(vars(&all))
        };
        let o = with(&[("OIDC_SPACE_GROUPS", "systems=member")]).unwrap().oidc.unwrap();
        assert_eq!(o.space_groups, ["systems"]);
        assert!(o.groups_wanted() && o.scopes.contains("groups"), "{}", o.scopes);
        assert!(with(&[("OIDC_SPACE_GROUPS", "systems=owner")]).is_err(), "startup refuses an owner group");
        let o = with(&[]).unwrap().oidc.unwrap();
        assert!(o.space_groups.is_empty() && !o.groups_wanted() && !o.scopes.contains("groups"));
    }
}
