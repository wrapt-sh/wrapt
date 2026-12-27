//! What a pasted seat credential says about its account: the plan and the email (ADR-0054).
//!
//! Everything here is pure. A Codex `auth.json` carries an `id_token` (a JWT) whose claims name
//! the ChatGPT plan and the account email; it is decoded without a signature check because the
//! value is only a label for an administrator, never a decision. A Claude Code credentials JSON
//! names the subscription, and the profile endpoint (called by the seat probe) names the email.
//! No token, claim set or response body is logged or returned from here beyond the two strings.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;
use wrapt_threads_api::{BucketProvider, ThreadsError};

use crate::seats::AccountInfo;
use crate::service::invalid;

/// Titles one word: `edu` becomes `Edu`.
fn title(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars.flat_map(char::to_lowercase))
            .collect(),
        None => String::new(),
    }
}

/// Titles a raw value that may hold underscores or dashes: `claude_max` becomes `Claude Max`.
fn title_words(raw: &str) -> String {
    raw.split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(title)
        .collect::<Vec<_>>()
        .join(" ")
}

fn non_blank(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty() && text.chars().count() <= 254).then(|| text.to_owned())
}

/// The plan label of a ChatGPT `chatgpt_plan_type`.
#[must_use]
pub fn codex_plan_label(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > 60 {
        return None;
    }
    Some(match raw.to_ascii_lowercase().as_str() {
        "free" => "ChatGPT Free".to_owned(),
        "plus" => "ChatGPT Plus".to_owned(),
        "pro" => "ChatGPT Pro".to_owned(),
        "team" => "ChatGPT Team".to_owned(),
        "business" => "ChatGPT Business".to_owned(),
        "enterprise" => "ChatGPT Enterprise".to_owned(),
        "edu" => "ChatGPT Edu".to_owned(),
        other => format!("ChatGPT {}", title_words(other)),
    })
}

/// The claims of a JWT, decoded without a signature check: labels and hints only, never a
/// decision about trust.
fn jwt_claims(token: &str) -> Option<Value> {
    let middle = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(middle.trim_end_matches('=')).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()
}

/// The claims of `tokens.id_token` in a parsed `auth.json`.
fn id_token_claims(doc: &Value) -> Option<Value> {
    jwt_claims(doc.pointer("/tokens/id_token")?.as_str()?)
}

/// The account of a Codex `auth.json`: claims of `tokens.id_token`, unverified. A malformed or
/// incomplete file gives an empty [`AccountInfo`], never an error.
#[must_use]
pub fn codex_info(auth_json: &str) -> AccountInfo {
    let claims = serde_json::from_str::<Value>(auth_json)
        .ok()
        .and_then(|doc| id_token_claims(&doc));
    let Some(claims) = claims else {
        return AccountInfo::default();
    };
    let email = non_blank(claims.get("email"))
        .or_else(|| non_blank(claims.pointer("/https:~1~1api.openai.com~1profile/email")));
    let plan = claims
        .pointer("/https:~1~1api.openai.com~1auth/chatgpt_plan_type")
        .and_then(Value::as_str)
        .and_then(codex_plan_label);
    AccountInfo { email, plan }
}

/// How a Codex `auth.json` signs in, as Codex itself resolves it (ADR-0054 amendment of
/// 2026-12-09): which credential the seat probe checks, and where. `Debug` hides the token and
/// the key.
#[derive(Clone, PartialEq, Eq)]
pub enum CodexLogin {
    /// A ChatGPT account (`codex login`): checked at ChatGPT's backend.
    ChatGpt {
        /// `tokens.access_token`.
        access_token: String,
        /// `tokens.account_id`, else the `id_token`'s `chatgpt_account_id` claim.
        account_id: Option<String>,
        /// The access token's `exp` claim, in seconds since the epoch.
        expires_at: Option<i64>,
    },
    /// An OpenAI API key (`OPENAI_API_KEY`): checked at the OpenAI API.
    ApiKey(String),
}

/// Codex refreshes a ChatGPT access token this long before it expires, and never sends one
/// inside the window (`CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES` in openai/codex).
pub const CODEX_REFRESH_WINDOW_SECONDS: i64 = 300;

impl std::fmt::Debug for CodexLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChatGpt {
                account_id,
                expires_at,
                ..
            } => f
                .debug_struct("ChatGpt")
                .field("access_token", &"<redacted>")
                .field("account_id", account_id)
                .field("expires_at", expires_at)
                .finish(),
            Self::ApiKey(_) => f.debug_tuple("ApiKey").field(&"<redacted>").finish(),
        }
    }
}

/// A non-empty string, trimmed.
fn text_value(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Whether an account id can be sent as the `chatgpt-account-id` header: 1 to 200 visible ASCII
/// characters. Codex drops a header value it cannot send, so such an id is unknown.
fn header_safe(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && id.bytes().all(|b| b.is_ascii_graphic())
}

/// Reads a Codex `auth.json` the way Codex resolves it (`resolved_mode` in openai/codex
/// `codex-rs/login/src/auth/manager.rs`): an explicit `auth_mode` of `apikey`, `chatgpt` or
/// `chatgptAuthTokens` decides; without one (absent or `null`) a non-empty `OPENAI_API_KEY` is
/// an API key and anything else is a ChatGPT login. Any other explicit mode, and a file with no
/// usable credential, is `None`. The account id is `tokens.account_id`, else the `id_token`'s
/// `chatgpt_account_id` claim.
#[must_use]
pub fn codex_login(auth_json: &str) -> Option<CodexLogin> {
    let doc: Value = serde_json::from_str(auth_json).ok()?;
    let api_key = text_value(doc.get("OPENAI_API_KEY"));
    let use_key = match doc.get("auth_mode") {
        None | Some(Value::Null) => api_key.is_some(),
        Some(Value::String(mode)) => match mode.as_str() {
            "apikey" => true,
            "chatgpt" | "chatgptAuthTokens" => false,
            _ => return None,
        },
        Some(_) => return None,
    };
    if use_key {
        return api_key.map(CodexLogin::ApiKey);
    }
    let tokens = doc.get("tokens")?.as_object()?;
    let access_token = tokens
        .get("access_token")?
        .as_str()
        .filter(|t| !t.trim().is_empty())?
        .to_owned();
    let account_id = tokens
        .get("account_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let claims = id_token_claims(&doc)?;
            claims
                .pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id")?
                .as_str()
                .map(str::to_owned)
        })
        .filter(|id| header_safe(id));
    let expires_at = jwt_claims(&access_token).and_then(|c| c.get("exp")?.as_i64());
    Some(CodexLogin::ChatGpt {
        access_token,
        account_id,
        expires_at,
    })
}

/// Whether an access token expiring at `expires_at` (seconds since the epoch) is expired, or
/// inside Codex's refresh window, at `now`. A token without a known expiry is not.
#[must_use]
pub fn codex_token_expiring(expires_at: Option<i64>, now: i64) -> bool {
    expires_at.is_some_and(|exp| exp <= now.saturating_add(CODEX_REFRESH_WINDOW_SECONDS))
}

/// A Claude secret split into the token to store and what it said about the plan.
pub struct ClaudeSecret {
    /// The bare access token: the only part that is stored.
    pub access_token: String,
    /// The plan, from a credentials JSON.
    pub plan: Option<String>,
}

impl std::fmt::Debug for ClaudeSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeSecret")
            .field("access_token", &"<redacted>")
            .field("plan", &self.plan)
            .finish()
    }
}

/// The plan label of a Claude subscription type and rate-limit tier.
fn claude_plan_label(subscription: &str, tier: Option<&str>) -> Option<String> {
    let kind = subscription.trim().to_ascii_lowercase();
    if kind.is_empty() || kind.chars().count() > 60 {
        return None;
    }
    let mut label = format!("Claude {}", title_words(&kind));
    if kind == "max" {
        let tier = tier.unwrap_or_default().to_ascii_lowercase();
        if tier.contains("max_20x") {
            label.push_str(" 20x");
        } else if tier.contains("max_5x") {
            label.push_str(" 5x");
        }
    }
    Some(label)
}

/// Reads a pasted Claude secret: a bare OAuth token, or the Claude Code credentials JSON
/// (`{"claudeAiOauth": {...}}`), of which only the access token is kept.
///
/// # Errors
/// `invalid /secret` for a JSON without an access token.
pub fn parse_claude_secret(secret: &str) -> Result<ClaudeSecret, ThreadsError> {
    let secret = secret.trim();
    if !secret.starts_with('{') {
        return Ok(ClaudeSecret {
            access_token: secret.to_owned(),
            plan: None,
        });
    }
    let no_token = || invalid("/secret", "The credentials JSON has no access token.");
    let doc: Value = serde_json::from_str(secret).map_err(|_| no_token())?;
    let oauth = doc.get("claudeAiOauth").unwrap_or(&doc);
    let token = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(no_token)?;
    let plan = oauth
        .get("subscriptionType")
        .and_then(Value::as_str)
        .and_then(|s| claude_plan_label(s, oauth.get("rateLimitTier").and_then(Value::as_str)));
    Ok(ClaudeSecret {
        access_token: token.to_owned(),
        plan,
    })
}

/// The account of an Anthropic `GET /api/oauth/profile` response.
#[must_use]
pub fn profile_info(profile: &Value) -> AccountInfo {
    let email = non_blank(profile.pointer("/account/email"));
    let by_org = profile
        .pointer("/organization/organization_type")
        .and_then(Value::as_str)
        .and_then(|t| match t {
            "claude_max" => Some("Claude Max"),
            "claude_pro" => Some("Claude Pro"),
            "claude_team" => Some("Claude Team"),
            "claude_enterprise" => Some("Claude Enterprise"),
            _ => None,
        });
    let flag = |name: &str| {
        profile
            .pointer(&format!("/account/{name}"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let plan = by_org
        .or_else(|| flag("has_claude_max").then_some("Claude Max"))
        .or_else(|| flag("has_claude_pro").then_some("Claude Pro"))
        .map(str::to_owned);
    AccountInfo { email, plan }
}

/// The default label of a bucket: `<plan> · <email>`, either part alone, or `Claude seat N`.
#[must_use]
pub fn default_label(
    plan: Option<&str>,
    email: Option<&str>,
    provider: BucketProvider,
    n: i64,
) -> String {
    // An API key has no plan or account to name it by: `Anthropic API key 2` (OS5c-1).
    if matches!(
        provider,
        BucketProvider::AnthropicApi | BucketProvider::OpenaiApi
    ) && email.is_none_or(|e| e.trim().is_empty())
    {
        return seat_label(provider, n);
    }
    let plan = plan.map(str::trim).filter(|p| !p.is_empty());
    let email = email.map(str::trim).filter(|e| !e.is_empty());
    let label = match (plan, email) {
        (Some(p), Some(e)) => format!("{p} · {e}"),
        (Some(one), None) | (None, Some(one)) => one.to_owned(),
        (None, None) => return seat_label(provider, n),
    };
    label.chars().take(100).collect()
}

/// `Claude seat 3`, `Codex seat 3`, `Anthropic API key 3` or `OpenAI API key 3`.
#[must_use]
pub fn seat_label(provider: BucketProvider, n: i64) -> String {
    match provider {
        BucketProvider::Anthropic => format!("Claude seat {n}"),
        BucketProvider::Openai => format!("Codex seat {n}"),
        BucketProvider::AnthropicApi => format!("Anthropic API key {n}"),
        BucketProvider::OpenaiApi => format!("OpenAI API key {n}"),
    }
}

/// The plan label of an API-key account: billed per use, no plan to read (ADR-0118 D5).
pub const API_KEY_PLAN: &str = "API key";

/// Checks a pasted API key (`anthropic_api_key`, `openai_api_key`) without parsing it further:
/// 20 to 400 printable ASCII characters and no whitespace inside. The error never echoes it.
///
/// # Errors
/// [`ThreadsError::Invalid`] on `/credential/secret` when it cannot be a key.
pub fn check_api_key(secret: &str) -> Result<(), ThreadsError> {
    let ok = (20..=400).contains(&secret.len()) && secret.bytes().all(|b| b.is_ascii_graphic());
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "/credential/secret",
            "Paste the whole API key: 20 to 400 characters with no spaces.",
        ))
    }
}

/// A bucket label with every email address left out, for audit rows, events and thread views: a
/// default label is `<plan> · <email>`, and an email is personal data that stays in the pool
/// screens. `Claude Max · alice@acme.example` becomes `Claude Max`; a label that is only an email
/// becomes `Seat`.
#[must_use]
pub fn public_label(label: &str) -> String {
    if !label.contains('@') {
        return label.to_owned();
    }
    let kept: Vec<&str> = label
        .split(' ')
        .filter(|word| !word.contains('@') && *word != "·")
        .collect();
    let text = kept.join(" ");
    if text.trim().is_empty() {
        "Seat".to_owned()
    } else {
        text
    }
}

/// A rough email check for an administrator's input.
#[must_use]
pub fn looks_like_email(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 254 || text.chars().any(char::is_whitespace) {
        return false;
    }
    match text.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !domain.contains('@')
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn jwt(claims: &Value) -> String {
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        format!("{}.{}.sig", part(&json!({"alg": "none"})), part(claims))
    }

    fn auth(claims: &Value) -> String {
        json!({"tokens": {"id_token": jwt(claims), "access_token": "a", "refresh_token": "r"}})
            .to_string()
    }

    #[test]
    fn codex_reads_email_and_plan_from_the_id_token() {
        let info = codex_info(&auth(&json!({
            "email": "alice@acme.example",
            "https://api.openai.com/auth": {"chatgpt_plan_type": "plus"}
        })));
        assert_eq!(info.email.as_deref(), Some("alice@acme.example"));
        assert_eq!(info.plan.as_deref(), Some("ChatGPT Plus"));
    }

    #[test]
    fn codex_falls_back_to_the_profile_claim() {
        let info = codex_info(&auth(&json!({
            "https://api.openai.com/profile": {"email": "bob@acme.example"},
            "https://api.openai.com/auth": {"chatgpt_plan_type": "pro"}
        })));
        assert_eq!(info.email.as_deref(), Some("bob@acme.example"));
        assert_eq!(info.plan.as_deref(), Some("ChatGPT Pro"));
    }

    /// A far-future `exp` (2100-01-01) for a fictional access token.
    const FAR: i64 = 4_102_444_800;

    fn access_token(exp: Option<i64>) -> String {
        match exp {
            Some(exp) => jwt(&json!({"exp": exp, "sub": "fictional"})),
            None => jwt(&json!({"sub": "fictional"})),
        }
    }

    fn claim_id_token(account: &str) -> String {
        jwt(&json!({"https://api.openai.com/auth": {"chatgpt_account_id": account}}))
    }

    #[test]
    fn a_codex_login_file_is_a_chatgpt_login_with_its_account() {
        // The shape `codex login` writes: `auth_mode`, a null key, tokens with the account.
        let access = access_token(Some(FAR));
        let text = json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {
                "id_token": claim_id_token("acct-from-claim"),
                "access_token": access,
                "refresh_token": "rt-0000000000",
                "account_id": "acct-1234-example"
            },
            "last_refresh": "2026-12-01T00:00:00Z"
        })
        .to_string();
        assert_eq!(
            codex_login(&text),
            Some(CodexLogin::ChatGpt {
                access_token: access,
                account_id: Some("acct-1234-example".to_owned()),
                expires_at: Some(FAR),
            })
        );
    }

    #[test]
    fn the_account_falls_back_to_the_id_token_claim() {
        let access = access_token(Some(FAR));
        for tokens in [
            json!({"id_token": claim_id_token("acct-claim-example"), "access_token": access}),
            json!({"id_token": claim_id_token("acct-claim-example"), "access_token": access, "account_id": ""}),
            json!({"id_token": claim_id_token("acct-claim-example"), "access_token": access, "account_id": null}),
        ] {
            let text = json!({"tokens": tokens}).to_string();
            let Some(CodexLogin::ChatGpt { account_id, .. }) = codex_login(&text) else {
                panic!("a ChatGPT login: {text}");
            };
            assert_eq!(account_id.as_deref(), Some("acct-claim-example"), "{text}");
        }
    }

    #[test]
    fn an_account_that_cannot_be_a_header_is_unknown() {
        let access = access_token(Some(FAR));
        let long = "a".repeat(201);
        for tokens in [
            json!({"access_token": access}),
            json!({"access_token": access, "id_token": "nodots"}),
            json!({"access_token": access, "account_id": "acct 1234"}),
            // A stored id is used before the claim, as Codex does, even when it cannot be sent.
            json!({"access_token": access, "account_id": "acct 1234", "id_token": claim_id_token("acct-claim")}),
            json!({"access_token": access, "account_id": " acct-1234"}),
            json!({"access_token": access, "account_id": "acct\u{7}1234"}),
            json!({"access_token": access, "account_id": "acct-é"}),
            json!({"access_token": access, "account_id": long}),
            json!({"access_token": access, "account_id": 5}),
            json!({"access_token": access, "id_token": claim_id_token("acct\nx")}),
        ] {
            let text = json!({"tokens": tokens}).to_string();
            let Some(CodexLogin::ChatGpt { account_id, .. }) = codex_login(&text) else {
                panic!("a ChatGPT login: {text}");
            };
            assert_eq!(account_id, None, "{text}");
        }
    }

    #[test]
    fn an_api_key_wins_as_codex_resolves_it() {
        let key = || CodexLogin::ApiKey("sk-test-0000000000".to_owned());
        let tokens = json!({"access_token": access_token(Some(FAR)), "account_id": "acct-1"});
        let chatgpt = |mode: serde_json::Value| {
            json!({"auth_mode": mode, "OPENAI_API_KEY": "sk-test-0000000000", "tokens": tokens})
                .to_string()
        };
        // Only a key; a key beside tokens without a mode (Codex: `ApiKey`); an explicit mode.
        assert_eq!(
            codex_login(r#"{"OPENAI_API_KEY": " sk-test-0000000000 "}"#),
            Some(key())
        );
        assert_eq!(
            codex_login(
                &json!({"OPENAI_API_KEY": "sk-test-0000000000", "tokens": tokens}).to_string()
            ),
            Some(key())
        );
        assert_eq!(codex_login(&chatgpt(json!("apikey"))), Some(key()));
        // `auth_mode` ChatGPT wins over a key; `null` is an absent mode.
        for mode in [json!("chatgpt"), json!("chatgptAuthTokens")] {
            assert!(
                matches!(
                    codex_login(&chatgpt(mode.clone())),
                    Some(CodexLogin::ChatGpt { .. })
                ),
                "{mode}"
            );
        }
        assert_eq!(codex_login(&chatgpt(serde_json::Value::Null)), Some(key()));
        // An empty key is no key.
        assert!(matches!(
            codex_login(&json!({"OPENAI_API_KEY": "", "tokens": tokens}).to_string()),
            Some(CodexLogin::ChatGpt { .. })
        ));
        // `apikey` without a key has nothing to check.
        assert_eq!(
            codex_login(&json!({"auth_mode": "apikey", "tokens": tokens}).to_string()),
            None
        );
    }

    #[test]
    fn an_unsupported_auth_mode_is_none() {
        // Codex refuses an unknown mode, and its other modes carry nothing this check can use.
        let tokens = json!({"access_token": access_token(Some(FAR))});
        for mode in [
            json!("personalAccessToken"),
            json!("headers"),
            json!("chatgtp"),
            json!(5),
        ] {
            let text = json!({"auth_mode": mode, "OPENAI_API_KEY": "sk-test-0000000000", "tokens": tokens})
                .to_string();
            assert_eq!(codex_login(&text), None, "{text}");
        }
    }

    #[test]
    fn nothing_usable_is_none() {
        for text in [
            "",
            "not json",
            "[]",
            "{}",
            r#"{"OPENAI_API_KEY": null}"#,
            r#"{"tokens": "x"}"#,
            r#"{"tokens": {"access_token": ""}}"#,
            r#"{"tokens": {"access_token": 5}}"#,
            r#"{"tokens": {"refresh_token": "r"}}"#,
        ] {
            assert_eq!(codex_login(text), None, "{text}");
        }
    }

    #[test]
    fn the_expiry_is_the_access_tokens_exp() {
        let expiry = |access: &str| match codex_login(
            &json!({"tokens": {"access_token": access}}).to_string(),
        ) {
            Some(CodexLogin::ChatGpt { expires_at, .. }) => expires_at,
            other => panic!("a ChatGPT login: {other:?}"),
        };
        assert_eq!(
            expiry(&access_token(Some(1_000_000_000))),
            Some(1_000_000_000)
        );
        assert_eq!(expiry(&access_token(None)), None);
        assert_eq!(expiry("opaque-fictional-token"), None);
        assert_eq!(expiry(&jwt(&json!({"exp": "1000000000"}))), None);
    }

    #[test]
    fn a_token_inside_codexs_refresh_window_is_expiring() {
        let now = 1_800_000_000;
        assert!(codex_token_expiring(Some(now - 1), now));
        assert!(codex_token_expiring(Some(now), now));
        assert!(codex_token_expiring(Some(now + 300), now));
        assert!(!codex_token_expiring(Some(now + 301), now));
        assert!(!codex_token_expiring(None, now));
    }

    #[test]
    fn a_codex_login_never_prints_its_secret() {
        let login = CodexLogin::ChatGpt {
            access_token: "at-0000000000".to_owned(),
            account_id: Some("acct-1234-example".to_owned()),
            expires_at: Some(FAR),
        };
        let debug = format!("{login:?}");
        assert!(!debug.contains("at-0000000000"), "{debug}");
        assert!(debug.contains("acct-1234-example"), "{debug}");
        let debug = format!("{:?}", CodexLogin::ApiKey("sk-test-0000000000".to_owned()));
        assert!(!debug.contains("sk-test-0000000000"), "{debug}");
    }

    #[test]
    fn codex_malformed_input_is_empty_never_an_error() {
        for text in [
            "",
            "not json",
            "{}",
            r#"{"tokens": {"id_token": "nodots"}}"#,
            r#"{"tokens": {"id_token": "a.!!!.c"}}"#,
            r#"{"tokens": {"id_token": 5}}"#,
        ] {
            assert_eq!(codex_info(text), AccountInfo::default(), "{text}");
        }
    }

    #[test]
    fn codex_plan_labels() {
        for (raw, label) in [
            ("free", "ChatGPT Free"),
            ("plus", "ChatGPT Plus"),
            ("pro", "ChatGPT Pro"),
            ("team", "ChatGPT Team"),
            ("business", "ChatGPT Business"),
            ("enterprise", "ChatGPT Enterprise"),
            ("edu", "ChatGPT Edu"),
            ("PLUS", "ChatGPT Plus"),
            ("self_serve_business", "ChatGPT Self Serve Business"),
        ] {
            assert_eq!(codex_plan_label(raw).as_deref(), Some(label));
        }
        assert_eq!(codex_plan_label("  "), None);
    }

    #[test]
    fn claude_bare_token_is_trimmed() {
        let s = parse_claude_secret("  sk-ant-oat01-fictional-1234\n").unwrap();
        assert_eq!(s.access_token, "sk-ant-oat01-fictional-1234");
        assert_eq!(s.plan, None);
    }

    #[test]
    fn claude_credentials_json_keeps_only_the_access_token() {
        let text = json!({"claudeAiOauth": {
            "accessToken": "sk-ant-oat01-fictional-1234",
            "refreshToken": "sk-ant-ort01-fictional-9999",
            "expiresAt": 1_900_000_000_000_i64,
            "scopes": ["user:inference", "user:profile"],
            "subscriptionType": "max",
            "rateLimitTier": "default_claude_max_5x"
        }})
        .to_string();
        let s = parse_claude_secret(&text).unwrap();
        assert_eq!(s.access_token, "sk-ant-oat01-fictional-1234");
        assert_eq!(s.plan.as_deref(), Some("Claude Max 5x"));
        assert!(!format!("{s:?}").contains("fictional"));
    }

    #[test]
    fn claude_plan_from_subscription_type() {
        let plan = |t: &str, tier: &str| {
            parse_claude_secret(
                &json!({"claudeAiOauth": {"accessToken": "t", "subscriptionType": t, "rateLimitTier": tier}})
                    .to_string(),
            )
            .unwrap()
            .plan
        };
        assert_eq!(
            plan("pro", "default_claude_ai").as_deref(),
            Some("Claude Pro")
        );
        assert_eq!(
            plan("max", "default_claude_max_20x").as_deref(),
            Some("Claude Max 20x")
        );
        assert_eq!(plan("max", "").as_deref(), Some("Claude Max"));
        assert_eq!(plan("team", "x_max_5x").as_deref(), Some("Claude Team"));
        assert_eq!(plan("enterprise", "").as_deref(), Some("Claude Enterprise"));
        assert_eq!(plan("startup", "").as_deref(), Some("Claude Startup"));
    }

    #[test]
    fn claude_json_without_a_token_is_invalid() {
        for text in [
            "{}",
            r#"{"claudeAiOauth": {}}"#,
            r#"{"claudeAiOauth": {"accessToken": " "}}"#,
            "{broken",
        ] {
            match parse_claude_secret(text) {
                Err(ThreadsError::Invalid(errors)) => {
                    assert_eq!(errors[0].pointer, "/secret");
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn profile_maps_email_and_plan() {
        let info = profile_info(&json!({
            "account": {"email": "alice@acme.example", "has_claude_pro": true},
            "organization": {"organization_type": "claude_max"}
        }));
        assert_eq!(info.email.as_deref(), Some("alice@acme.example"));
        assert_eq!(info.plan.as_deref(), Some("Claude Max"));
        let flags =
            profile_info(&json!({"account": {"has_claude_max": false, "has_claude_pro": true}}));
        assert_eq!(flags.plan.as_deref(), Some("Claude Pro"));
        assert_eq!(flags.email, None);
        assert_eq!(profile_info(&json!([])), AccountInfo::default());
    }

    #[test]
    fn default_labels() {
        let a = BucketProvider::Anthropic;
        assert_eq!(
            default_label(Some("Claude Max"), Some("alice@acme.example"), a, 1),
            "Claude Max · alice@acme.example"
        );
        assert_eq!(default_label(Some("Claude Pro"), None, a, 1), "Claude Pro");
        assert_eq!(
            default_label(None, Some("alice@acme.example"), a, 1),
            "alice@acme.example"
        );
        assert_eq!(default_label(None, None, a, 3), "Claude seat 3");
        assert_eq!(
            default_label(Some(" "), None, BucketProvider::Openai, 2),
            "Codex seat 2"
        );
    }

    #[test]
    fn public_labels_carry_no_email() {
        assert_eq!(
            public_label("Claude Max · alice@acme.example"),
            "Claude Max"
        );
        assert_eq!(
            public_label("Claude Max · alice@acme.example (2)"),
            "Claude Max (2)"
        );
        assert_eq!(public_label("alice@acme.example"), "Seat");
        assert_eq!(public_label("claude-pool-01"), "claude-pool-01");
    }

    #[test]
    fn email_shape() {
        assert!(looks_like_email("a@b.example"));
        for bad in [
            "",
            "a",
            "a@b",
            "@b.example",
            "a b@c.example",
            "a@@b.example",
            "a@.example",
        ] {
            assert!(!looks_like_email(bad), "{bad}");
        }
    }
}
