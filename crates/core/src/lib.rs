//! Configuration, events and shared errors for screen-cast. No OS code.

#![forbid(unsafe_code)]

pub mod approval;
pub mod connection;

/// User-facing settings. The fields grow as features land.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Name shown to nearby devices when they look for a display.
    pub device_name: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device_name: "screen-cast".to_owned(),
        }
    }
}

/// Errors shared across crates. Variants are added with the code that raises them.
#[derive(Debug, thiserror::Error)]
pub enum Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_device_name() {
        assert_eq!(Config::default().device_name, "screen-cast");
    }
}
