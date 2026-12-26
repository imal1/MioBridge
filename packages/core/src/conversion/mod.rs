mod uri;
pub use uri::{normalize_fingerprint, normalize_vmess, parse_uri};

pub const RESERVED: [&str; 7] = [
    "DIRECT",
    "REJECT",
    "REJECT-DROP",
    "PASS",
    "PASS-RULE",
    "COMPATIBLE",
    "GLOBAL",
];
pub const PLACEHOLDER: &str = "__MIOBRIDGE_NODES__";

use serde_json::Value;
pub fn references(proxy: &Value) -> impl Iterator<Item = (&String, &Value)> {
    proxy.as_object().into_iter().flatten().filter(|(key, v)| {
        *v != ""
            && matches!(
                key.to_ascii_lowercase().replace('_', "-").as_str(),
                "dialer-proxy" | "underlying-proxy"
            )
    })
}

pub fn stable_json(value: &Value) -> String {
    let mut value = value.clone();
    value.sort_all_objects();
    value.to_string()
}

pub mod sources;
pub use sources::Source;
