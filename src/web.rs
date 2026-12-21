//! 前端檔案直接編進執行檔，部署時只有一個檔案。

use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

const INDEX: &str = include_str!("../web/index.html");
const CSS: &str = include_str!("../web/app.css");
const JS: &str = include_str!("../web/app.js");
const MANIFEST: &str = include_str!("../web/manifest.webmanifest");
const ICON_SVG: &str = include_str!("../web/icon.svg");
const ICON_192: &[u8] = include_bytes!("../web/icon-192.png");
const ICON_512: &[u8] = include_bytes!("../web/icon-512.png");

pub async fn serve(uri: Uri) -> Response {
    let (mime, body): (&str, Vec<u8>) = match uri.path() {
        "/" | "/index.html" => ("text/html; charset=utf-8", INDEX.into()),
        "/app.css" => ("text/css; charset=utf-8", CSS.into()),
        "/app.js" => ("text/javascript; charset=utf-8", JS.into()),
        "/manifest.webmanifest" => ("application/manifest+json", MANIFEST.into()),
        "/icon.svg" => ("image/svg+xml", ICON_SVG.into()),
        "/icon-192.png" => ("image/png", ICON_192.into()),
        "/icon-512.png" => ("image/png", ICON_512.into()),
        _ => return (StatusCode::NOT_FOUND, "找不到這個頁面").into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            // 升級後不要讓瀏覽器拿舊檔。
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; media-src 'self' blob:; frame-ancestors 'none'",
            ),
        ],
        body,
    )
        .into_response()
}
