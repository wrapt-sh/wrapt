//! Server-rendered pages (ADR-0018: a nonce for the one inline style; scripts only on the CLI
//! consent page, by nonce).

use axum::body::Body;
use axum::response::Response;
use http::{HeaderValue, StatusCode, header};

use crate::secrets::{b64, random};

/// HTML-escapes `text` for element content and quoted attribute values.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = "body{font:16px/1.5 system-ui,sans-serif;margin:0;display:grid;min-height:100vh;place-items:center;background:#f6f7f9;color:#14161a}\
main{width:min(26rem,calc(100vw - 2rem));padding:1.5rem;background:#fff;border:1px solid #d8dce3;border-radius:.5rem}\
h1{font-size:1.25rem;margin:0 0 1rem}p{margin:.5rem 0}\
a.button,button{display:block;box-sizing:border-box;width:100%;margin:.5rem 0;padding:.6rem .8rem;font:inherit;text-align:center;text-decoration:none;color:#fff;background:#1f4fd8;border:0;border-radius:.375rem;cursor:pointer}\
button.secondary{color:#14161a;background:#e8ebf0}code{font-size:.9rem}\
label{display:block;margin:.5rem 0;font-size:.875rem}\
input{display:block;box-sizing:border-box;width:100%;margin-top:.25rem;padding:.55rem .7rem;font:inherit;color:inherit;background:transparent;border:1px solid #d8dce3;border-radius:.375rem}\
@media (prefers-color-scheme:dark){body{background:#0e1013;color:#e8ebf0}main{background:#171a1f;border-color:#2b3038}button.secondary{color:#e8ebf0;background:#2b3038}input{border-color:#2b3038}}";

/// The card of `mockup/onboarding.js` (`.ob-card`, tokens of `mockup/styles.css`): the quiet,
/// near-black system of the app, light and dark. Used by pages that the mockup specifies.
const CARD_STYLE: &str = ":root{--bg:#fff;--surface:#fff;--sunken:#f5f5f4;--line:#e8e8e6;--line-2:#d9d9d6;--fg:#1a1a19;--fg-2:#5f5f5c;--fg-3:#737370;--primary:#1a1a19;--primary-hover:#3a3a38;--on-primary:#fff;--accent:#1a1a19;--bad-ink:#c73636}\
@media (prefers-color-scheme:dark){:root{--bg:#1b1b1b;--surface:#202020;--sunken:#161616;--line:#2a2a2a;--line-2:#383838;--fg:#ececea;--fg-2:#a8a8a4;--fg-3:#8c8c88;--primary:#ececea;--primary-hover:#fff;--on-primary:#141414;--accent:#ececea;--bad-ink:#f07272}}\
html{background:var(--bg)}body{font:13px/1.5 -apple-system,BlinkMacSystemFont,'SF Pro Text','Inter','Segoe UI',ui-sans-serif,sans-serif;-webkit-font-smoothing:antialiased;margin:0;padding:0 16px 56px;display:flex;flex-direction:column;align-items:center;min-height:100vh;box-sizing:border-box;background:var(--bg);color:var(--fg)}\
main{width:min(420px,100%);margin-top:72px;padding:28px;box-sizing:border-box;display:flex;flex-direction:column;gap:18px;background:var(--surface);border:1px solid var(--line);border-radius:12px}\
.brand{display:flex;align-items:center;gap:8px;font-size:15px}.brand svg{width:26px;height:26px;flex:none}\
.text{display:flex;flex-direction:column;gap:6px}h1{margin:0;font-size:20px;line-height:1.25;font-weight:600;letter-spacing:-.012em}p{margin:0}.muted{color:var(--fg-2)}.faint{color:var(--fg-3)}\
form{display:flex;flex-direction:column;gap:18px}.field{display:flex;flex-direction:column;gap:5px}.field label,.field .lbl{font-size:12px;font-weight:500;color:var(--fg-2)}\
input{font:inherit;color:inherit;box-sizing:border-box;width:100%;height:28px;padding:0 9px;background:var(--surface);border:1px solid var(--line-2);border-radius:7px}\
input:focus{outline:0;border-color:var(--accent);box-shadow:0 0 0 3px color-mix(in oklab,var(--accent) 22%,transparent)}\
label.inline{display:flex;align-items:center;gap:8px;padding:3px 0;font-size:13px;font-weight:400;color:inherit}\
input[type=checkbox],input[type=radio]{width:15px;height:15px;margin:0;padding:0;accent-color:var(--accent)}\
button{font:inherit;display:flex;align-items:center;justify-content:center;box-sizing:border-box;width:100%;height:34px;padding:0 11px;font-size:13px;font-weight:500;color:var(--on-primary);background:var(--primary);border:1px solid var(--primary);border-radius:6px;cursor:pointer}button:hover{background:var(--primary-hover);border-color:var(--primary-hover)}\
.fine{font-size:12px;text-align:center}[role=status]{color:var(--bad-ink)}[hidden]{display:none!important}\
.logo-edge{stroke:transparent}@media (prefers-color-scheme:dark){.logo-edge{stroke:rgba(255,255,255,.22)}}";

/// The brand mark of the mockup (`LOGO` in `mockup/app.js`) and its name.
const BRAND: &str = "<div class=\"brand\"><svg viewBox=\"0 0 64 64\" aria-hidden=\"true\"><rect width=\"64\" height=\"64\" rx=\"15\" fill=\"#17181c\"/><rect class=\"logo-edge\" x=\".5\" y=\".5\" width=\"63\" height=\"63\" rx=\"14.5\" fill=\"none\"/><g fill=\"none\" stroke-width=\"8.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\"><path d=\"M13 19 L23.5 46 L32 27\" stroke=\"#8ea2f0\"/><path d=\"M32 27 L40.5 46 L51 19\" stroke=\"#8ea2f0\"/><path d=\"M13 19 L23.5 46\" stroke=\"#fff\"/><path d=\"M32 27 L40.5 46\" stroke=\"#fff\"/></g></svg><b>Wrapt</b></div>";

/// A complete HTML page. `body` is trusted markup: callers escape every interpolated value.
pub(crate) fn page(status: StatusCode, title: &str, body: &str) -> Response {
    render(status, title, body, None)
}

/// A page with one inline script, which the policy allows by nonce, and `fetch` to the page's
/// own origin (`connect-src 'self'`). `script` is trusted, static source: never request data.
pub(crate) fn page_with_script(
    status: StatusCode,
    title: &str,
    body: &str,
    script: &'static str,
) -> Response {
    render(status, title, body, Some(script))
}

/// A page drawn as the mockup's card: the brand, then `body`, which carries its own `<h1>`.
/// `body` is trusted markup, as for [`page`].
pub(crate) fn card(status: StatusCode, title: &str, body: &str) -> Response {
    render_as(status, title, body, None, true)
}

/// [`card`] with a trusted, static inline script, as for [`page_with_script`].
pub(crate) fn card_with_script(
    status: StatusCode,
    title: &str,
    body: &str,
    script: &'static str,
) -> Response {
    render_as(status, title, body, Some(script), true)
}

fn render(status: StatusCode, title: &str, body: &str, script: Option<&'static str>) -> Response {
    render_as(status, title, body, script, false)
}

fn render_as(
    status: StatusCode,
    title: &str,
    body: &str,
    script: Option<&'static str>,
    card: bool,
) -> Response {
    // 16 random bytes; if the system source fails the page still renders with a constant nonce
    // the policy would then refuse, so the inline style is dropped rather than trusted.
    let nonce = random::<16>().map(|n| b64(&n)).unwrap_or_default();
    let script_tag = script
        .map(|source| format!("<script nonce=\"{nonce}\">{source}</script>"))
        .unwrap_or_default();
    let (style, inner) = if card {
        (CARD_STYLE, format!("{BRAND}{body}"))
    } else {
        (STYLE, format!("<h1>{}</h1>{body}", escape(title)))
    };
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title}</title><style nonce=\"{nonce}\">{style}</style></head>\
         <body><main>{inner}</main>{script_tag}</body></html>",
        title = escape(title),
    );
    let scripts = if script.is_some() {
        format!("script-src 'nonce-{nonce}'; connect-src 'self'; ")
    } else {
        String::new()
    };
    let csp = format!(
        "default-src 'none'; style-src 'nonce-{nonce}'; {scripts}form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
    );
    let mut response = Response::new(Body::from(html));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(value) = HeaderValue::from_str(&csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn escapes_markup_and_quotes() {
        assert_eq!(
            escape("<script>alert(\"x\")</script> & 'y'"),
            "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; &#39;y&#39;"
        );
    }
}
