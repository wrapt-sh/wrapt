//! Which of two Codex `auth.json` documents of one login is newer (ADR-0054 "Amendment
//! (2026-12-09)"): the pool keeps the newer pair when several threads of a host runner write back
//! one shared file. threadd has the same rule (`wrapt-threadd` `codex_login::newer`).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

/// The access token's JWT `exp` (seconds), decoded without a signature check and never logged.
fn access_token_exp(doc: &Value) -> Option<i64> {
    let token = doc.pointer("/tokens/access_token")?.as_str()?;
    let middle = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(middle.trim_end_matches('=')).ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?;
    #[allow(clippy::cast_possible_truncation)]
    exp.as_i64().or_else(|| exp.as_f64().map(|f| f as i64))
}

fn last_refresh(doc: &Value) -> Option<jiff::Timestamp> {
    doc.get("last_refresh")?.as_str()?.parse().ok()
}

/// Whether `new` is newer than `old`: `Some(true)` newer, `Some(false)` known to be not newer
/// (older or as new), `None` when nothing tells (no access-token `exp` and no `last_refresh` on
/// both sides, such as an API-key file, or a document that is not a JSON object).
///
/// The access token's `exp` decides first: OpenAI stamps it at every refresh. On a tie, or when a
/// side has none, `last_refresh` decides: Codex writes it at every login and refresh.
#[must_use]
pub fn codex_newer(new: &str, old: &str) -> Option<bool> {
    let parse = |s: &str| {
        serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
    };
    let (new, old) = (parse(new)?, parse(old)?);
    let (new_exp, old_exp) = (access_token_exp(&new), access_token_exp(&old));
    if let (Some(a), Some(b)) = (new_exp, old_exp)
        && a != b
    {
        return Some(a > b);
    }
    let (new_at, old_at) = (last_refresh(&new), last_refresh(&old));
    if let (Some(a), Some(b)) = (new_at, old_at)
        && a != b
    {
        return Some(a > b);
    }
    let comparable =
        (new_exp.is_some() && old_exp.is_some()) || (new_at.is_some() && old_at.is_some());
    comparable.then_some(false)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::codex_newer;
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::json;

    fn jwt(exp: i64) -> String {
        let part = |v: serde_json::Value| URL_SAFE_NO_PAD.encode(v.to_string());
        format!(
            "{}.{}.sig",
            part(json!({"alg": "none"})),
            part(json!({"exp": exp, "sub": "fictional"}))
        )
    }

    fn doc(exp: Option<i64>, last_refresh: Option<&str>) -> String {
        let mut v = json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": null, "tokens": {
            "account_id": "acct-fictional-0", "refresh_token": "rt-fictional"}});
        v["tokens"]["access_token"] =
            exp.map_or_else(|| json!("opaque-fictional"), |e| json!(jwt(e)));
        if let Some(t) = last_refresh {
            v["last_refresh"] = json!(t);
        }
        v.to_string()
    }

    #[test]
    fn a_later_access_token_expiry_is_newer_and_decides_first() {
        let old = doc(Some(1_900_000_000), Some("2026-12-09T12:00:00Z"));
        let new = doc(Some(1_900_003_600), Some("2026-12-09T11:00:00Z"));
        assert_eq!(codex_newer(&new, &old), Some(true));
        assert_eq!(codex_newer(&old, &new), Some(false));
    }

    #[test]
    fn an_equal_or_missing_expiry_falls_to_last_refresh() {
        let a = doc(Some(1_900_000_000), Some("2026-12-09T12:00:00Z"));
        let b = doc(Some(1_900_000_000), Some("2026-12-09T13:00:00.5Z"));
        assert_eq!(codex_newer(&b, &a), Some(true));
        assert_eq!(codex_newer(&a, &b), Some(false));
        let opaque = doc(None, Some("2026-12-09T14:00:00Z"));
        assert_eq!(codex_newer(&opaque, &a), Some(true));
        assert_eq!(codex_newer(&a, &opaque), Some(false));
    }

    #[test]
    fn equal_on_everything_is_not_newer() {
        let a = doc(Some(1_900_000_000), Some("2026-12-09T12:00:00Z"));
        let mut other: serde_json::Value = serde_json::from_str(&a).unwrap();
        other["tokens"]["refresh_token"] = json!("rt-fictional-other");
        assert_eq!(codex_newer(&other.to_string(), &a), Some(false));
        let exp_only = doc(Some(1_900_000_000), None);
        assert_eq!(codex_newer(&exp_only, &a), Some(false));
    }

    #[test]
    fn nothing_comparable_is_unknown_and_bad_input_does_not_panic() {
        let key = json!({"OPENAI_API_KEY": "sk-fictional"}).to_string();
        let other = json!({"OPENAI_API_KEY": "sk-other"}).to_string();
        assert_eq!(codex_newer(&key, &other), None);
        let a = doc(Some(1_900_000_000), None);
        let b = doc(None, Some("2026-12-09T12:00:00Z"));
        assert_eq!(codex_newer(&a, &b), None);
        assert_eq!(codex_newer("not json", &a), None);
        assert_eq!(codex_newer(&a, "[]"), None);
        let bad_jwt = json!({"tokens": {"access_token": "a.%%%.c"}, "last_refresh": "nope"});
        assert_eq!(codex_newer(&bad_jwt.to_string(), &a), None);
    }
}
