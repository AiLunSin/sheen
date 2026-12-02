//! Static web assets for the Sheen GUI.
//!
//! No runtime dependencies and no business logic: `sheen-service` serves these
//! bytes, the browser talks to the service over the same JSON the CLI emits.

pub const INDEX_HTML: &str = include_str!("../assets/index.html");
pub const APP_JS: &str = include_str!("../assets/app.js");
pub const STYLE_CSS: &str = include_str!("../assets/style.css");
