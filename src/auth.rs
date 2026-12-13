// How http steps prove who they are. A step's `auth:` is `none`, the name of a profile in the
// project's settings, or the name of a key secret sent in the API key header. A profile signs in
// once per run, from a pasted token or a login request, and every step that names it reuses that.

use std::collections::BTreeMap;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What http steps send, from the project's settings.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpSettings {
    /// Header that carries a key secret.
    pub api_key_header: String,
    /// Header that carries each write's idempotency key.
    pub idempotency_header: String,
    pub profiles: BTreeMap<String, Profile>,
}

impl Default for HttpSettings {
    fn default() -> Self {
        HttpSettings {
            api_key_header: default_api_key_header(),
            idempotency_header: default_idempotency_header(),
            profiles: BTreeMap::new(),
        }
    }
}

pub fn default_api_key_header() -> String {
    "X-API-Key".into()
}

pub fn default_idempotency_header() -> String {
    "Idempotency-Key".into()
}

/// The key secret steps send when they name no `auth:`, if the environment has it.
pub const DEFAULT_KEY: &str = "API_KEY";
/// `auth: none` sends nothing.
pub const NONE: &str = "none";

/// A way to sign in, e.g. as a dashboard user. A pasted token is used when its secret is there;
/// otherwise seki logs in.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Use a token someone pastes, when its secret is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste: Option<Paste>,
    /// Otherwise log in with this request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Login>,
}

/// A token someone pasted as a secret, often one that expires, so it is checked before it is sent.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Paste {
    /// The secret that holds the token.
    pub secret: String,
    /// Sent as this cookie. Without one it goes in `Authorization: Bearer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookie: Option<String>,
    /// Claims a JWT must carry, e.g. `{token_use: id}`. Its `exp` is always checked.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub claims: BTreeMap<String, Value>,
}

/// A login request. Its body may use `${SECRET}`s.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Login {
    /// The HTTP method.
    #[serde(default = "post")]
    pub method: String,
    /// The login route, after the environment's base URL.
    pub path: String,
    /// The JSON body sent, e.g. `{email: "${USER_EMAIL}", password: "${USER_PASSWORD}"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// Where the token is in the response, e.g. `data.token`, sent as a bearer token. Without one,
    /// the cookies the response sets are the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

fn post() -> String {
    "POST".into()
}

/// What a signed-in profile adds to each request.
#[derive(Debug, Clone, PartialEq)]
pub enum Credential {
    Cookie(String),
    Bearer(String),
}

impl Credential {
    pub fn apply(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Credential::Cookie(cookie) => req.header(reqwest::header::COOKIE, cookie),
            Credential::Bearer(token) => req.bearer_auth(token),
        }
    }
}

impl Paste {
    /// The pasted text as a credential. Fails, without sending it, when it is a JWT that expired
    /// or lacks a claim: the API would only answer that no token came.
    pub fn credential(&self, pasted: &str, now: u64) -> Result<Credential, String> {
        let token = self.clean(pasted);
        self.check(token, now)?;
        Ok(match &self.cookie {
            Some(name) => Credential::Cookie(format!("{name}={token}")),
            None => Credential::Bearer(token.to_string()),
        })
    }

    /// The token alone, from what a browser shows: `name=value;`, perhaps quoted.
    fn clean<'a>(&self, pasted: &'a str) -> &'a str {
        let mut token = pasted.trim();
        if let Some(name) = &self.cookie {
            token = token.strip_prefix(&format!("{name}=")).unwrap_or(token);
        }
        token.trim_matches(|c| c == '"' || c == '\'' || c == ';')
    }

    fn check(&self, token: &str, now: u64) -> Result<(), String> {
        let secret = &self.secret;
        let claims = match jwt_claims(token) {
            Some(claims) => claims,
            None if self.claims.is_empty() => return Ok(()),
            None => return Err(format!("{secret} is not the token asked for: paste a JWT (it starts with ey)")),
        };
        for (name, want) in &self.claims {
            if &claims[name] != want {
                return Err(format!("{secret} has {name} {}, not {want}: paste the other token", claims[name]));
            }
        }
        match claims["exp"].as_u64() {
            Some(exp) if exp <= now => Err(format!("{secret} expired {} min ago: sign in again and paste the new one", (now - exp) / 60)),
            _ => Ok(()),
        }
    }
}

/// A JWT's claims, or None when token is not a JWT.
fn jwt_claims(token: &str) -> Option<Value> {
    match token.split('.').collect::<Vec<_>>()[..] {
        [_, payload, _] if token.starts_with("ey") => URL_SAFE_NO_PAD.decode(payload).ok().and_then(|b| serde_json::from_slice(&b).ok()),
        _ => None,
    }
}

/// A Cookie header value from Set-Cookie headers: each `name=value`, without attributes.
pub fn session_cookie<'a>(set_cookies: impl Iterator<Item = &'a str>) -> String {
    set_cookies
        .filter_map(|c| c.split(';').next())
        .map(str::trim)
        .filter(|c| c.contains('=') && !c.ends_with('='))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn jwt(claims: &str) -> String {
        format!("eyJhbGciOiJSUzI1NiJ9.{}.sig", URL_SAFE_NO_PAD.encode(claims))
    }

    fn paste(yaml: &str) -> Paste {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn login_cookies() {
        let headers = ["sid=abc; Path=/; HttpOnly; Secure", "refresh=def; Max-Age=3600", "cleared=; Max-Age=0"];
        assert_eq!(session_cookie(headers.into_iter()), "sid=abc; refresh=def");
        assert_eq!(session_cookie(std::iter::empty()), "");
    }

    #[test]
    fn a_pasted_token_is_cleaned_up_and_checked() {
        let p = paste("{secret: SESSION_TOKEN, cookie: sid, claims: {use: id}}");
        let token = jwt(r#"{"use":"id","exp":2000}"#);
        assert_eq!(p.credential(&format!(" sid=\"{token}\";\n"), 1000).unwrap(), Credential::Cookie(format!("sid={token}")));
        assert!(p.credential(&token, 2600).unwrap_err().contains("SESSION_TOKEN expired 10 min ago"));
        assert!(p.credential("abc", 0).unwrap_err().contains("not the token asked for"));
        assert!(p.credential(&jwt(r#"{"use":"access","exp":2000}"#), 0).unwrap_err().contains("has use \"access\", not \"id\""));
    }

    #[test]
    fn a_plain_pasted_token_goes_as_a_bearer() {
        let p = paste("{secret: TOKEN}");
        assert_eq!(p.credential(" t0k ", 0).unwrap(), Credential::Bearer("t0k".into()));
        assert!(p.credential(&jwt(r#"{"exp":10}"#), 20).is_err(), "exp is checked even when no claims are asked for");
    }
}
