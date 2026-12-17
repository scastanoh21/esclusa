//! User-facing brand and stable integration identifiers. Keep the slug stable
//! across visual changes so existing installs, state and services stay reachable.
pub const NAME: &str = "Puffkip";
pub const SLUG: &str = env!("CARGO_PKG_NAME");
pub const SERVICE: &str = "io.puffkip.daemon";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const STATE_ENV: &str = "PUFFKIP_HOME";
