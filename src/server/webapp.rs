//! App web (`/app/`) : l'app du téléphone dans un navigateur, à poser sur l'écran d'accueil. Mise dans
//! le serveur à la compilation (`build.rs`) : rien à installer à côté, toujours de sa version.

use axum::extract::Path;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

pub struct File {
    pub path: &'static str,
    pub mime: &'static str,
    pub etag: &'static str,
    pub gz: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/web_app.rs"));

/// Ce serveur contient-il l'app web ?
pub fn embedded() -> bool {
    !FILES.is_empty()
}

pub async fn index(headers: HeaderMap) -> Response {
    serve("index.html", &headers)
}

pub async fn file(Path(path): Path<String>, headers: HeaderMap) -> Response {
    serve(&path, &headers)
}

fn serve(path: &str, headers: &HeaderMap) -> Response {
    if !embedded() {
        let text = "Ce serveur a été compilé sans l'app web. Les releases la contiennent ; depuis les sources : bash mobile/tool/build-web.sh, puis recompile le serveur.";
        return (StatusCode::NOT_FOUND, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response();
    }
    let Ok(i) = FILES.binary_search_by(|f| f.path.cmp(path)) else {
        return (StatusCode::NOT_FOUND, "introuvable").into_response();
    };
    let f = &FILES[i];
    // Revérifié à chaque ouverture (« inchangé » en quelques octets) : après une mise à jour du
    // serveur, l'app est la nouvelle tout de suite.
    let common = [(header::ETAG, f.etag), (header::CACHE_CONTROL, "no-cache")];
    let known = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == f.etag));
    let mut res = if known {
        (StatusCode::NOT_MODIFIED, common).into_response()
    } else {
        (common, [(header::CONTENT_TYPE, f.mime), (header::CONTENT_ENCODING, "gzip")], f.gz).into_response()
    };
    res.headers_mut().insert(header::CONTENT_SECURITY_POLICY, policy(headers));
    res
}

/// Ce que l'app a le droit de charger : le serveur, et rien d'autre. Son moteur de dessin est du
/// WebAssembly, et écrit ses styles dans la page. Le canal est nommé en toutes lettres : d'anciens
/// Safari ne le comptent pas dans « self ».
fn policy(headers: &HeaderMap) -> HeaderValue {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))).unwrap_or_default();
    let channel = if host.is_empty() { String::new() } else { format!(" wss://{host}") };
    HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'{channel}; worker-src 'self'; manifest-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'none'"
    ))
    .unwrap_or(HeaderValue::from_static("default-src 'none'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_cannot_add_to_the_policy() {
        let with = |host: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
            policy(&h).to_str().unwrap().to_string()
        };
        assert!(with("maison.example:8130").contains("connect-src 'self' wss://maison.example:8130;"));
        assert!(with("[::1]:8130").contains(" wss://[::1]:8130;"));
        assert!(with("a; script-src *").contains("connect-src 'self';"));
    }

    #[test]
    fn the_app_is_whole_or_absent() {
        assert!(FILES.is_sorted_by(|a, b| a.path < b.path));
        if embedded() {
            for need in ["index.html", "main.dart.js", "sw.js", "manifest.json", "canvaskit/canvaskit.wasm", "version.json"] {
                assert!(FILES.iter().any(|f| f.path == need && !f.gz.is_empty()), "{need}");
            }
            let again = {
                let mut h = HeaderMap::new();
                h.insert(header::IF_NONE_MATCH, HeaderValue::from_static(FILES[0].etag));
                serve(FILES[0].path, &h)
            };
            assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
            assert_eq!(serve("../Cargo.toml", &HeaderMap::new()).status(), StatusCode::NOT_FOUND);
        }
    }
}
