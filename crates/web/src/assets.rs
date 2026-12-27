//! Embedded SPA/PWA assets (no npm/build step; `include_bytes!` into the hub
//! binary).

pub struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
    pub cache_control: &'static str,
}

pub const INDEX_HTML: &[u8] = include_bytes!("../assets/index.html");
pub const APP_JS: &[u8] = include_bytes!("../assets/app.js");
pub const AUDIO_WORKLET_JS: &[u8] = include_bytes!("../assets/audio-worklet.js");
pub const STYLE_CSS: &[u8] = include_bytes!("../assets/style.css");
pub const MANIFEST: &[u8] = include_bytes!("../assets/manifest.webmanifest");
pub const ICON_SVG: &[u8] = include_bytes!("../assets/icon.svg");
pub const ICON_192_PNG: &[u8] = include_bytes!("../assets/icon-192.png");
pub const ICON_512_PNG: &[u8] = include_bytes!("../assets/icon-512.png");
pub const DEMO_WEBM: &[u8] = include_bytes!("../assets/demo.webm");

pub const ASSETS: &[Asset] = &[
    Asset {
        path: "/",
        content_type: "text/html; charset=utf-8",
        bytes: INDEX_HTML,
        cache_control: "no-cache",
    },
    Asset {
        path: "/index.html",
        content_type: "text/html; charset=utf-8",
        bytes: INDEX_HTML,
        cache_control: "no-cache",
    },
    Asset {
        path: "/app.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: APP_JS,
        cache_control: "no-cache",
    },
    Asset {
        path: "/audio-worklet.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: AUDIO_WORKLET_JS,
        cache_control: "no-cache",
    },
    Asset {
        path: "/style.css",
        content_type: "text/css; charset=utf-8",
        bytes: STYLE_CSS,
        cache_control: "no-cache",
    },
    Asset {
        path: "/manifest.webmanifest",
        content_type: "application/manifest+json; charset=utf-8",
        bytes: MANIFEST,
        cache_control: "no-cache",
    },
    Asset {
        path: "/icon.svg",
        content_type: "image/svg+xml",
        bytes: ICON_SVG,
        cache_control: "public, max-age=3600",
    },
    Asset {
        path: "/icon-192.png",
        content_type: "image/png",
        bytes: ICON_192_PNG,
        cache_control: "public, max-age=3600",
    },
    Asset {
        path: "/icon-512.png",
        content_type: "image/png",
        bytes: ICON_512_PNG,
        cache_control: "public, max-age=3600",
    },
    Asset {
        path: "/demo.webm",
        content_type: "video/webm",
        bytes: DEMO_WEBM,
        cache_control: "public, max-age=3600",
    },
];

pub fn lookup(path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|asset| asset.path == path)
}
