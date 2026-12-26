//! Linux CLI and Dashboard composition root.
pub mod subscriptions;

pub fn merge(value: &mut serde_json::Value, extra: serde_json::Value) {
    if let (Some(object), serde_json::Value::Object(fields)) = (value.as_object_mut(), extra) {
        object.extend(fields);
    }
}
pub fn id_part(input: &str) -> anyhow::Result<&str> {
    miobridge_core::runtime::validate_key(input)?;
    anyhow::ensure!(!input.contains('/'), "非法的记录 ID");
    Ok(input)
}

pub mod dashboard;

pub mod remote;

pub mod platform;

pub mod deployments;

pub mod setup;

pub mod upgrade;
