//! Extensible protocol & vehicle add-on SDK for `openport2`.
//!
//! Keeps vehicle/OEM protocols completely independent from the OpenPort 2.0 hardware gateway.
//! Protocols can be plugged in via:
//! 1. Compiled Rust add-on crates implementing [`ProtocolAddon`] (e.g., `openport2-addon-subaru`, `openport2-addon-ford`),
//! 2. Declarative `.toml` vehicle profiles in `./addons/` or `~/.config/openport2/addons/`, or
//! 3. External executables named `openport2-<name>` (any language) talking through the session daemon.

pub mod obd2;
pub mod profile;
pub mod uds;
pub mod workflow;

use openport2_core::{OpenPort2, OpenPortError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Metadata describing an independent protocol/vehicle add-on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddonMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub supported_buses: Vec<String>,
    pub actions: Vec<AddonActionSpec>,
}

/// Self-describing action specification (used by CLI help, JSON schemas, and MCP tool generation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddonActionSpec {
    pub name: String,
    pub summary: String,
    /// Safety tier: `read_only`, `active`, or `high_risk`.
    pub safety_tier: String,
}

/// Trait implemented by independent protocol & OEM add-ons.
pub trait ProtocolAddon: Send + Sync {
    fn metadata(&self) -> AddonMetadata;

    fn execute(&self, dev: &mut OpenPort2, action: &str, args: &Value) -> Result<Value>;
}

/// Central registry combining compiled Rust add-ons, declarative TOML profiles, and external plugins.
#[derive(Default)]
pub struct AddonRegistry {
    builtins: BTreeMap<String, Box<dyn ProtocolAddon>>,
}

impl AddonRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, addon: Box<dyn ProtocolAddon>) {
        let id = addon.metadata().id;
        self.builtins.insert(id, addon);
    }

    pub fn list_builtin(&self) -> Vec<AddonMetadata> {
        self.builtins.values().map(|a| a.metadata()).collect()
    }

    pub fn get(&self, id: &str) -> Option<&dyn ProtocolAddon> {
        self.builtins.get(id).map(|b| b.as_ref())
    }

    pub fn execute(
        &self,
        dev: &mut OpenPort2,
        addon_id: &str,
        action: &str,
        args: &Value,
    ) -> Result<Value> {
        let addon = self.get(addon_id).ok_or_else(|| {
            OpenPortError::InvalidArgument(format!(
                "unknown add-on `{addon_id}` (run `openport2 addon list` to see available add-ons)"
            ))
        })?;
        addon.execute(dev, action, args)
    }
}
